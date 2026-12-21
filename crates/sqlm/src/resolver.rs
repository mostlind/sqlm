use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use rowan::TextRange;

use crate::ast::{DefKind, Definition, Module, lower_module};
use crate::config::{DependencySpec, PackageMeta, ProjectConfig, load_config};
use crate::diagnostic::{Diagnostic, Severity};
use crate::dialect::{Dialect, ExternDecl};
use crate::packages::{FetchPolicy, sync_project};
use crate::parser::parse_sqlm;
use crate::schema::Schema;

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
        let resolved = self.extern_env.get(module_path)?.get(name)?;
        let module = self.modules.get(&resolved.module_path)?;
        let decls: Vec<&ExternDecl> = module
            .externs
            .iter()
            .filter(|e| e.name == resolved.extern_name)
            .collect();
        if decls.is_empty() {
            None
        } else {
            Some((&resolved.module_path, decls))
        }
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
            loader.loading_pkgs.push(root_canon.clone());
            let deps = loader.load_dependencies(&root_canon, false, &cfg.dependencies);
            loader.packages[0].deps = deps;
            loader.loading_pkgs.pop();
        }

        loader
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
                    self.packages.push(PackageInfo {
                        id: pkg_id,
                        root: Some(canon_dir.clone()),
                        name: meta.name.clone(),
                        is_dependency: true,
                        meta: Some(meta),
                        deps: BTreeMap::new(),
                    });
                    self.packages_by_root.insert(canon_dir.clone(), pkg_id);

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
                    self.packages.push(PackageInfo {
                        id: pkg_id,
                        root: Some(canon_dir.clone()),
                        name: meta.name.clone(),
                        is_dependency: true,
                        meta: Some(meta),
                        deps: BTreeMap::new(),
                    });
                    self.packages_by_root.insert(canon_dir.clone(), pkg_id);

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
        for diag in parsed.errors {
            self.diagnostics.push(diag.with_path(canonical.clone()));
        }

        let (module, lower_errors) = lower_module(&parsed.syntax, canonical.clone(), source);
        for diag in lower_errors {
            self.diagnostics.push(diag.with_path(canonical.clone()));
        }

        let is_dep = self.packages[pkg_id.0].is_dependency;
        let pkg_name = self.packages[pkg_id.0].name.clone();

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
        let is_dep = module_package
            .get(mod_path)
            .and_then(|id| packages.get(id.0))
            .is_some_and(|p| p.is_dependency);

        for def in &module.definitions {
            if matches!(def.kind, DefKind::Fn | DefKind::Expr) {
                if !is_dep && def.kind == DefKind::Fn && schema.tables.contains_key(&def.name) {
                    diagnostics.push(
                        Diagnostic::error(
                            format!("fn '{}' collides with schema table '{}'", def.name, def.name),
                            def.range,
                        )
                        .with_path(mod_path.clone()),
                    );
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

                    if !is_dep
                        && orig_kind == Some(DefKind::Fn)
                        && schema.tables.contains_key(&local)
                    {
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
        },
        diagnostics,
    )
}
