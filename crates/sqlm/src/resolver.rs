use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use rowan::TextRange;

use crate::ast::{DefKind, Definition, Module, lower_module};
use crate::config::{DependencySpec, PackageMeta, ProjectConfig, load_config};
use crate::diagnostic::{Diagnostic, Severity};
use crate::dialect::{Dialect, ExternDecl};
use crate::packages::{FetchPolicy, sync_project};
use crate::parser::parse_sqlm;
use crate::pg_snapshots::{
    ParsedPgSnapshot, default_bundled_pg, parse_major_version, select_bundled_pg,
};
use crate::schema::{ColumnSchema, Schema, TableSchema};

/// Process-wide cache of parsed `.sqlm` modules from immutable git-locked packages
/// (under `~/.cache/sqlm/packages/<commit>/`). Bundled `pg` snapshots are cached
/// separately in `pg_snapshots.rs`.
fn immutable_module_cache() -> &'static RwLock<HashMap<PathBuf, Module>> {
    static CACHE: OnceLock<RwLock<HashMap<PathBuf, Module>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn immutable_module_cache_len() -> usize {
    immutable_module_cache()
        .read()
        .map(|m| m.len())
        .unwrap_or(0)
}

pub fn is_postgres_srf(name: &str) -> bool {
    Dialect::builtin_pg().is_srf_builtin(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PackageId(pub usize);

#[derive(Debug, Clone)]
pub enum DepTarget {
    Package(PackageId),
    NotCachedGit { git: String, tag: String },
    Failed,
}

#[derive(Debug, Clone)]
pub struct PackageInfo {
    pub id: PackageId,
    /// Canonical root directory of the package (or project when `sqlm.toml` is present).
    pub root: Option<PathBuf>,
    pub name: String,
    pub is_dependency: bool,
    pub meta: Option<PackageMeta>,
    pub deps: BTreeMap<String, DepTarget>,
    /// Canonical path to the package/project's configured `requires` file (if any).
    pub requires_path: Option<PathBuf>,
    /// Tables declared via `requires table` in `requires_path`.
    pub required_tables: BTreeMap<String, TableSchema>,
    /// Path to an explicit `[dependencies] pg` root export module (overrides bundled snapshot).
    pub active_pg_safe_path: Option<PathBuf>,
    /// Path to an explicit `[dependencies] pg` `"unsafe"` export module (if any).
    pub active_pg_unsafe_path: Option<PathBuf>,
    /// Bundled Postgres snapshot active for this package when `pg` is not overridden in `[dependencies]`.
    pub bundled_pg: Option<&'static ParsedPgSnapshot>,
}

impl PackageInfo {
    /// Look up a required table by exact name, falling back across the default `public` schema
    /// (`public.users` <-> `users`).
    pub fn get_required_table(&self, name: &str) -> Option<&TableSchema> {
        if let Some(tbl) = self.required_tables.get(name) {
            return Some(tbl);
        }
        if let Some(bare) = name.strip_prefix("public.") {
            return self.required_tables.get(bare);
        }
        if !name.contains('.') {
            return self.required_tables.get(&format!("public.{name}"));
        }
        None
    }

    pub fn contains_required_table(&self, name: &str) -> bool {
        self.get_required_table(name).is_some()
    }
}

/// Fold a table name (optionally schema-qualified) from config (`[table_bindings]`)
/// using Postgres identifier case-folding rules: unquoted segments fold to ASCII
/// lowercase; double-quoted segments preserve exact case (with `""` unescaped to `"`).
pub fn fold_table_name(raw: &str) -> String {
    let mut segments: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = raw.trim().chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            if in_quotes && chars.peek() == Some(&'"') {
                cur.push('"');
                cur.push('"');
                chars.next();
            } else {
                in_quotes = !in_quotes;
                cur.push(ch);
            }
        } else if ch == '.' && !in_quotes {
            segments.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    segments.push(cur);

    segments
        .into_iter()
        .map(|seg| {
            let trimmed = seg.trim();
            if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
                trimmed[1..trimmed.len() - 1].replace("\"\"", "\"")
            } else {
                trimmed.to_ascii_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

#[derive(Debug, Clone, Copy)]
pub enum TableLookup<'a> {
    Physical(&'a TableSchema),
    Required {
        decl: &'a TableSchema,
        decl_path: Option<&'a PathBuf>,
        bound_physical: Option<&'a str>,
    },
}

impl<'a> TableLookup<'a> {
    pub fn schema(self) -> &'a TableSchema {
        match self {
            TableLookup::Physical(t) => t,
            TableLookup::Required { decl, .. } => decl,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedFn {
    pub module_path: PathBuf,
    pub fn_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExternSet {
    pub module_path: PathBuf,
    pub extern_name: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedProject {
    pub schema: Schema,
    pub dialect: Dialect,
    pub modules: BTreeMap<PathBuf, Module>,
    pub fn_env: HashMap<PathBuf, HashMap<String, ResolvedFn>>,
    pub exports_env: HashMap<PathBuf, HashMap<String, ResolvedFn>>,
    pub extern_env: HashMap<PathBuf, HashMap<String, ResolvedExternSet>>,
    pub extern_exports_env: HashMap<PathBuf, HashMap<String, ResolvedExternSet>>,
    pub extern_types: HashSet<String>,
    pub extern_type_exports: HashMap<PathBuf, HashSet<String>>,
    pub packages: Vec<PackageInfo>,
    pub module_package: HashMap<PathBuf, PackageId>,
    /// Case-folded root `[table_bindings]` from `sqlm.toml`.
    pub table_bindings: BTreeMap<String, String>,
    /// Resolved physical table name in root `schema.sql` for each bound `(PackageId, declared_table_name)`.
    pub resolved_bindings: HashMap<(PackageId, String), String>,
    /// Active target Postgres major version (from `[dependencies] pg`, `dialect_version`, or newest bundled snapshot).
    pub active_pg_major: Option<u32>,
    /// Bundled Postgres snapshot active for offline `pg` imports (when `dialect = "postgres"`).
    pub bundled_pg: Option<&'static ParsedPgSnapshot>,
}

impl ResolvedProject {
    pub fn get_fn(&self, module_path: &Path, name: &str) -> Option<(&PathBuf, &Definition)> {
        let resolved = self.fn_env.get(module_path)?.get(name)?;
        let module = self.modules.get(&resolved.module_path)?;
        let def = module.get_def(&resolved.fn_name)?;
        Some((&resolved.module_path, def))
    }

    pub fn get_extern(
        &self,
        module_path: &Path,
        name: &str,
    ) -> Option<(&PathBuf, Vec<&ExternDecl>)> {
        if let Some(resolved) = self.extern_env.get(module_path).and_then(|m| m.get(name)) {
            if let Some(module) = self.modules.get(&resolved.module_path) {
                let decls: Vec<&ExternDecl> = module
                    .externs
                    .iter()
                    .filter(|e| e.name == resolved.extern_name)
                    .collect();
                if !decls.is_empty() {
                    return Some((&resolved.module_path, decls));
                }
            }
        }
        self.get_global_dialect_extern(module_path, name)
    }

    /// Look up a safe built-in from the active dialect package (`[dependencies] pg`
    /// or the bundled `pg` snapshot) for `module_path`'s package.
    pub fn get_global_dialect_extern(
        &self,
        module_path: &Path,
        name: &str,
    ) -> Option<(&PathBuf, Vec<&ExternDecl>)> {
        let lower = name.to_ascii_lowercase();
        let pkg = self.package_for(module_path).or_else(|| self.packages.first());
        if let Some(pkg) = pkg {
            if let Some(ref safe_path) = pkg.active_pg_safe_path {
                if let Some(exports) = self.extern_exports_env.get(safe_path) {
                    if let Some(resolved) = exports.get(&lower) {
                        if let Some(m) = self.modules.get(&resolved.module_path) {
                            let decls: Vec<&ExternDecl> = m
                                .externs
                                .iter()
                                .filter(|e| e.name == resolved.extern_name)
                                .collect();
                            if !decls.is_empty() {
                                return Some((&resolved.module_path, decls));
                            }
                        }
                    }
                }
                return None;
            }
            if let Some(snap) = pkg.bundled_pg {
                if let Some(decls) = snap.safe_by_name.get(&lower) {
                    return Some((&snap.safe_path, decls.iter().collect()));
                }
                return None;
            }
        }
        if let Some(snap) = self.bundled_pg {
            if let Some(decls) = snap.safe_by_name.get(&lower) {
                return Some((&snap.safe_path, decls.iter().collect()));
            }
        }
        None
    }

    /// Iterate over safe dialect built-ins matching a case-insensitive prefix for `module_path`.
    pub fn matching_global_dialect_externs<'a>(
        &'a self,
        module_path: &Path,
        prefix: &str,
    ) -> Vec<(&'a str, Vec<&'a ExternDecl>)> {
        let lower_prefix = prefix.to_ascii_lowercase();
        let pkg = self.package_for(module_path).or_else(|| self.packages.first());
        let mut out: Vec<(&'a str, Vec<&'a ExternDecl>)> = Vec::new();

        if let Some(pkg) = pkg {
            if let Some(ref safe_path) = pkg.active_pg_safe_path {
                if let Some(exports) = self.extern_exports_env.get(safe_path) {
                    for (name, resolved) in exports {
                        if !name.starts_with(&lower_prefix) {
                            continue;
                        }
                        if let Some(m) = self.modules.get(&resolved.module_path) {
                            let decls: Vec<&ExternDecl> = m
                                .externs
                                .iter()
                                .filter(|e| e.name == resolved.extern_name)
                                .collect();
                            if !decls.is_empty() {
                                out.push((name.as_str(), decls));
                            }
                        }
                    }
                }
                out.sort_by_key(|(n, _)| *n);
                return out;
            }
            if let Some(snap) = pkg.bundled_pg {
                for (name, decls) in &snap.safe_by_name {
                    if name.starts_with(&lower_prefix) {
                        out.push((name.as_str(), decls.iter().collect()));
                    }
                }
                out.sort_by_key(|(n, _)| *n);
                return out;
            }
        }
        if let Some(snap) = self.bundled_pg {
            for (name, decls) in &snap.safe_by_name {
                if name.starts_with(&lower_prefix) {
                    out.push((name.as_str(), decls.iter().collect()));
                }
            }
            out.sort_by_key(|(n, _)| *n);
        }
        out
    }

    /// Iterate over `pg/unsafe` built-ins matching a case-insensitive prefix for `module_path`.
    pub fn matching_unsafe_dialect_externs<'a>(
        &'a self,
        module_path: &Path,
        prefix: &str,
    ) -> Vec<(&'a str, Vec<&'a ExternDecl>)> {
        let lower_prefix = prefix.to_ascii_lowercase();
        let pkg = self.package_for(module_path).or_else(|| self.packages.first());
        let mut out: Vec<(&'a str, Vec<&'a ExternDecl>)> = Vec::new();

        if let Some(pkg) = pkg {
            if let Some(ref unsafe_path) = pkg.active_pg_unsafe_path {
                if let Some(exports) = self.extern_exports_env.get(unsafe_path) {
                    for (name, resolved) in exports {
                        if !name.starts_with(&lower_prefix) {
                            continue;
                        }
                        if let Some(m) = self.modules.get(&resolved.module_path) {
                            let decls: Vec<&ExternDecl> = m
                                .externs
                                .iter()
                                .filter(|e| e.name == resolved.extern_name)
                                .collect();
                            if !decls.is_empty() {
                                out.push((name.as_str(), decls));
                            }
                        }
                    }
                }
                out.sort_by_key(|(n, _)| *n);
                return out;
            }
            if pkg.active_pg_safe_path.is_some() {
                return out;
            }
            if let Some(snap) = pkg.bundled_pg {
                for (name, decls) in &snap.unsafe_by_name {
                    if name.starts_with(&lower_prefix) {
                        out.push((name.as_str(), decls.iter().collect()));
                    }
                }
                out.sort_by_key(|(n, _)| *n);
                return out;
            }
        }
        if let Some(snap) = self.bundled_pg {
            for (name, decls) in &snap.unsafe_by_name {
                if name.starts_with(&lower_prefix) {
                    out.push((name.as_str(), decls.iter().collect()));
                }
            }
            out.sort_by_key(|(n, _)| *n);
        }
        out
    }

    /// True if `name` is declared in `pg/unsafe` for `module_path`'s active `pg` package.
    pub fn is_unsafe_dialect_builtin(&self, module_path: &Path, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        let pkg = self.package_for(module_path).or_else(|| self.packages.first());
        if let Some(pkg) = pkg {
            if let Some(ref unsafe_path) = pkg.active_pg_unsafe_path {
                return self
                    .extern_exports_env
                    .get(unsafe_path)
                    .is_some_and(|e| e.contains_key(&lower));
            }
            if pkg.active_pg_safe_path.is_some() {
                return false;
            }
            if let Some(snap) = pkg.bundled_pg {
                return snap.unsafe_by_name.contains_key(&lower);
            }
        }
        self.bundled_pg
            .is_some_and(|snap| snap.unsafe_by_name.contains_key(&lower))
    }

    /// True if `extern_source_path` belongs to a `pg` dialect package (bundled or overridden).
    pub fn is_dialect_extern_source(&self, extern_source_path: &Path) -> bool {
        if extern_source_path
            .to_str()
            .is_some_and(|s| s.starts_with("<bundled:pg/"))
        {
            return true;
        }
        self.package_for(extern_source_path)
            .is_some_and(|p| p.name == "pg")
    }

    /// All function names currently callable from `module_path` (local/imported `fn`/`expr`/`extern`
    /// plus global safe dialect built-ins and SQL syntax forms), used for typo suggestions.
    pub fn all_in_scope_function_names(&self, module_path: &Path) -> Vec<&str> {
        let mut names: Vec<&str> = vec!["coalesce", "nullif", "greatest", "least", "trim"];
        if let Some(env) = self.fn_env.get(module_path) {
            names.extend(env.keys().map(String::as_str));
        }
        if let Some(env) = self.extern_env.get(module_path) {
            names.extend(env.keys().map(String::as_str));
        }
        let pkg = self.package_for(module_path).or_else(|| self.packages.first());
        if let Some(pkg) = pkg {
            if let Some(ref safe_path) = pkg.active_pg_safe_path {
                if let Some(exports) = self.extern_exports_env.get(safe_path) {
                    names.extend(exports.keys().map(String::as_str));
                }
            } else if let Some(snap) = pkg.bundled_pg {
                names.extend(snap.safe_by_name.keys().map(String::as_str));
            }
        } else if let Some(snap) = self.bundled_pg {
            names.extend(snap.safe_by_name.keys().map(String::as_str));
        }
        names
    }

    /// Collect the root project's active target `pg` overload map (safe + unsafe) and label
    /// for cross-package call-site verification.
    pub fn root_active_pg_overloads(&self) -> Option<(String, HashMap<String, Vec<ExternDecl>>)> {
        let root_pkg = self.packages.first()?;
        let label = match self.active_pg_major {
            Some(m) => format!("target pg {m}"),
            None => "target pg".to_string(),
        };
        if let Some(ref safe_path) = root_pkg.active_pg_safe_path {
            let mut map: HashMap<String, Vec<ExternDecl>> = HashMap::new();
            for p in [Some(safe_path), root_pkg.active_pg_unsafe_path.as_ref()]
                .into_iter()
                .flatten()
            {
                if let Some(exports) = self.extern_exports_env.get(p) {
                    for (export_name, resolved) in exports {
                        if let Some(m) = self.modules.get(&resolved.module_path) {
                            let decls: Vec<ExternDecl> = m
                                .externs
                                .iter()
                                .filter(|e| e.name == resolved.extern_name)
                                .cloned()
                                .collect();
                            if !decls.is_empty() {
                                map.entry(export_name.clone()).or_default().extend(decls);
                            }
                        }
                    }
                }
            }
            return Some((label, map));
        }
        let snap = root_pkg.bundled_pg.or(self.bundled_pg)?;
        let mut map = snap.safe_by_name.clone();
        for (k, v) in &snap.unsafe_by_name {
            map.entry(k.clone()).or_default().extend(v.iter().cloned());
        }
        Some((format!("target pg {}", snap.version), map))
    }

    pub fn get_extern_original_name(&self, module_path: &Path, name: &str) -> Option<&str> {
        self.extern_env
            .get(module_path)?
            .get(name)
            .map(|r| r.extern_name.as_str())
    }

    pub fn package_for(&self, module_path: &Path) -> Option<&PackageInfo> {
        let id = self.module_package.get(module_path)?;
        self.packages.get(id.0)
    }

    pub fn is_dependency_module(&self, module_path: &Path) -> bool {
        self.package_for(module_path)
            .is_some_and(|p| p.is_dependency)
    }

    /// Look up a table visible from `module_path`.
    ///
    /// - Dependency packages see **only** their own declared `requires table` entries.
    /// - The root project sees its own `requires table` entries alongside `schema.sql`.
    pub fn lookup_table(&self, module_path: &Path, name: &str) -> Result<TableLookup<'_>, String> {
        if let Some(pkg) = self.package_for(module_path) {
            if let Some(decl) = pkg.get_required_table(name) {
                let bound_physical = self
                    .resolved_bindings
                    .get(&(pkg.id, decl.name.clone()))
                    .map(String::as_str);
                return Ok(TableLookup::Required {
                    decl,
                    decl_path: pkg.requires_path.as_ref(),
                    bound_physical,
                });
            }
            if pkg.is_dependency {
                return Err(format!(
                    "Undeclared table '{name}' in package '{}' (declare it in the package's requires file)",
                    pkg.name
                ));
            }
        }
        if let Some(tbl) = self.schema.get_table(name) {
            return Ok(TableLookup::Physical(tbl));
        }
        Err(format!("Unknown table '{name}'"))
    }

    /// List tables visible in `module_path` (for LSP completions).
    pub fn visible_tables(&self, module_path: &Path) -> Vec<(&TableSchema, Option<&str>)> {
        let mut out = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        if let Some(pkg) = self.package_for(module_path) {
            for decl in pkg.required_tables.values() {
                let bound = self
                    .resolved_bindings
                    .get(&(pkg.id, decl.name.clone()))
                    .map(String::as_str);
                seen.insert(decl.name.as_str());
                out.push((decl, bound));
            }
            if pkg.is_dependency {
                return out;
            }
        }
        for tbl in self.schema.tables.values() {
            if seen.insert(tbl.name.as_str()) {
                out.push((tbl, None));
            }
        }
        out
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ImportSpecifier<'a> {
    Relative(&'a str),
    Scoped { package: String, subpath: String },
    Package { package: &'a str, subpath: &'a str },
}

pub fn parse_import_specifier(spec: &str) -> ImportSpecifier<'_> {
    if spec.starts_with("./")
        || spec.starts_with("../")
        || spec == "."
        || spec == ".."
        || Path::new(spec).is_absolute()
    {
        return ImportSpecifier::Relative(spec);
    }
    if spec.starts_with('@') {
        let mut parts = spec.splitn(3, '/');
        let scope = parts.next().unwrap_or("");
        let name = parts.next().unwrap_or("");
        let package = if name.is_empty() {
            scope.to_string()
        } else {
            format!("{scope}/{name}")
        };
        let subpath = parts.next().unwrap_or(".").to_string();
        return ImportSpecifier::Scoped { package, subpath };
    }
    match spec.split_once('/') {
        Some((pkg, sub)) => ImportSpecifier::Package {
            package: pkg,
            subpath: if sub.is_empty() { "." } else { sub },
        },
        None => ImportSpecifier::Package {
            package: spec,
            subpath: ".",
        },
    }
}

fn is_relative_spec(spec: &str) -> bool {
    matches!(parse_import_specifier(spec), ImportSpecifier::Relative(_))
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn canonical_or_normalized(path: &Path) -> PathBuf {
    path.canonicalize()
        .unwrap_or_else(|_| lexical_normalize(path))
}

pub fn resolve_project(
    entry_paths: &[PathBuf],
    schema: Schema,
) -> Result<ResolvedProject, Vec<Diagnostic>> {
    let (project, diags) = resolve_project_with_config(entry_paths, schema, None, &HashMap::new());
    if diags.iter().any(|d| d.severity == Severity::Error) {
        Err(diags)
    } else {
        Ok(project)
    }
}

pub fn resolve_project_with_overrides(
    entry_paths: &[PathBuf],
    schema: Schema,
    overrides: &HashMap<PathBuf, String>,
) -> (ResolvedProject, Vec<Diagnostic>) {
    resolve_project_with_config(entry_paths, schema, None, overrides)
}

struct Loader<'a> {
    overrides: &'a HashMap<PathBuf, String>,
    root_dialect: String,
    root_dir: Option<PathBuf>,
    bundled_pg: Option<&'static ParsedPgSnapshot>,
    bundled_pg_pkg_id: Option<PackageId>,
    active_pg_major: Option<u32>,
    policy: FetchPolicy,
    git_dep_dirs: HashMap<(PathBuf, String), PathBuf>,
    git_package_roots: HashSet<PathBuf>,
    packages: Vec<PackageInfo>,
    packages_by_root: HashMap<PathBuf, PackageId>,
    loading_pkgs: Vec<PathBuf>,
    modules: BTreeMap<PathBuf, Module>,
    module_package: HashMap<PathBuf, PackageId>,
    /// Resolved target file path for each `(module_path, specifier)` edge.
    resolved_edges: HashMap<(PathBuf, String), PathBuf>,
    visiting: Vec<PathBuf>,
    visited: HashSet<PathBuf>,
    load_order: Vec<PathBuf>,
    diagnostics: Vec<Diagnostic>,
}

impl<'a> Loader<'a> {
    fn new(
        config: Option<&ProjectConfig>,
        overrides: &'a HashMap<PathBuf, String>,
        policy: FetchPolicy,
    ) -> Self {
        let root_dir = config.map(|c| canonical_or_normalized(&c.root));
        let root_dialect = config
            .map(|c| c.dialect.clone())
            .unwrap_or_else(|| "postgres".to_string());
        let root_name = config
            .and_then(|c| c.package.as_ref().map(|p| p.name.clone()))
            .unwrap_or_else(|| "<root>".to_string());

        let root_pkg = PackageInfo {
            id: PackageId(0),
            root: root_dir.clone(),
            name: root_name,
            is_dependency: false,
            meta: config.and_then(|c| c.package.clone()),
            deps: BTreeMap::new(),
            requires_path: None,
            required_tables: BTreeMap::new(),
            active_pg_safe_path: None,
            active_pg_unsafe_path: None,
            bundled_pg: None,
        };

        let mut packages_by_root = HashMap::new();
        if let Some(ref rd) = root_dir {
            packages_by_root.insert(rd.clone(), PackageId(0));
        }

        let (git_dep_dirs, git_package_roots, sync_diags) = match config {
            Some(cfg) if !cfg.dependencies.is_empty() => {
                let (sync_res, diags) = sync_project(cfg, policy);
                (sync_res.git_dep_dirs, sync_res.git_package_roots, diags)
            }
            _ => (HashMap::new(), HashSet::new(), Vec::new()),
        };

        let mut loader = Self {
            overrides,
            root_dialect,
            root_dir,
            bundled_pg: None,
            bundled_pg_pkg_id: None,
            active_pg_major: None,
            policy,
            git_dep_dirs,
            git_package_roots,
            packages: vec![root_pkg],
            packages_by_root,
            loading_pkgs: Vec::new(),
            modules: BTreeMap::new(),
            module_package: HashMap::new(),
            resolved_edges: HashMap::new(),
            visiting: Vec::new(),
            visited: HashSet::new(),
            load_order: Vec::new(),
            diagnostics: sync_diags,
        };

        if let Some(cfg) = config {
            let root_canon = canonical_or_normalized(&cfg.root);
            if let Some(req_rel) = cfg
                .requires
                .as_ref()
                .or_else(|| cfg.package.as_ref().and_then(|p| p.requires.as_ref()))
            {
                loader.load_package_requires(PackageId(0), &root_canon, req_rel);
            }
            loader.loading_pkgs.push(root_canon.clone());
            let deps = loader.load_dependencies(&root_canon, false, &cfg.dependencies);
            loader.packages[0].deps = deps;
            loader.loading_pkgs.pop();
        }

        if loader.root_dialect == "postgres" {
            let root_bundled = if let Some(DepTarget::Package(pg_id)) =
                loader.packages[0].deps.get("pg").cloned()
            {
                loader.active_pg_major = loader.packages[pg_id.0]
                    .meta
                    .as_ref()
                    .and_then(|m| parse_major_version(&m.version));
                loader.preload_active_pg_for_pkg(PackageId(0), pg_id);
                default_bundled_pg()
            } else {
                let snap = match select_bundled_pg(config.and_then(|c| c.dialect_version.as_deref()))
                {
                    Ok(snap) => snap,
                    Err(msg) => {
                        let mut d = Diagnostic::error(msg, TextRange::default());
                        if let Some(ref rd) = loader.root_dir {
                            d = d.with_path(rd.join("sqlm.toml"));
                        }
                        loader.diagnostics.push(d);
                        default_bundled_pg()
                    }
                };
                loader.packages[0].bundled_pg = Some(snap);
                loader.active_pg_major = Some(snap.major);
                snap
            };
            loader.bundled_pg = Some(root_bundled);

            // Wire active `pg` for every dependency package (either its own `[dependencies] pg`
            // override, or the bundled snapshot).
            let pkg_count = loader.packages.len();
            for pid in 1..pkg_count {
                if loader.packages[pid].name == "pg" {
                    continue;
                }
                if let Some(DepTarget::Package(dep_pg_id)) =
                    loader.packages[pid].deps.get("pg").cloned()
                {
                    loader.preload_active_pg_for_pkg(PackageId(pid), dep_pg_id);
                } else if loader.packages[pid].bundled_pg.is_none() {
                    loader.packages[pid].bundled_pg = Some(root_bundled);
                }
            }
        }

        loader
    }

    fn preload_active_pg_for_pkg(&mut self, pkg_id: PackageId, pg_pkg_id: PackageId) {
        let Some(pg_root) = self.packages[pg_pkg_id.0].root.clone() else {
            return;
        };
        let Some(meta) = self.packages[pg_pkg_id.0].meta.clone() else {
            return;
        };
        if let Some(rel_safe) = meta.exports.get(".") {
            let target = canonical_or_normalized(&pg_root.join(rel_safe));
            if target.starts_with(&pg_root) && (self.overrides.contains_key(&target) || target.exists()) {
                self.load_module(&target, pg_pkg_id);
                self.packages[pkg_id.0].active_pg_safe_path = Some(target);
            }
        }
        if let Some(rel_unsafe) = meta.exports.get("unsafe") {
            let target = canonical_or_normalized(&pg_root.join(rel_unsafe));
            if target.starts_with(&pg_root) && (self.overrides.contains_key(&target) || target.exists()) {
                self.load_module(&target, pg_pkg_id);
                self.packages[pkg_id.0].active_pg_unsafe_path = Some(target);
            }
        }
    }

    fn ensure_bundled_pg_module(&mut self, subpath: &str) -> Option<(PathBuf, PackageId)> {
        let snap = self.bundled_pg?;
        let pkg_id = match self.bundled_pg_pkg_id {
            Some(id) => id,
            None => {
                let id = PackageId(self.packages.len());
                self.packages.push(PackageInfo {
                    id,
                    root: None,
                    name: "pg".to_string(),
                    is_dependency: true,
                    meta: None,
                    deps: BTreeMap::new(),
                    requires_path: None,
                    required_tables: BTreeMap::new(),
                    active_pg_safe_path: None,
                    active_pg_unsafe_path: None,
                    bundled_pg: None,
                });
                self.bundled_pg_pkg_id = Some(id);
                id
            }
        };

        let (path, module) = match subpath {
            "." => (&snap.safe_path, &snap.safe_module),
            "unsafe" => (&snap.unsafe_path, &snap.unsafe_module),
            _ => return None,
        };

        if !self.visited.contains(path) {
            self.modules.insert(path.clone(), module.clone());
            self.module_package.insert(path.clone(), pkg_id);
            self.visited.insert(path.clone());
            self.load_order.push(path.clone());
        }
        Some((path.clone(), pkg_id))
    }

    fn load_package_requires(&mut self, pkg_id: PackageId, pkg_root: &Path, rel_path: &Path) {
        let manifest_path = pkg_root.join("sqlm.toml");
        let target = if rel_path.is_absolute() {
            rel_path.to_path_buf()
        } else {
            pkg_root.join(rel_path)
        };
        let target_canon = canonical_or_normalized(&target);

        if !target_canon.starts_with(pkg_root) {
            self.diagnostics.push(
                Diagnostic::error(
                    format!(
                        "Import outside root: requires file '{}' escapes '{}'",
                        rel_path.display(),
                        pkg_root.display()
                    ),
                    TextRange::default(),
                )
                .with_path(manifest_path),
            );
            return;
        }

        self.packages[pkg_id.0].requires_path = Some(target_canon.clone());

        let source = if let Some(s) = self.overrides.get(&target_canon) {
            s.clone()
        } else {
            match std::fs::read_to_string(&target_canon) {
                Ok(s) => s,
                Err(e) => {
                    self.diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "Requires file '{}' not found ({e})",
                                rel_path.display()
                            ),
                            TextRange::default(),
                        )
                        .with_path(manifest_path),
                    );
                    return;
                }
            }
        };

        let parsed = parse_sqlm(&source);
        for diag in parsed.errors {
            self.diagnostics.push(diag.with_path(target_canon.clone()));
        }
        let (module, lower_errors) = lower_module(&parsed.syntax, target_canon.clone(), source);
        for diag in lower_errors {
            self.diagnostics.push(diag.with_path(target_canon.clone()));
        }

        let mut req_tables = BTreeMap::new();
        for req in &module.requires_tables {
            if req_tables.contains_key(&req.name) {
                self.diagnostics.push(
                    Diagnostic::error(
                        format!("Duplicate requires table '{}'", req.name),
                        req.range,
                    )
                    .with_path(target_canon.clone()),
                );
                continue;
            }
            let columns = req
                .columns
                .iter()
                .map(|c| ColumnSchema {
                    name: c.name.clone(),
                    type_sql: c.type_sql.clone(),
                    nullable: c.nullable,
                    primary_key: false,
                })
                .collect();
            req_tables.insert(
                req.name.clone(),
                TableSchema {
                    name: req.name.clone(),
                    columns,
                    unique_keys: Vec::new(),
                    range: req.range,
                    name_range: req.name_range,
                },
            );
        }

        self.packages[pkg_id.0].required_tables = req_tables;
        if !self.visited.contains(&target_canon) {
            self.modules.insert(target_canon.clone(), module);
            self.module_package.insert(target_canon.clone(), pkg_id);
            self.visited.insert(target_canon.clone());
            self.load_order.push(target_canon);
        }
    }

    fn load_dependencies(
        &mut self,
        parent_root: &Path,
        parent_is_git: bool,
        deps: &BTreeMap<String, DependencySpec>,
    ) -> BTreeMap<String, DepTarget> {
        let mut out = BTreeMap::new();
        let parent_manifest = parent_root.join("sqlm.toml");

        for (dep_key, spec) in deps {
            match spec {
                DependencySpec::Git { git, tag } => {
                    let Some(canon_dir) = self
                        .git_dep_dirs
                        .get(&(parent_root.to_path_buf(), dep_key.clone()))
                        .cloned()
                    else {
                        if self.policy == FetchPolicy::CacheOnly {
                            out.insert(
                                dep_key.clone(),
                                DepTarget::NotCachedGit {
                                    git: git.clone(),
                                    tag: tag.clone(),
                                },
                            );
                        } else {
                            out.insert(dep_key.clone(), DepTarget::Failed);
                        }
                        continue;
                    };

                    if let Some(&existing_id) = self.packages_by_root.get(&canon_dir) {
                        out.insert(dep_key.clone(), DepTarget::Package(existing_id));
                        continue;
                    }

                    if self.loading_pkgs.contains(&canon_dir) {
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }

                    let manifest_path = canon_dir.join("sqlm.toml");
                    let Ok(dep_cfg) = load_config(&manifest_path) else {
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    };
                    let Some(meta) = dep_cfg.package.clone() else {
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    };

                    if !dep_cfg.table_bindings.is_empty() {
                        self.diagnostics.push(
                            Diagnostic::warning(
                                format!(
                                    "Bindings ignored in a package: [table_bindings] in dependency '{dep_key}' is ignored; only the root project's apply"
                                ),
                                TextRange::default(),
                            )
                            .with_path(manifest_path),
                        );
                    }

                    let pkg_id = PackageId(self.packages.len());
                    let dep_requires = meta.requires.clone();
                    self.packages.push(PackageInfo {
                        id: pkg_id,
                        root: Some(canon_dir.clone()),
                        name: meta.name.clone(),
                        is_dependency: true,
                        meta: Some(meta),
                        deps: BTreeMap::new(),
                        requires_path: None,
                        required_tables: BTreeMap::new(),
                        active_pg_safe_path: None,
                        active_pg_unsafe_path: None,
                        bundled_pg: dep_cfg
                            .dialect_version
                            .as_deref()
                            .and_then(|v| select_bundled_pg(Some(v)).ok()),
                    });
                    self.packages_by_root.insert(canon_dir.clone(), pkg_id);
                    if let Some(req_rel) = dep_requires {
                        self.load_package_requires(pkg_id, &canon_dir, &req_rel);
                    }

                    self.loading_pkgs.push(canon_dir.clone());
                    let child_deps = self.load_dependencies(&canon_dir, true, &dep_cfg.dependencies);
                    self.packages[pkg_id.0].deps = child_deps;
                    self.loading_pkgs.pop();

                    out.insert(dep_key.clone(), DepTarget::Package(pkg_id));
                }
                DependencySpec::Path { path } => {
                    if parent_is_git || self.git_package_roots.contains(parent_root) {
                        // Already diagnosed by sync_project as "Path dependency in a git package".
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }
                    let raw_dir = if path.is_absolute() {
                        path.clone()
                    } else {
                        parent_root.join(path)
                    };
                    let Ok(canon_dir) = raw_dir.canonicalize() else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Path dependency '{dep_key}' not found at '{}'",
                                    path.display()
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    };

                    if !canon_dir.is_dir() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Path dependency '{dep_key}' at '{}' is not a directory",
                                    path.display()
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }

                    // Path dependencies must live outside the root project directory.
                    if let Some(ref rd) = self.root_dir {
                        if canon_dir.starts_with(rd) {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "Path dependency inside project: '{dep_key}' ('{}') must be outside the project root '{}'",
                                        path.display(),
                                        rd.display()
                                    ),
                                    TextRange::default(),
                                )
                                .with_path(parent_manifest.clone()),
                            );
                            out.insert(dep_key.clone(), DepTarget::Failed);
                            continue;
                        }
                    }

                    if let Some(&existing_id) = self.packages_by_root.get(&canon_dir) {
                        out.insert(dep_key.clone(), DepTarget::Package(existing_id));
                        continue;
                    }

                    if self.loading_pkgs.contains(&canon_dir) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Dependency cycle detected involving package '{dep_key}' at '{}'",
                                    canon_dir.display()
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }

                    let manifest_path = canon_dir.join("sqlm.toml");
                    if !manifest_path.is_file() {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Not a package: dependency '{dep_key}' at '{}' has no sqlm.toml",
                                    canon_dir.display()
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }

                    let dep_cfg = match load_config(&manifest_path) {
                        Ok(c) => c,
                        Err(msg) => {
                            self.diagnostics.push(
                                Diagnostic::error(
                                    format!("Invalid manifest for dependency '{dep_key}': {msg}"),
                                    TextRange::default(),
                                )
                                .with_path(manifest_path),
                            );
                            out.insert(dep_key.clone(), DepTarget::Failed);
                            continue;
                        }
                    };

                    let Some(meta) = dep_cfg.package.clone() else {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Not a package: dependency '{dep_key}' has no [package] section in sqlm.toml"
                                ),
                                TextRange::default(),
                            )
                            .with_path(manifest_path),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    };

                    if meta.name != *dep_key {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Name mismatch: dependency key is '{dep_key}' but manifest declares name '{}'",
                                    meta.name
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }

                    if !meta.dialects.contains(&self.root_dialect) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Dialect not supported: package '{dep_key}' does not support '{}' (supports: {})",
                                    self.root_dialect,
                                    meta.dialects.join(", ")
                                ),
                                TextRange::default(),
                            )
                            .with_path(parent_manifest.clone()),
                        );
                        out.insert(dep_key.clone(), DepTarget::Failed);
                        continue;
                    }

                    if !dep_cfg.table_bindings.is_empty() {
                        self.diagnostics.push(
                            Diagnostic::warning(
                                format!(
                                    "Bindings ignored in a package: [table_bindings] in dependency '{dep_key}' is ignored; only the root project's apply"
                                ),
                                TextRange::default(),
                            )
                            .with_path(manifest_path),
                        );
                    }

                    let pkg_id = PackageId(self.packages.len());
                    let dep_requires = meta.requires.clone();
                    self.packages.push(PackageInfo {
                        id: pkg_id,
                        root: Some(canon_dir.clone()),
                        name: meta.name.clone(),
                        is_dependency: true,
                        meta: Some(meta),
                        deps: BTreeMap::new(),
                        requires_path: None,
                        required_tables: BTreeMap::new(),
                        active_pg_safe_path: None,
                        active_pg_unsafe_path: None,
                        bundled_pg: dep_cfg
                            .dialect_version
                            .as_deref()
                            .and_then(|v| select_bundled_pg(Some(v)).ok()),
                    });
                    self.packages_by_root.insert(canon_dir.clone(), pkg_id);
                    if let Some(req_rel) = dep_requires {
                        self.load_package_requires(pkg_id, &canon_dir, &req_rel);
                    }

                    self.loading_pkgs.push(canon_dir.clone());
                    let child_deps = self.load_dependencies(&canon_dir, false, &dep_cfg.dependencies);
                    self.packages[pkg_id.0].deps = child_deps;
                    self.loading_pkgs.pop();

                    out.insert(dep_key.clone(), DepTarget::Package(pkg_id));
                }
            }
        }

        out
    }

    fn resolve_specifier(
        &mut self,
        from_module: &Path,
        from_pkg_id: PackageId,
        spec: &str,
        range: TextRange,
    ) -> Option<(PathBuf, PackageId)> {
        match parse_import_specifier(spec) {
            ImportSpecifier::Relative(rel) => {
                let parent_dir = from_module.parent().unwrap_or_else(|| Path::new("."));
                let target = parent_dir.join(rel);
                let target_canon = canonical_or_normalized(&target);

                if let Some(pkg_root) = self.packages[from_pkg_id.0].root.clone() {
                    if !target_canon.starts_with(&pkg_root) {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Import outside root: '{rel}' resolves outside '{}'",
                                    pkg_root.display()
                                ),
                                range,
                            )
                            .with_path(from_module.to_path_buf()),
                        );
                        return None;
                    }
                }

                if !self.overrides.contains_key(&target_canon) && !target.exists() {
                    self.diagnostics.push(
                        Diagnostic::error(format!("Imported module '{rel}' not found"), range)
                            .with_path(from_module.to_path_buf()),
                    );
                    return None;
                }
                Some((target_canon, from_pkg_id))
            }
            ImportSpecifier::Scoped { package, .. } => {
                self.diagnostics.push(
                    Diagnostic::error(
                        format!(
                            "Scoped package '{package}' in '{spec}' is not yet supported in v1"
                        ),
                        range,
                    )
                    .with_path(from_module.to_path_buf()),
                );
                None
            }
            ImportSpecifier::Package { package, subpath } => {
                let dep_target = self.packages[from_pkg_id.0].deps.get(package).cloned();
                let dep_pkg_id = match dep_target {
                    Some(DepTarget::Package(id)) => id,
                    Some(DepTarget::NotCachedGit { git, tag }) => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Git dependency '{package}' ({git} @ {tag}) is not downloaded locally; run 'sqlm sync' to fetch it"
                                ),
                                range,
                            )
                            .with_path(from_module.to_path_buf()),
                        );
                        return None;
                    }
                    Some(DepTarget::Failed) => {
                        // Already diagnosed when loading the dependency.
                        return None;
                    }
                    None => {
                        if package == "pg" && self.root_dialect == "postgres" {
                            if let Some(res) = self.ensure_bundled_pg_module(subpath) {
                                return Some(res);
                            }
                            self.diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "Module not exported: subpath '{subpath}' is not exported by package 'pg' (available: ., unsafe)"
                                    ),
                                    range,
                                )
                                .with_path(from_module.to_path_buf()),
                            );
                            return None;
                        }
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Unknown package '{package}' (not listed in [dependencies] for '{}')",
                                    self.packages[from_pkg_id.0].name
                                ),
                                range,
                            )
                            .with_path(from_module.to_path_buf()),
                        );
                        return None;
                    }
                };

                let dep_pkg = &self.packages[dep_pkg_id.0];
                let dep_root = dep_pkg.root.clone()?;
                let meta = dep_pkg.meta.as_ref()?;

                let Some(rel_export) = meta.exports.get(subpath) else {
                    let available: Vec<&str> = meta.exports.keys().map(String::as_str).collect();
                    let msg = if subpath == "." {
                        format!(
                            "No root export: package '{package}' has no '.' entry in [package.exports] (available: {})",
                            if available.is_empty() {
                                "none".to_string()
                            } else {
                                available.join(", ")
                            }
                        )
                    } else {
                        format!(
                            "Module not exported: subpath '{subpath}' is not exported by package '{package}' (available: {})",
                            if available.is_empty() {
                                "none".to_string()
                            } else {
                                available.join(", ")
                            }
                        )
                    };
                    self.diagnostics
                        .push(Diagnostic::error(msg, range).with_path(from_module.to_path_buf()));
                    return None;
                };

                let target = dep_root.join(rel_export);
                let target_canon = canonical_or_normalized(&target);
                if !target_canon.starts_with(&dep_root) {
                    self.diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "Import outside root: export '{subpath}' of package '{package}' ('{}') escapes package root",
                                rel_export.display()
                            ),
                            range,
                        )
                        .with_path(from_module.to_path_buf()),
                    );
                    return None;
                }

                if !self.overrides.contains_key(&target_canon) && !target.exists() {
                    self.diagnostics.push(
                        Diagnostic::error(
                            format!(
                                "Exported file '{}' for '{spec}' in package '{package}' not found",
                                rel_export.display()
                            ),
                            range,
                        )
                        .with_path(from_module.to_path_buf()),
                    );
                    return None;
                }

                Some((target_canon, dep_pkg_id))
            }
        }
    }

    fn load_module(&mut self, path: &Path, pkg_id: PackageId) {
        let canonical = canonical_or_normalized(path);
        if self.visited.contains(&canonical) {
            return;
        }
        if !self.overrides.contains_key(&canonical) && !canonical.exists() {
            self.diagnostics.push(Diagnostic::error(
                format!("Module file not found '{}'", path.display()),
                TextRange::default(),
            ));
            return;
        }

        if let Some(cycle_pos) = self.visiting.iter().position(|p| p == &canonical) {
            let mut names: Vec<String> = self.visiting[cycle_pos..]
                .iter()
                .map(|p| {
                    p.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_string()
                })
                .collect();
            names.push(
                canonical
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_string(),
            );
            self.diagnostics.push(
                Diagnostic::error(
                    format!("Import cycle detected: {}", names.join(" -> ")),
                    TextRange::default(),
                )
                .with_path(canonical),
            );
            return;
        }

        if self.visited.contains(&canonical) {
            return;
        }

        let is_immutable_git = !self.overrides.contains_key(&canonical)
            && self
                .git_package_roots
                .iter()
                .any(|root| canonical.starts_with(root));

        let cached_mod = if is_immutable_git {
            immutable_module_cache()
                .read()
                .ok()
                .and_then(|map| map.get(&canonical).cloned())
        } else {
            None
        };

        let module = if let Some(m) = cached_mod {
            m
        } else {
            let source = if let Some(s) = self.overrides.get(&canonical) {
                s.clone()
            } else {
                match std::fs::read_to_string(&canonical) {
                    Ok(s) => s,
                    Err(e) => {
                        self.diagnostics.push(
                            Diagnostic::error(
                                format!("Failed to read '{}': {e}", canonical.display()),
                                TextRange::default(),
                            )
                            .with_path(canonical),
                        );
                        return;
                    }
                }
            };

            let parsed = parse_sqlm(&source);
            let had_parse_errors = !parsed.errors.is_empty();
            for diag in parsed.errors {
                self.diagnostics.push(diag.with_path(canonical.clone()));
            }

            let (module, lower_errors) = lower_module(&parsed.syntax, canonical.clone(), source);
            let had_lower_errors = !lower_errors.is_empty();
            for diag in lower_errors {
                self.diagnostics.push(diag.with_path(canonical.clone()));
            }

            if is_immutable_git && !had_parse_errors && !had_lower_errors {
                if let Ok(mut map) = immutable_module_cache().write() {
                    map.insert(canonical.clone(), module.clone());
                }
            }
            module
        };

        let is_dep = self.packages[pkg_id.0].is_dependency;
        let pkg_name = self.packages[pkg_id.0].name.clone();

        if !module.requires_tables.is_empty()
            && self.packages[pkg_id.0].requires_path.as_ref() != Some(&canonical)
        {
            let hint = match &self.packages[pkg_id.0].requires_path {
                Some(rp) => format!("move it to '{}'", rp.display()),
                None => "configure 'requires = \"...\"' in sqlm.toml".to_string(),
            };
            for req in &module.requires_tables {
                self.diagnostics.push(
                    Diagnostic::error(
                        format!(
                            "Misplaced requires: 'requires table {}' is only allowed in the configured requires file ({hint})",
                            req.name
                        ),
                        req.range,
                    )
                    .with_path(canonical.clone()),
                );
            }
        }

        let mut seen_defs: HashSet<String> = HashSet::new();
        for def in &module.definitions {
            if !seen_defs.insert(def.name.clone()) {
                self.diagnostics.push(
                    Diagnostic::error(format!("Duplicate definition '{}'", def.name), def.range)
                        .with_path(canonical.clone()),
                );
            }
            if is_dep && matches!(def.kind, DefKind::Query | DefKind::Mut) {
                self.diagnostics.push(
                    Diagnostic::error(
                        format!(
                            "Entry point in a package: {} '{}' is not allowed in dependency package '{}'",
                            def.kind.as_str(),
                            def.name,
                            pkg_name
                        ),
                        def.range,
                    )
                    .with_path(canonical.clone()),
                );
            }
        }
        // Multiple `extern` declarations may share a name (overloads), but cannot collide with a non-extern definition.
        for ext in &module.externs {
            if seen_defs.contains(&ext.name) {
                self.diagnostics.push(
                    Diagnostic::error(
                        format!("Extern '{}' collides with definition '{}'", ext.name, ext.name),
                        ext.range,
                    )
                    .with_path(canonical.clone()),
                );
            }
        }

        let imports = module.imports.clone();
        let reexports = module.reexports.clone();
        self.modules.insert(canonical.clone(), module);
        self.module_package.insert(canonical.clone(), pkg_id);

        self.visiting.push(canonical.clone());

        for imp in &imports {
            if let Some((target_path, target_pkg)) =
                self.resolve_specifier(&canonical, pkg_id, &imp.source, imp.range)
            {
                self.resolved_edges
                    .insert((canonical.clone(), imp.source.clone()), target_path.clone());
                self.load_module(&target_path, target_pkg);
            }
        }

        for reexp in &reexports {
            if !is_relative_spec(&reexp.source) {
                self.diagnostics.push(
                    Diagnostic::error(
                        format!(
                            "Re-exporting from a dependency ('{}') is not supported in v1",
                            reexp.source
                        ),
                        reexp.range,
                    )
                    .with_path(canonical.clone()),
                );
                continue;
            }
            if let Some((target_path, target_pkg)) =
                self.resolve_specifier(&canonical, pkg_id, &reexp.source, reexp.range)
            {
                self.resolved_edges
                    .insert((canonical.clone(), reexp.source.clone()), target_path.clone());
                self.load_module(&target_path, target_pkg);
            }
        }

        self.visiting.pop();
        self.visited.insert(canonical.clone());
        self.load_order.push(canonical);
    }
}

pub fn resolve_project_with_config(
    entry_paths: &[PathBuf],
    schema: Schema,
    config: Option<&ProjectConfig>,
    overrides: &HashMap<PathBuf, String>,
) -> (ResolvedProject, Vec<Diagnostic>) {
    resolve_project_with_options(entry_paths, schema, config, overrides, FetchPolicy::CacheOnly)
}

pub fn resolve_project_with_options(
    entry_paths: &[PathBuf],
    schema: Schema,
    config: Option<&ProjectConfig>,
    overrides: &HashMap<PathBuf, String>,
    policy: FetchPolicy,
) -> (ResolvedProject, Vec<Diagnostic>) {
    let mut loader = Loader::new(config, overrides, policy);
    for entry in entry_paths {
        loader.load_module(entry, PackageId(0));
    }

    let modules = loader.modules;
    let module_package = loader.module_package;
    let packages = loader.packages;
    let resolved_edges = loader.resolved_edges;
    let root_dialect = loader.root_dialect;
    let active_pg_major = loader.active_pg_major;
    let bundled_pg = loader.bundled_pg;
    let mut diagnostics = loader.diagnostics;

    // 1. Build per-module exports tables (fn/expr, extern overload sets, and extern types)
    //    in post-order so transitive re-exports collapse directly to the original definition.
    let mut exports_env: HashMap<PathBuf, HashMap<String, ResolvedFn>> = HashMap::new();
    let mut extern_exports_env: HashMap<PathBuf, HashMap<String, ResolvedExternSet>> =
        HashMap::new();
    let mut extern_type_exports: HashMap<PathBuf, HashSet<String>> = HashMap::new();
    let mut extern_types: HashSet<String> = HashSet::new();
    let dialect = Dialect::builtin_pg();

    for mod_path in &loader.load_order {
        let Some(module) = modules.get(mod_path) else {
            continue;
        };
        let mut exports: HashMap<String, ResolvedFn> = HashMap::new();
        let mut ext_exports: HashMap<String, ResolvedExternSet> = HashMap::new();
        let mut type_exports: HashSet<String> = HashSet::new();

        for def in &module.definitions {
            if def.exported && matches!(def.kind, DefKind::Fn | DefKind::Expr) {
                exports.insert(
                    def.name.clone(),
                    ResolvedFn {
                        module_path: mod_path.clone(),
                        fn_name: def.name.clone(),
                    },
                );
            }
        }

        for ext in &module.externs {
            if ext.exported {
                ext_exports.entry(ext.name.clone()).or_insert_with(|| ResolvedExternSet {
                    module_path: mod_path.clone(),
                    extern_name: ext.name.clone(),
                });
            }
        }

        for et in &module.extern_types {
            let norm = dialect.normalize_type(&et.name);
            extern_types.insert(norm.clone());
            if et.exported {
                type_exports.insert(norm);
            }
        }

        for reexp in &module.reexports {
            let Some(target_path) = resolved_edges.get(&(mod_path.clone(), reexp.source.clone()))
            else {
                continue;
            };
            let target_exports = exports_env.get(target_path);
            let target_ext_exports = extern_exports_env.get(target_path);
            let target_type_exports = extern_type_exports.get(target_path);
            let target_mod = modules.get(target_path);

            for item in &reexp.items {
                let exported_name = item.local_name().to_string();
                let dup = exports.contains_key(&exported_name)
                    || ext_exports.contains_key(&exported_name)
                    || type_exports.contains(&exported_name);

                if let Some(orig) = target_exports.and_then(|e| e.get(&item.name)).cloned() {
                    if dup {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("Duplicate export name '{exported_name}'"),
                                item.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    } else {
                        exports.insert(exported_name, orig);
                    }
                    continue;
                }

                if let Some(orig_ext) = target_ext_exports.and_then(|e| e.get(&item.name)).cloned()
                {
                    if dup {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("Duplicate export name '{exported_name}'"),
                                item.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    } else {
                        ext_exports.insert(exported_name, orig_ext);
                    }
                    continue;
                }

                if target_type_exports.is_some_and(|s| s.contains(&item.name)) {
                    if dup {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("Duplicate export name '{exported_name}'"),
                                item.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    } else {
                        type_exports.insert(exported_name);
                    }
                    continue;
                }

                let msg = if target_mod.and_then(|m| m.get_def(&item.name)).is_some()
                    || target_mod.is_some_and(|m| m.externs.iter().any(|e| e.name == item.name))
                {
                    format!(
                        "'{}' is not an exported fn, expr, or extern in '{}'",
                        item.name, reexp.source
                    )
                } else {
                    format!("'{}' is not defined in '{}'", item.name, reexp.source)
                };
                diagnostics.push(Diagnostic::error(msg, item.range).with_path(mod_path.clone()));
            }
        }

        exports_env.insert(mod_path.clone(), exports);
        extern_exports_env.insert(mod_path.clone(), ext_exports);
        extern_type_exports.insert(mod_path.clone(), type_exports);
    }

    // 2. Build per-module fn_env and extern_env and validate imports / collisions
    let mut fn_env: HashMap<PathBuf, HashMap<String, ResolvedFn>> = HashMap::new();
    let mut extern_env: HashMap<PathBuf, HashMap<String, ResolvedExternSet>> = HashMap::new();

    for (mod_path, module) in &modules {
        let mut env: HashMap<String, ResolvedFn> = HashMap::new();
        let mut ext_env: HashMap<String, ResolvedExternSet> = HashMap::new();
        let pkg_info = module_package
            .get(mod_path)
            .and_then(|id| packages.get(id.0));
        let is_dep = pkg_info.is_some_and(|p| p.is_dependency);

        for def in &module.definitions {
            if matches!(def.kind, DefKind::Fn | DefKind::Expr) {
                if def.kind == DefKind::Fn {
                    if pkg_info.is_some_and(|p| p.contains_required_table(&def.name)) {
                        diagnostics.push(
                            Diagnostic::error(
                                format!(
                                    "Fn shadows required table: fn '{}' collides with required table '{}'",
                                    def.name, def.name
                                ),
                                def.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    } else if !is_dep && schema.contains_table(&def.name) {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("fn '{}' collides with schema table '{}'", def.name, def.name),
                                def.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    }
                }
                env.insert(
                    def.name.clone(),
                    ResolvedFn {
                        module_path: mod_path.clone(),
                        fn_name: def.name.clone(),
                    },
                );
            }
        }

        for ext in &module.externs {
            ext_env
                .entry(ext.name.clone())
                .or_insert_with(|| ResolvedExternSet {
                    module_path: mod_path.clone(),
                    extern_name: ext.name.clone(),
                });
        }

        for imp in &module.imports {
            let Some(target_path) = resolved_edges.get(&(mod_path.clone(), imp.source.clone()))
            else {
                continue;
            };
            let target_exports = exports_env.get(target_path);
            let target_ext_exports = extern_exports_env.get(target_path);
            let target_type_exports = extern_type_exports.get(target_path);
            let target_mod = modules.get(target_path);

            for item in &imp.items {
                let local = item.local_name().to_string();

                if let Some(orig) = target_exports.and_then(|e| e.get(&item.name)).cloned() {
                    let orig_kind = modules
                        .get(&orig.module_path)
                        .and_then(|m| m.get_def(&orig.fn_name))
                        .map(|d| d.kind);

                    if orig_kind == Some(DefKind::Fn) {
                        if pkg_info.is_some_and(|p| p.contains_required_table(&local)) {
                            diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "Fn shadows required table: imported fn '{}' collides with required table '{}'",
                                        local, local
                                    ),
                                    item.range,
                                )
                                .with_path(mod_path.clone()),
                            );
                        } else if !is_dep && schema.contains_table(&local) {
                            diagnostics.push(
                                Diagnostic::error(
                                    format!(
                                        "Imported fn '{}' collides with schema table '{}'",
                                        local, local
                                    ),
                                    item.range,
                                )
                                .with_path(mod_path.clone()),
                            );
                        }
                    }
                    if env.contains_key(&local)
                        || ext_env.contains_key(&local)
                        || module.get_def(&local).is_some()
                    {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("Name '{}' is already defined or imported", local),
                                item.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    }
                    env.insert(local, orig);
                    continue;
                }

                if let Some(orig_ext) = target_ext_exports.and_then(|e| e.get(&item.name)).cloned()
                {
                    if env.contains_key(&local)
                        || ext_env.contains_key(&local)
                        || module.get_def(&local).is_some()
                    {
                        diagnostics.push(
                            Diagnostic::error(
                                format!("Name '{}' is already defined or imported", local),
                                item.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                    }
                    ext_env.insert(local, orig_ext);
                    continue;
                }

                if target_type_exports.is_some_and(|s| s.contains(&item.name)) {
                    extern_types.insert(dialect.normalize_type(&item.name));
                    continue;
                }

                let msg = if target_mod.and_then(|m| m.get_def(&item.name)).is_some()
                    || target_mod.is_some_and(|m| m.externs.iter().any(|e| e.name == item.name))
                {
                    format!(
                        "'{}' is not an exported fn, expr, or extern in '{}'",
                        item.name, imp.source
                    )
                } else {
                    format!("'{}' is not defined in '{}'", item.name, imp.source)
                };
                diagnostics.push(Diagnostic::error(msg, item.range).with_path(mod_path.clone()));
            }
        }

        fn_env.insert(mod_path.clone(), env);
        extern_env.insert(mod_path.clone(), ext_env);
    }

    // 3. Bubble up required tables across the dependency graph, bind to root schema.sql,
    //    and validate column compatibility (diagnostics always point at root config / schema).
    let table_bindings: BTreeMap<String, String> = config
        .map(|cfg| {
            cfg.table_bindings
                .iter()
                .map(|(k, v)| (fold_table_name(k), fold_table_name(v)))
                .collect()
        })
        .unwrap_or_default();

    let root_manifest_path = config.map(|c| canonical_or_normalized(&c.root).join("sqlm.toml"));
    let schema_diag_path = schema.path.clone().or_else(|| root_manifest_path.clone());
    let config_diag_path = root_manifest_path.clone().or_else(|| schema.path.clone());

    let mut resolved_bindings: HashMap<(PackageId, String), String> = HashMap::new();

    // Collect every reachable dependency package with the dependency chain from root.
    let mut dep_chains: Vec<(PackageId, Vec<PackageId>)> = Vec::new();
    let mut seen_dep_pkgs: HashSet<PackageId> = HashSet::new();
    fn collect_dep_chains(
        packages: &[PackageInfo],
        cur_id: PackageId,
        chain: &mut Vec<PackageId>,
        seen: &mut HashSet<PackageId>,
        out: &mut Vec<(PackageId, Vec<PackageId>)>,
    ) {
        for target in packages[cur_id.0].deps.values() {
            if let DepTarget::Package(child_id) = *target {
                if seen.insert(child_id) {
                    chain.push(child_id);
                    out.push((child_id, chain.clone()));
                    collect_dep_chains(packages, child_id, chain, seen, out);
                    chain.pop();
                }
            }
        }
    }
    if !packages.is_empty() {
        let mut chain = Vec::new();
        collect_dep_chains(&packages, PackageId(0), &mut chain, &mut seen_dep_pkgs, &mut dep_chains);
    }

    // Check dependency package requirements (every required table MUST be bound at root).
    for (pkg_id, chain) in dep_chains {
        let pkg = &packages[pkg_id.0];
        if pkg.required_tables.is_empty() {
            continue;
        }
        let chain_desc = format_requirement_chain(&packages, &chain);
        for (req_name, decl) in &pkg.required_tables {
            bind_and_check_required_table(
                pkg_id,
                req_name,
                decl,
                &chain_desc,
                true,
                &table_bindings,
                &schema,
                &dialect,
                config_diag_path.as_ref(),
                schema_diag_path.as_ref(),
                &mut resolved_bindings,
                &mut diagnostics,
            );
        }
    }

    // Check root project's own required tables when bound in [table_bindings] or matched in schema.sql.
    if let Some(root_pkg) = packages.first() {
        let chain_desc = format!("required by {}", format_pkg_label(root_pkg));
        for (req_name, decl) in &root_pkg.required_tables {
            bind_and_check_required_table(
                PackageId(0),
                req_name,
                decl,
                &chain_desc,
                false,
                &table_bindings,
                &schema,
                &dialect,
                config_diag_path.as_ref(),
                schema_diag_path.as_ref(),
                &mut resolved_bindings,
                &mut diagnostics,
            );
        }
    }

    // 4. Validate dependency `min_versions` against the root project's active dialect major version.
    if let Some(active_major) = active_pg_major {
        for pkg in &packages {
            if !pkg.is_dependency {
                continue;
            }
            let Some(meta) = &pkg.meta else {
                continue;
            };
            if let Some(min_raw) = meta.min_versions.get(&root_dialect) {
                if let Some(req_major) = parse_major_version(min_raw) {
                    if active_major < req_major {
                        let mut d = Diagnostic::error(
                            format!(
                                "Database version too old: package '{}' requires {} >= {}, but project targets {} {}",
                                meta.name, root_dialect, req_major, root_dialect, active_major
                            ),
                            TextRange::default(),
                        );
                        if let Some(ref p) = config_diag_path {
                            d = d.with_path(p.clone());
                        }
                        diagnostics.push(d);
                    }
                }
            }
        }
    }

    (
        ResolvedProject {
            schema,
            dialect,
            modules,
            fn_env,
            exports_env,
            extern_env,
            extern_exports_env,
            extern_types,
            extern_type_exports,
            packages,
            module_package,
            table_bindings,
            resolved_bindings,
            active_pg_major,
            bundled_pg,
        },
        diagnostics,
    )
}

fn format_pkg_label(pkg: &PackageInfo) -> String {
    match pkg.meta.as_ref() {
        Some(m) => format!("{} {}", m.name, m.version),
        None => pkg.name.clone(),
    }
}

fn format_requirement_chain(packages: &[PackageInfo], chain: &[PackageId]) -> String {
    let Some((&leaf_id, ancestors)) = chain.split_last() else {
        return String::new();
    };
    let leaf = format_pkg_label(&packages[leaf_id.0]);
    if ancestors.is_empty() {
        format!("required by {leaf}")
    } else {
        let via = ancestors
            .iter()
            .rev()
            .map(|id| format_pkg_label(&packages[id.0]))
            .collect::<Vec<_>>()
            .join(" via ");
        format!("required by {leaf} via {via}")
    }
}

fn lookup_table_binding<'a>(
    bindings: &'a BTreeMap<String, String>,
    req_name: &str,
) -> Option<&'a str> {
    if let Some(v) = bindings.get(req_name) {
        return Some(v.as_str());
    }
    if let Some(bare) = req_name.strip_prefix("public.") {
        return bindings.get(bare).map(String::as_str);
    }
    if !req_name.contains('.') {
        return bindings.get(&format!("public.{req_name}")).map(String::as_str);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn bind_and_check_required_table(
    pkg_id: PackageId,
    req_name: &str,
    decl: &TableSchema,
    chain_desc: &str,
    must_bind: bool,
    table_bindings: &BTreeMap<String, String>,
    schema: &Schema,
    dialect: &Dialect,
    config_diag_path: Option<&PathBuf>,
    schema_diag_path: Option<&PathBuf>,
    resolved_bindings: &mut HashMap<(PackageId, String), String>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let actual_tbl = if let Some(phys_target) = lookup_table_binding(table_bindings, req_name) {
        match schema.get_table(phys_target) {
            Some(tbl) => tbl,
            None => {
                let mut d = Diagnostic::error(
                    format!(
                        "Unbound required table: '{req_name}' ({chain_desc}) is mapped to '{phys_target}' in [table_bindings], which does not exist in schema.sql"
                    ),
                    TextRange::default(),
                );
                if let Some(p) = config_diag_path {
                    d = d.with_path(p.clone());
                }
                diagnostics.push(d);
                return;
            }
        }
    } else if let Some(tbl) = schema.get_table(req_name) {
        tbl
    } else {
        if must_bind {
            let mut d = Diagnostic::error(
                format!(
                    "Unbound required table: '{req_name}' ({chain_desc}); add it to schema.sql or map it in [table_bindings] in sqlm.toml"
                ),
                TextRange::default(),
            );
            if let Some(p) = config_diag_path {
                d = d.with_path(p.clone());
            }
            diagnostics.push(d);
        }
        return;
    };

    resolved_bindings.insert((pkg_id, decl.name.clone()), actual_tbl.name.clone());

    for req_col in &decl.columns {
        let req_norm = dialect.normalize_type(&req_col.type_sql);
        let req_suffix = if req_col.nullable { "?" } else { "!" };
        match actual_tbl.get_column(&req_col.name) {
            None => {
                let mut d = Diagnostic::error(
                    format!(
                        "Incompatible required table: '{req_name}' ({chain_desc}) requires column '{} {}{}', which is missing from physical table '{}'",
                        req_col.name, req_norm, req_suffix, actual_tbl.name
                    ),
                    actual_tbl.name_range,
                );
                if let Some(p) = schema_diag_path {
                    d = d.with_path(p.clone());
                }
                diagnostics.push(d);
            }
            Some(actual_col) => {
                let actual_resolved = schema.resolve_domain(&actual_col.type_sql);
                let actual_norm = dialect.normalize_type(&actual_resolved);
                if actual_norm != req_norm {
                    let mut d = Diagnostic::error(
                        format!(
                            "Incompatible required table: column '{}' of '{req_name}' ({chain_desc}) expects type '{}', but physical table '{}' has '{}' (normalized: '{}')",
                            req_col.name, req_norm, actual_tbl.name, actual_col.type_sql, actual_norm
                        ),
                        actual_tbl.name_range,
                    );
                    if let Some(p) = schema_diag_path {
                        d = d.with_path(p.clone());
                    }
                    diagnostics.push(d);
                }
                if actual_col.nullable && !req_col.nullable {
                    let mut d = Diagnostic::error(
                        format!(
                            "Incompatible required table: column '{}' of '{req_name}' ({chain_desc}) requires non-null ({req_norm}!), but physical table '{}' has nullable column",
                            req_col.name, actual_tbl.name
                        ),
                        actual_tbl.name_range,
                    );
                    if let Some(p) = schema_diag_path {
                        d = d.with_path(p.clone());
                    }
                    diagnostics.push(d);
                }
            }
        }
    }
}
