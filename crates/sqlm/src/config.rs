use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::codegen::TargetLang;

pub const CURRENT_EDITION: &str = "2026";
pub const SUPPORTED_EDITIONS: &[&str] = &["2026"];
pub const SUPPORTED_DIALECTS: &[&str] = &["postgres"];

pub fn is_supported_edition(edition: &str) -> bool {
    SUPPORTED_EDITIONS.contains(&edition)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GenTargetConfig {
    pub lang: String,
    pub driver: Option<String>,
    pub out: PathBuf,
    pub type_overrides: HashMap<String, String>,
}

impl GenTargetConfig {
    pub fn target_lang(&self) -> Result<TargetLang, String> {
        TargetLang::parse(&self.lang, self.driver.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMeta {
    pub name: String,
    pub version: String,
    pub edition: String,
    pub license: String,
    pub dialects: Vec<String>,
    pub min_versions: BTreeMap<String, String>,
    pub requires: Option<PathBuf>,
    pub exports: BTreeMap<String, PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySpec {
    Git { git: String, tag: String },
    Path { path: PathBuf },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectConfig {
    pub root: PathBuf,
    pub schema: PathBuf,
    pub dialect: String,
    pub dialect_version: Option<String>,
    pub edition: Option<String>,
    pub database_url_env: Option<String>,
    pub sources: Vec<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub requires: Option<PathBuf>,
    pub gen_targets: Vec<GenTargetConfig>,
    pub package: Option<PackageMeta>,
    pub dependencies: BTreeMap<String, DependencySpec>,
    pub table_bindings: BTreeMap<String, String>,
}

impl ProjectConfig {
    pub fn resolve_path(&self, rel: &Path) -> PathBuf {
        if rel.is_absolute() {
            rel.to_path_buf()
        } else {
            self.root.join(rel)
        }
    }

    pub fn schema_path(&self) -> PathBuf {
        self.resolve_path(&self.schema)
    }

    pub fn database_url_env_name(&self) -> &str {
        self.database_url_env.as_deref().unwrap_or("DATABASE_URL")
    }

    pub fn effective_edition(&self) -> &str {
        self.edition
            .as_deref()
            .or_else(|| self.package.as_ref().map(|p| p.edition.as_str()))
            .unwrap_or(CURRENT_EDITION)
    }

    pub fn is_package(&self) -> bool {
        self.package.is_some()
    }

    pub fn source_paths(&self) -> Vec<PathBuf> {
        if self.sources.is_empty() {
            vec![self.root.clone()]
        } else {
            self.sources.iter().map(|s| self.resolve_path(s)).collect()
        }
    }
}

/// Walk upward from `start` looking for `sqlm.toml`.
pub fn find_config(start: &Path) -> Option<PathBuf> {
    let mut dir = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    loop {
        let candidate = dir.join("sqlm.toml");
        if candidate.is_file() {
            return Some(candidate.canonicalize().unwrap_or(candidate));
        }
        dir = dir.parent()?;
    }
}

pub fn load_config(path: &Path) -> Result<ProjectConfig, String> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let root = canonical
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let content = std::fs::read_to_string(&canonical)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    parse_config(&content, root)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawConfig {
    schema: Option<String>,
    dialect: Option<String>,
    dialect_version: Option<String>,
    edition: Option<String>,
    database_url_env: Option<String>,
    #[serde(default)]
    sources: Vec<String>,
    out_dir: Option<String>,
    requires: Option<String>,
    #[serde(default, rename = "gen")]
    gen_targets: Vec<RawGenTarget>,
    package: Option<RawPackage>,
    #[serde(default)]
    dependencies: BTreeMap<String, RawDependency>,
    #[serde(default)]
    table_bindings: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawGenTarget {
    lang: Option<String>,
    driver: Option<String>,
    out: Option<String>,
    #[serde(default)]
    type_overrides: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    name: Option<String>,
    version: Option<String>,
    edition: Option<String>,
    license: Option<String>,
    dialects: Option<Vec<String>>,
    #[serde(default)]
    min_versions: BTreeMap<String, String>,
    requires: Option<String>,
    exports: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDependency {
    git: Option<String>,
    tag: Option<String>,
    path: Option<String>,
}

pub fn validate_package_name(name: &str, context: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err(format!("sqlm.toml: {context} cannot be empty"));
    }
    if name.starts_with('@') {
        return Err(format!(
            "sqlm.toml: {context} '{name}' uses a scoped package name, which is not supported in v1"
        ));
    }
    let valid = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
    if !valid {
        return Err(format!(
            "sqlm.toml: invalid {context} '{name}' (must start with a lowercase letter or digit and contain only lowercase letters, digits, '_', or '-')"
        ));
    }
    Ok(())
}

fn validate_semver(version: &str) -> Result<(), String> {
    let core = version
        .split(['-', '+'])
        .next()
        .unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    let ok = parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    if !ok {
        return Err(format!(
            "sqlm.toml: [package] version '{version}' must be semver (e.g. '0.1.0')"
        ));
    }
    Ok(())
}

fn validate_edition(edition: &str, context: &str) -> Result<(), String> {
    if !is_supported_edition(edition) {
        return Err(format!(
            "sqlm.toml: unsupported edition '{edition}' in {context} (supported: {})",
            SUPPORTED_EDITIONS.join(", ")
        ));
    }
    Ok(())
}

pub fn parse_config(toml_src: &str, root: PathBuf) -> Result<ProjectConfig, String> {
    let raw: RawConfig = toml::from_str(toml_src).map_err(|e| format!("sqlm.toml: {e}"))?;

    let schema = PathBuf::from(raw.schema.unwrap_or_else(|| "schema.sql".to_string()));
    let dialect = match raw.dialect {
        Some(d) => {
            let lower = d.to_ascii_lowercase();
            if !SUPPORTED_DIALECTS.contains(&lower.as_str()) {
                return Err(format!(
                    "sqlm.toml: unsupported dialect '{d}' (only 'postgres' is supported in v1)"
                ));
            }
            lower
        }
        None => "postgres".to_string(),
    };

    if let Some(ref dv) = raw.dialect_version {
        if dv.trim().is_empty() {
            return Err("sqlm.toml: 'dialect_version' cannot be empty".to_string());
        }
    }

    if let Some(ref ed) = raw.edition {
        validate_edition(ed, "top-level 'edition'")?;
    }

    let database_url_env = match raw.database_url_env {
        Some(v) => {
            if v.trim().is_empty() {
                return Err("sqlm.toml: 'database_url_env' cannot be empty".to_string());
            }
            Some(v)
        }
        None => None,
    };

    let sources: Vec<PathBuf> = raw.sources.into_iter().map(PathBuf::from).collect();
    let out_dir = raw.out_dir.map(PathBuf::from);
    let requires = raw.requires.map(PathBuf::from);

    let mut gen_targets = Vec::with_capacity(raw.gen_targets.len());
    for (i, g) in raw.gen_targets.into_iter().enumerate() {
        let lang = g.lang.unwrap_or_default();
        if lang.is_empty() {
            return Err(format!("sqlm.toml: [[gen]] #{i} is missing 'lang'"));
        }
        let out = g.out.unwrap_or_default();
        if out.is_empty() {
            return Err(format!("sqlm.toml: [[gen]] #{i} is missing 'out'"));
        }
        let type_overrides = g
            .type_overrides
            .into_iter()
            .map(|(k, v)| (k.to_ascii_lowercase(), v))
            .collect();
        let target = GenTargetConfig {
            lang,
            driver: g.driver,
            out: PathBuf::from(out),
            type_overrides,
        };
        target.target_lang()?;
        gen_targets.push(target);
    }

    let package = match raw.package {
        Some(p) => {
            let name = p
                .name
                .ok_or_else(|| "sqlm.toml: [package] is missing required field 'name'".to_string())?;
            validate_package_name(&name, "[package] name")?;

            let version = p.version.ok_or_else(|| {
                "sqlm.toml: [package] is missing required field 'version'".to_string()
            })?;
            validate_semver(&version)?;

            let edition = p.edition.ok_or_else(|| {
                "sqlm.toml: [package] is missing required field 'edition'".to_string()
            })?;
            validate_edition(&edition, "[package] edition")?;

            let license = p.license.ok_or_else(|| {
                "sqlm.toml: [package] is missing required field 'license'".to_string()
            })?;
            if license.trim().is_empty() {
                return Err("sqlm.toml: [package] license cannot be empty".to_string());
            }

            let raw_dialects = p.dialects.ok_or_else(|| {
                "sqlm.toml: [package] is missing required field 'dialects'".to_string()
            })?;
            if raw_dialects.is_empty() {
                return Err("sqlm.toml: [package] dialects cannot be empty".to_string());
            }
            let dialects: Vec<String> = raw_dialects
                .into_iter()
                .map(|d| d.to_ascii_lowercase())
                .collect();

            let min_versions: BTreeMap<String, String> = p
                .min_versions
                .into_iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v))
                .collect();

            let raw_exports = p.exports.ok_or_else(|| {
                "sqlm.toml: [package] is missing required section '[package.exports]'".to_string()
            })?;
            let mut exports = BTreeMap::new();
            for (subpath, rel_file) in raw_exports {
                if subpath.is_empty() {
                    return Err(
                        "sqlm.toml: [package.exports] cannot contain an empty subpath (use '.' for the package root)"
                            .to_string(),
                    );
                }
                if rel_file.trim().is_empty() {
                    return Err(format!(
                        "sqlm.toml: [package.exports] entry '{subpath}' has an empty file path"
                    ));
                }
                exports.insert(subpath, PathBuf::from(rel_file));
            }

            Some(PackageMeta {
                name,
                version,
                edition,
                license,
                dialects,
                min_versions,
                requires: p.requires.map(PathBuf::from),
                exports,
            })
        }
        None => None,
    };

    let mut dependencies = BTreeMap::new();
    let mut seen_git_urls: HashMap<String, String> = HashMap::new();
    let mut seen_paths: HashMap<PathBuf, String> = HashMap::new();

    for (key, dep) in raw.dependencies {
        validate_package_name(&key, "dependency name")?;
        let spec = match (dep.git, dep.tag, dep.path) {
            (Some(_), _, Some(_)) | (_, Some(_), Some(_)) => {
                return Err(format!(
                    "sqlm.toml: dependency '{key}' cannot specify both 'path' and 'git'/'tag'"
                ));
            }
            (Some(git), Some(tag), None) => {
                if git.trim().is_empty() {
                    return Err(format!(
                        "sqlm.toml: dependency '{key}' has an empty 'git' URL"
                    ));
                }
                if tag.trim().is_empty() {
                    return Err(format!(
                        "sqlm.toml: dependency '{key}' has an empty 'tag'"
                    ));
                }
                let norm_url = git.trim().trim_end_matches('/').to_string();
                if let Some(prev) = seen_git_urls.insert(norm_url, key.clone()) {
                    return Err(format!(
                        "sqlm.toml: duplicate dependency: '{prev}' and '{key}' both point at git URL '{git}'"
                    ));
                }
                DependencySpec::Git { git, tag }
            }
            (Some(_), None, None) => {
                return Err(format!(
                    "sqlm.toml: git dependency '{key}' must specify an exact 'tag' in v1"
                ));
            }
            (None, Some(_), None) => {
                return Err(format!(
                    "sqlm.toml: dependency '{key}' specifies 'tag' without 'git'"
                ));
            }
            (None, None, Some(path_str)) => {
                if path_str.trim().is_empty() {
                    return Err(format!(
                        "sqlm.toml: dependency '{key}' has an empty 'path'"
                    ));
                }
                let p = PathBuf::from(&path_str);
                let resolved = if p.is_absolute() { p.clone() } else { root.join(&p) };
                let canon = resolved.canonicalize().unwrap_or(resolved);
                if let Some(prev) = seen_paths.insert(canon, key.clone()) {
                    return Err(format!(
                        "sqlm.toml: duplicate dependency: '{prev}' and '{key}' both point at path '{path_str}'"
                    ));
                }
                DependencySpec::Path { path: p }
            }
            (None, None, None) => {
                return Err(format!(
                    "sqlm.toml: dependency '{key}' must specify either {{ git = ..., tag = ... }} or {{ path = ... }}"
                ));
            }
        };
        dependencies.insert(key, spec);
    }

    Ok(ProjectConfig {
        root,
        schema,
        dialect,
        dialect_version: raw.dialect_version,
        edition: raw.edition,
        database_url_env,
        sources,
        out_dir,
        requires,
        gen_targets,
        package,
        dependencies,
        table_bindings: raw.table_bindings,
    })
}

/// Read a single variable from a `.env` file in `dir` (if present).
pub fn read_dotenv_var(dir: &Path, var_name: &str) -> Option<String> {
    let dotenv_path = dir.join(".env");
    let content = std::fs::read_to_string(dotenv_path).ok()?;
    parse_dotenv_var(&content, var_name)
}

/// Parse `var_name` from `.env` file contents.
pub fn parse_dotenv_var(content: &str, var_name: &str) -> Option<String> {
    let mut found = None;
    for raw_line in content.lines() {
        let mut line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim();
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() != var_name {
            continue;
        }
        let v = v.trim();
        let val = if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
            || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
        {
            v[1..v.len() - 1].to_string()
        } else {
            // Strip inline comment preceded by whitespace
            match v.find(" #") {
                Some(idx) => v[..idx].trim().to_string(),
                None => v.to_string(),
            }
        };
        found = Some(val);
    }
    found
}

/// Resolve a database connection URL in priority order:
/// 1. Explicit CLI flag (`--database-url`)
/// 2. Process environment variable `env_var_name`
/// 3. `.env` file in any of `search_dirs` (first match wins)
pub fn resolve_database_url(
    explicit: Option<&str>,
    env_var_name: &str,
    search_dirs: &[&Path],
) -> Result<(String, String), String> {
    if let Some(url) = explicit {
        if !url.trim().is_empty() {
            return Ok((url.to_string(), "--database-url".to_string()));
        }
    }
    if let Ok(url) = std::env::var(env_var_name) {
        if !url.trim().is_empty() {
            return Ok((url, format!("env:{env_var_name}")));
        }
    }
    for dir in search_dirs {
        if let Some(url) = read_dotenv_var(dir, env_var_name) {
            if !url.trim().is_empty() {
                return Ok((
                    url,
                    format!("{}:{env_var_name}", dir.join(".env").display()),
                ));
            }
        }
    }
    Err(format!(
        "No database URL found. Set {env_var_name} in your environment or .env, or pass --database-url <url>."
    ))
}
