use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rowan::TextRange;

use crate::ast::{DefKind, Definition, Module, lower_module};
use crate::diagnostic::Diagnostic;
use crate::parser::parse_sqlm;
use crate::schema::Schema;

pub const POSTGRES_SRFS: &[&str] = &[
    "unnest",
    "generate_series",
    "generate_subscripts",
    "json_each",
    "json_each_text",
    "jsonb_each",
    "jsonb_each_text",
    "json_array_elements",
    "json_array_elements_text",
    "jsonb_array_elements",
    "jsonb_array_elements_text",
    "json_object_keys",
    "jsonb_object_keys",
    "json_to_recordset",
    "jsonb_to_recordset",
    "json_populate_recordset",
    "jsonb_populate_recordset",
    "regexp_matches",
    "regexp_split_to_table",
    "string_to_table",
];

pub fn is_postgres_srf(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    POSTGRES_SRFS.contains(&lower.as_str())
}

#[derive(Debug, Clone)]
pub struct ResolvedFn {
    pub module_path: PathBuf,
    pub fn_name: String,
}

#[derive(Debug, Clone)]
pub struct ResolvedProject {
    pub schema: Schema,
    pub modules: BTreeMap<PathBuf, Module>,
    pub fn_env: HashMap<PathBuf, HashMap<String, ResolvedFn>>,
}

impl ResolvedProject {
    pub fn get_fn(&self, module_path: &Path, name: &str) -> Option<(&PathBuf, &Definition)> {
        let resolved = self.fn_env.get(module_path)?.get(name)?;
        let module = self.modules.get(&resolved.module_path)?;
        let def = module.get_def(&resolved.fn_name)?;
        Some((&resolved.module_path, def))
    }
}

pub fn resolve_project(
    entry_paths: &[PathBuf],
    schema: Schema,
) -> Result<ResolvedProject, Vec<Diagnostic>> {
    let (project, errors) = resolve_project_with_overrides(entry_paths, schema, &HashMap::new());
    if errors.is_empty() {
        Ok(project)
    } else {
        Err(errors)
    }
}

pub fn resolve_project_with_overrides(
    entry_paths: &[PathBuf],
    schema: Schema,
    overrides: &HashMap<PathBuf, String>,
) -> (ResolvedProject, Vec<Diagnostic>) {
    let mut modules: BTreeMap<PathBuf, Module> = BTreeMap::new();
    let mut visiting: Vec<PathBuf> = Vec::new();
    let mut visited: HashSet<PathBuf> = HashSet::new();
    let mut errors: Vec<Diagnostic> = Vec::new();

    fn load(
        path: &Path,
        overrides: &HashMap<PathBuf, String>,
        modules: &mut BTreeMap<PathBuf, Module>,
        visiting: &mut Vec<PathBuf>,
        visited: &mut HashSet<PathBuf>,
        errors: &mut Vec<Diagnostic>,
    ) {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if !overrides.contains_key(&canonical) && !canonical.exists() {
            errors.push(Diagnostic::error(
                format!("Module file not found '{}'", path.display()),
                TextRange::default(),
            ));
            return;
        }

        if let Some(cycle_pos) = visiting.iter().position(|p| p == &canonical) {
            let mut names: Vec<String> = visiting[cycle_pos..]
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
            errors.push(
                Diagnostic::error(
                    format!("Import cycle detected: {}", names.join(" -> ")),
                    TextRange::default(),
                )
                .with_path(canonical),
            );
            return;
        }

        if visited.contains(&canonical) {
            return;
        }

        let source = if let Some(s) = overrides.get(&canonical) {
            s.clone()
        } else {
            match std::fs::read_to_string(&canonical) {
                Ok(s) => s,
                Err(e) => {
                    errors.push(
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
            errors.push(diag.with_path(canonical.clone()));
        }

        let (module, lower_errors) = lower_module(&parsed.syntax, canonical.clone(), source);
        for diag in lower_errors {
            errors.push(diag.with_path(canonical.clone()));
        }

        // Check duplicate definition names in the same file
        let mut seen_defs: HashSet<String> = HashSet::new();
        for def in &module.definitions {
            if !seen_defs.insert(def.name.clone()) {
                errors.push(
                    Diagnostic::error(
                        format!("Duplicate definition '{}'", def.name),
                        def.range,
                    )
                    .with_path(canonical.clone()),
                );
            }
        }

        let imports = module.imports.clone();
        modules.insert(canonical.clone(), module);

        visiting.push(canonical.clone());
        let parent_dir = canonical.parent().unwrap_or_else(|| Path::new("."));
        for imp in &imports {
            let target = parent_dir.join(&imp.source);
            let target_canonical = target.canonicalize().unwrap_or_else(|_| target.clone());
            if !overrides.contains_key(&target_canonical) && !target.exists() {
                errors.push(
                    Diagnostic::error(
                        format!("Imported module '{}' not found", imp.source),
                        imp.range,
                    )
                    .with_path(canonical.clone()),
                );
                continue;
            }
            load(&target, overrides, modules, visiting, visited, errors);
        }
        visiting.pop();
        visited.insert(canonical);
    }

    for entry in entry_paths {
        load(
            entry,
            overrides,
            &mut modules,
            &mut visiting,
            &mut visited,
            &mut errors,
        );
    }

    // Build per-module fn_env and validate imports / collisions (even if there were parse errors,
    // so LSP hover / goto-def still work on the valid parts of the file)
    let mut fn_env: HashMap<PathBuf, HashMap<String, ResolvedFn>> = HashMap::new();

    for (mod_path, module) in &modules {
        let mut env: HashMap<String, ResolvedFn> = HashMap::new();

        for def in &module.definitions {
            if matches!(def.kind, DefKind::Fn | DefKind::Expr) {
                if def.kind == DefKind::Fn && schema.tables.contains_key(&def.name) {
                    errors.push(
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

        let parent_dir = mod_path.parent().unwrap_or_else(|| Path::new("."));
        for imp in &module.imports {
            let target_path = match parent_dir.join(&imp.source).canonicalize() {
                Ok(p) => p,
                Err(_) => continue,
            };
            let target_mod = match modules.get(&target_path) {
                Some(m) => m,
                None => continue,
            };
            for item in &imp.items {
                let target_def = match target_mod.get_def(&item.name) {
                    Some(d) => d,
                    None => {
                        errors.push(
                            Diagnostic::error(
                                format!("'{}' is not defined in '{}'", item.name, imp.source),
                                item.range,
                            )
                            .with_path(mod_path.clone()),
                        );
                        continue;
                    }
                };
                if !matches!(target_def.kind, DefKind::Fn | DefKind::Expr) || !target_def.exported {
                    errors.push(
                        Diagnostic::error(
                            format!(
                                "'{}' is not an exported fn or expr in '{}'",
                                item.name, imp.source
                            ),
                            item.range,
                        )
                        .with_path(mod_path.clone()),
                    );
                    continue;
                }
                let local = item.local_name().to_string();
                if target_def.kind == DefKind::Fn && schema.tables.contains_key(&local) {
                    errors.push(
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
                if env.contains_key(&local) || module.get_def(&local).is_some() {
                    errors.push(
                        Diagnostic::error(
                            format!("Name '{}' is already defined or imported", local),
                            item.range,
                        )
                        .with_path(mod_path.clone()),
                    );
                }
                env.insert(
                    local,
                    ResolvedFn {
                        module_path: target_path.clone(),
                        fn_name: target_def.name.clone(),
                    },
                );
            }
        }

        fn_env.insert(mod_path.clone(), env);
    }

    (
        ResolvedProject {
            schema,
            modules,
            fn_env,
        },
        errors,
    )
}
