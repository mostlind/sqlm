use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::codegen::TargetLang;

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
pub struct ProjectConfig {
    pub root: PathBuf,
    pub schema: PathBuf,
    pub dialect: String,
    pub database_url_env: Option<String>,
    pub sources: Vec<PathBuf>,
    pub out_dir: Option<PathBuf>,
    pub gen_targets: Vec<GenTargetConfig>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Section {
    Root,
    Gen,
    GenTypeOverrides,
}

pub fn parse_config(toml: &str, root: PathBuf) -> Result<ProjectConfig, String> {
    let mut schema = PathBuf::from("schema.sql");
    let mut dialect = "postgres".to_string();
    let mut database_url_env: Option<String> = None;
    let mut sources: Vec<PathBuf> = Vec::new();
    let mut out_dir: Option<PathBuf> = None;
    let mut gen_targets: Vec<GenTargetConfig> = Vec::new();

    let mut section = Section::Root;

    for (idx, raw_line) in toml.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }

        if line == "[[gen]]" {
            gen_targets.push(GenTargetConfig {
                lang: String::new(),
                driver: None,
                out: PathBuf::new(),
                type_overrides: HashMap::new(),
            });
            section = Section::Gen;
            continue;
        }

        if line == "[gen.type_overrides]" {
            if gen_targets.is_empty() {
                return Err(format!(
                    "sqlm.toml:{line_no}: [gen.type_overrides] must follow a [[gen]] entry"
                ));
            }
            section = Section::GenTypeOverrides;
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            return Err(format!(
                "sqlm.toml:{line_no}: unknown section '{line}'"
            ));
        }

        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(format!(
                "sqlm.toml:{line_no}: expected 'key = value', got '{line}'"
            ));
        };
        let key = raw_key.trim().trim_matches('"').trim_matches('\'');
        let val = raw_val.trim();

        match section {
            Section::Root => match key {
                "schema" => schema = PathBuf::from(parse_toml_string(val, line_no)?),
                "dialect" => {
                    let d = parse_toml_string(val, line_no)?;
                    if !d.eq_ignore_ascii_case("postgres") {
                        return Err(format!(
                            "sqlm.toml:{line_no}: unsupported dialect '{d}' (only 'postgres' is supported in v1)"
                        ));
                    }
                    dialect = d.to_ascii_lowercase();
                }
                "database_url_env" => {
                    let v = parse_toml_string(val, line_no)?;
                    if v.trim().is_empty() {
                        return Err(format!(
                            "sqlm.toml:{line_no}: 'database_url_env' cannot be empty"
                        ));
                    }
                    database_url_env = Some(v);
                }
                "sources" => {
                    sources = parse_toml_string_array(val, line_no)?
                        .into_iter()
                        .map(PathBuf::from)
                        .collect();
                }
                "out_dir" => out_dir = Some(PathBuf::from(parse_toml_string(val, line_no)?)),
                other => {
                    return Err(format!(
                        "sqlm.toml:{line_no}: unknown top-level key '{other}'"
                    ));
                }
            },
            Section::Gen => {
                let target = gen_targets.last_mut().expect("gen_targets non-empty");
                match key {
                    "lang" => target.lang = parse_toml_string(val, line_no)?,
                    "driver" => target.driver = Some(parse_toml_string(val, line_no)?),
                    "out" => target.out = PathBuf::from(parse_toml_string(val, line_no)?),
                    other => {
                        return Err(format!(
                            "sqlm.toml:{line_no}: unknown [[gen]] key '{other}'"
                        ));
                    }
                }
            }
            Section::GenTypeOverrides => {
                let target = gen_targets.last_mut().expect("gen_targets non-empty");
                let mapped = parse_toml_string(val, line_no)?;
                target
                    .type_overrides
                    .insert(key.to_ascii_lowercase(), mapped);
            }
        }
    }

    for (i, target) in gen_targets.iter().enumerate() {
        if target.lang.is_empty() {
            return Err(format!("sqlm.toml: [[gen]] #{i} is missing 'lang'"));
        }
        if target.out.as_os_str().is_empty() {
            return Err(format!("sqlm.toml: [[gen]] #{i} is missing 'out'"));
        }
        target.target_lang()?;
    }

    Ok(ProjectConfig {
        root,
        schema,
        dialect,
        database_url_env,
        sources,
        out_dir,
        gen_targets,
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

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
        } else if !in_double && ch == '\'' {
            in_single = !in_single;
        } else if !in_single && !in_double && ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_toml_string(raw: &str, line_no: usize) -> Result<String, String> {
    let s = raw.trim();
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        Ok(inner.replace("\\\"", "\"").replace("\\\\", "\\"))
    } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        Ok(s[1..s.len() - 1].to_string())
    } else {
        Err(format!(
            "sqlm.toml:{line_no}: expected quoted string, got '{s}'"
        ))
    }
}

fn parse_toml_string_array(raw: &str, line_no: usize) -> Result<Vec<String>, String> {
    let s = raw.trim();
    if !(s.starts_with('[') && s.ends_with(']')) {
        return Err(format!(
            "sqlm.toml:{line_no}: expected array [...], got '{s}'"
        ));
    }
    let inner = s[1..s.len() - 1].trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for part in inner.split(',') {
        let item = part.trim();
        if item.is_empty() {
            continue;
        }
        out.push(parse_toml_string(item, line_no)?);
    }
    Ok(out)
}
