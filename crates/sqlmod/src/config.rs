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

    pub fn source_paths(&self) -> Vec<PathBuf> {
        if self.sources.is_empty() {
            vec![self.root.clone()]
        } else {
            self.sources.iter().map(|s| self.resolve_path(s)).collect()
        }
    }
}

/// Walk upward from `start` looking for `sqlmod.toml`.
pub fn find_config(start: &Path) -> Option<PathBuf> {
    let mut dir = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    loop {
        let candidate = dir.join("sqlmod.toml");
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
                    "sqlmod.toml:{line_no}: [gen.type_overrides] must follow a [[gen]] entry"
                ));
            }
            section = Section::GenTypeOverrides;
            continue;
        }

        if line.starts_with('[') && line.ends_with(']') {
            return Err(format!(
                "sqlmod.toml:{line_no}: unknown section '{line}'"
            ));
        }

        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(format!(
                "sqlmod.toml:{line_no}: expected 'key = value', got '{line}'"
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
                            "sqlmod.toml:{line_no}: unsupported dialect '{d}' (only 'postgres' is supported in v1)"
                        ));
                    }
                    dialect = d.to_ascii_lowercase();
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
                        "sqlmod.toml:{line_no}: unknown top-level key '{other}'"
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
                            "sqlmod.toml:{line_no}: unknown [[gen]] key '{other}'"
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
            return Err(format!("sqlmod.toml: [[gen]] #{i} is missing 'lang'"));
        }
        if target.out.as_os_str().is_empty() {
            return Err(format!("sqlmod.toml: [[gen]] #{i} is missing 'out'"));
        }
        target.target_lang()?;
    }

    Ok(ProjectConfig {
        root,
        schema,
        dialect,
        sources,
        out_dir,
        gen_targets,
    })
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
            "sqlmod.toml:{line_no}: expected quoted string, got '{s}'"
        ))
    }
}

fn parse_toml_string_array(raw: &str, line_no: usize) -> Result<Vec<String>, String> {
    let s = raw.trim();
    if !(s.starts_with('[') && s.ends_with(']')) {
        return Err(format!(
            "sqlmod.toml:{line_no}: expected array [...], got '{s}'"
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
