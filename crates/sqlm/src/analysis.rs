use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rowan::{NodeOrToken, TextRange, TextSize, TokenAtOffset};

use crate::ast::{
    CteBody, DefKind, Definition, Stmt, TableFactor, ident_text, lower_stmt, table_default_alias,
    table_ref_name_and_range,
};
use crate::compiler::Compiler;
use crate::diagnostic::Diagnostic;
use crate::parser::parse_sqlm;
use crate::resolver::{
    DepTarget, ImportSpecifier, ResolvedProject, TableLookup, parse_import_specifier,
    resolve_project_with_config,
};
use crate::schema::{Schema, load_schema};
use crate::syntax::{SyntaxKind, SyntaxNode, SyntaxToken};
use crate::types::{ColumnType, RowType, TypeChecker, normalize_pg_type};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverInfo {
    pub range: TextRange,
    pub contents: String,
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GotoTarget {
    pub path: PathBuf,
    pub range: TextRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Column,
    Function,
    Table,
    Param,
    Keyword,
    File,
    Folder,
    Module,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionEntry {
    pub label: String,
    pub detail: String,
    pub kind: CompletionKind,
    pub insert_text: Option<String>,
    pub is_snippet: bool,
    pub additional_edits: Vec<TextEditInfo>,
}

impl CompletionEntry {
    fn new(label: impl Into<String>, detail: impl Into<String>, kind: CompletionKind) -> Self {
        Self {
            label: label.into(),
            detail: detail.into(),
            kind,
            insert_text: None,
            is_snippet: false,
            additional_edits: Vec::new(),
        }
    }

    fn with_snippet(mut self, snippet: impl Into<String>) -> Self {
        self.insert_text = Some(snippet.into());
        self.is_snippet = true;
        self
    }

    fn with_edit(mut self, edit: TextEditInfo) -> Self {
        self.additional_edits.push(edit);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureHelpInfo {
    pub label: String,
    pub parameters: Vec<String>,
    pub active_parameter: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEditInfo {
    pub range: TextRange,
    pub new_text: String,
}

/// Walk upward from `start` looking for `sqlm.toml` (using its `schema` path)
/// or falling back to `schema.sql`.
pub fn find_schema_sql(start: &Path) -> Option<PathBuf> {
    if let Some(cfg_path) = crate::config::find_config(start) {
        if let Ok(cfg) = crate::config::load_config(&cfg_path) {
            let sp = cfg.schema_path();
            if sp.is_file() {
                return Some(sp.canonicalize().unwrap_or(sp));
            }
        }
    }

    let mut dir = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    loop {
        let dot_sqlm = dir.join(".sqlm").join("schema.sql");
        if dot_sqlm.is_file() {
            return Some(dot_sqlm.canonicalize().unwrap_or(dot_sqlm));
        }
        let candidate = dir.join("schema.sql");
        if candidate.is_file() {
            return Some(candidate.canonicalize().unwrap_or(candidate));
        }
        dir = dir.parent()?;
    }
}

pub fn collect_workspace_sqlm_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        for p in paths {
            if p.is_dir() {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if matches!(
                    name,
                    ".git"
                        | ".sqlm"
                        | "target"
                        | "node_modules"
                        | ".venv"
                        | "venv"
                        | ".uv-cache"
                        | "__pycache__"
                ) {
                    continue;
                }
                walk(&p, out);
            } else if p.extension().is_some_and(|e| e == "sqlm") {
                out.push(p.canonicalize().unwrap_or(p));
            }
        }
    }
    walk(root, &mut out);
    out
}

pub struct Analysis {
    pub project: ResolvedProject,
    pub diagnostics: Vec<Diagnostic>,
}

impl Analysis {
    pub fn for_file(
        path: &Path,
        schema_path: Option<&Path>,
        overrides: &HashMap<PathBuf, String>,
    ) -> Self {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let resolved_schema_path = schema_path
            .map(|p| p.to_path_buf())
            .or_else(|| find_schema_sql(&canonical));

        let mut all_diags = Vec::new();
        let cfg = crate::config::find_config(&canonical).and_then(|cp| {
            match crate::config::load_config(&cp) {
                Ok(c) => Some(c),
                Err(msg) => {
                    all_diags.push(Diagnostic::error(msg, TextRange::default()).with_path(cp));
                    None
                }
            }
        });
        let schema = match resolved_schema_path {
            Some(ref sp) => match load_schema(sp) {
                Ok(s) => s,
                Err(mut diags) => {
                    all_diags.append(&mut diags);
                    Schema::default()
                }
            },
            None => Schema::default(),
        };

        let (project, mut res_diags) =
            resolve_project_with_config(&[canonical.clone()], schema, cfg.as_ref(), overrides);
        all_diags.append(&mut res_diags);

        let mut checker = TypeChecker::new(&project);
        if let Some(module) = project.modules.get(&canonical) {
            for def in &module.definitions {
                if let Err(mut diags) = checker.infer_definition(&canonical, &def.name) {
                    all_diags.append(&mut diags);
                }
            }
        }

        Self {
            project,
            diagnostics: all_diags,
        }
    }

    pub fn for_workspace(
        root_dir: &Path,
        entry_path: &Path,
        schema_path: Option<&Path>,
        overrides: &HashMap<PathBuf, String>,
    ) -> Self {
        let canonical_entry = entry_path
            .canonicalize()
            .unwrap_or_else(|_| entry_path.to_path_buf());
        let resolved_schema_path = schema_path
            .map(|p| p.to_path_buf())
            .or_else(|| find_schema_sql(&canonical_entry))
            .or_else(|| find_schema_sql(root_dir));

        let mut all_diags = Vec::new();
        let cfg = crate::config::find_config(&canonical_entry)
            .or_else(|| crate::config::find_config(root_dir))
            .and_then(|cp| match crate::config::load_config(&cp) {
                Ok(c) => Some(c),
                Err(msg) => {
                    all_diags.push(Diagnostic::error(msg, TextRange::default()).with_path(cp));
                    None
                }
            });
        let schema = match resolved_schema_path {
            Some(ref sp) => match load_schema(sp) {
                Ok(s) => s,
                Err(mut diags) => {
                    all_diags.append(&mut diags);
                    Schema::default()
                }
            },
            None => Schema::default(),
        };

        let mut entries = collect_workspace_sqlm_files(root_dir);
        if !entries.contains(&canonical_entry) {
            entries.push(canonical_entry.clone());
        }

        let (project, mut res_diags) =
            resolve_project_with_config(&entries, schema, cfg.as_ref(), overrides);
        all_diags.append(&mut res_diags);

        let mut checker = TypeChecker::new(&project);
        if let Some(module) = project.modules.get(&canonical_entry) {
            for def in &module.definitions {
                if let Err(mut diags) = checker.infer_definition(&canonical_entry, &def.name) {
                    all_diags.append(&mut diags);
                }
            }
        }

        Self {
            project,
            diagnostics: all_diags,
        }
    }

    pub fn diagnostics_for(&self, path: &Path) -> Vec<Diagnostic> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        self.diagnostics
            .iter()
            .filter(|d| d.path.as_ref() == Some(&canonical))
            .cloned()
            .collect()
    }

    pub fn hover(&self, path: &Path, offset: TextSize) -> Option<HoverInfo> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let module = self.project.modules.get(&canonical)?;
        let parsed = parse_sqlm(&module.source);
        let token = token_at(&parsed.syntax, offset)?;
        let parent = token.parent()?;

        // 0. Parameter reference or declaration: `$user_id`, `$rows`
        if token.kind() == SyntaxKind::PARAM {
            let param_name = token.text().trim_start_matches('$');
            if let Some(def) = enclosing_def(module, offset) {
                if let Some(p) = def.params.iter().find(|p| p.name == param_name) {
                    return Some(HoverInfo {
                        range: token.text_range(),
                        contents: format!("param {}", crate::types::format_param(p)),
                        doc: None,
                    });
                }
            }
            return None;
        }

        if !token.kind().is_soft_ident() {
            return None;
        }
        let name = ident_text(&token);
        let name = name.as_str();
        let mut checker = TypeChecker::new(&self.project);

        // 1. Definition name: `fn foo`, `query bar`, `mut baz`
        if parent.kind() == SyntaxKind::DEF_ITEM {
            if let Some(def) = module.get_def(name) {
                let sig = checker.infer_definition(&canonical, &def.name).ok()?;
                return Some(HoverInfo {
                    range: token.text_range(),
                    contents: format_def_hover(&sig.format_multiline(), def),
                    doc: def.doc.clone(),
                });
            }
        }

        // 2. Import / re-export item: `from ... import active_users` or `from ... export foo as bar`
        if parent.kind() == SyntaxKind::IMPORT_ITEM {
            if let Some((target_path, target_def)) =
                self.resolve_import_item_node(&canonical, &parent, name)
            {
                let sig = checker
                    .infer_definition(target_path, &target_def.name)
                    .ok()?;
                return Some(HoverInfo {
                    range: token.text_range(),
                    contents: format_def_hover(&sig.format_multiline(), target_def),
                    doc: target_def.doc.clone(),
                });
            }
            if let Some((_, overloads)) = self.project.get_extern(&canonical, name) {
                let sigs: Vec<String> = overloads.iter().map(|e| e.format_signature()).collect();
                let doc = overloads.iter().find_map(|e| e.doc.clone());
                return Some(HoverInfo {
                    range: token.text_range(),
                    contents: sigs.join("\n"),
                    doc,
                });
            }
        }

        // 3. Call expression in table or CTE position: `spend_by_user(...)` or extern built-in
        if parent.kind() == SyntaxKind::CALL_EXPR {
            if let Some((target_path, target_def)) = self.project.get_fn(&canonical, name) {
                let sig = checker
                    .infer_definition(target_path, &target_def.name)
                    .ok()?;
                return Some(HoverInfo {
                    range: token.text_range(),
                    contents: format_def_hover(&sig.format_multiline(), target_def),
                    doc: target_def.doc.clone(),
                });
            }
            if let Some((_, overloads)) = self.project.get_extern(&canonical, name) {
                let sigs: Vec<String> = overloads.iter().map(|e| e.format_signature()).collect();
                let doc = overloads.iter().find_map(|e| e.doc.clone());
                return Some(HoverInfo {
                    range: token.text_range(),
                    contents: sigs.join("\n"),
                    doc,
                });
            }
        }

        // 4. Schema table, required table, or CTE reference: `from users`, `from stripe.charges`, `from my_cte`
        if parent.kind() == SyntaxKind::TABLE_REF {
            let (tbl_name, tbl_range) = table_ref_name_and_range(&parent)
                .unwrap_or_else(|| (name.to_string(), token.text_range()));
            if let Ok(lookup) = self.project.lookup_table(&canonical, &tbl_name) {
                let (tbl, resolve_domains, header) = match lookup {
                    TableLookup::Physical(t) => (t, true, format!("table {}", t.name)),
                    TableLookup::Required {
                        decl,
                        bound_physical,
                        ..
                    } => {
                        let hdr = match bound_physical {
                            Some(phys) => format!("requires table {} (bound to {phys})", decl.name),
                            None => format!("requires table {}", decl.name),
                        };
                        (decl, false, hdr)
                    }
                };
                let row = RowType::new(
                    tbl.columns
                        .iter()
                        .map(|c| {
                            let ty = if resolve_domains {
                                self.project.schema.resolve_domain(&c.type_sql)
                            } else {
                                c.type_sql.clone()
                            };
                            ColumnType {
                                name: c.name.clone(),
                                pg_type: normalize_pg_type(&ty),
                                nullable: c.nullable,
                            }
                        })
                        .collect(),
                );
                return Some(HoverInfo {
                    range: tbl_range,
                    contents: format!("{header} → {}", row.format_multiline()),
                    doc: None,
                });
            }
            let relations = self.relations_in_scope(&canonical, &parsed.syntax, offset);
            if let Some((_, row)) = relations.iter().find(|(a, _)| a == &tbl_name || a == name) {
                return Some(HoverInfo {
                    range: tbl_range,
                    contents: format!("cte {tbl_name} → {}", row.format_multiline()),
                    doc: None,
                });
            }
        }

        // 4b. `requires table <name>` declaration header
        if parent.kind() == SyntaxKind::REQUIRES_TABLE_ITEM {
            if let Some(req) = module
                .requires_tables
                .iter()
                .find(|r| r.name_range.contains_inclusive(offset))
            {
                let header = match self.project.lookup_table(&canonical, &req.name) {
                    Ok(TableLookup::Required {
                        bound_physical: Some(phys),
                        ..
                    }) => format!("requires table {} (bound to {phys})", req.name),
                    _ => format!("requires table {}", req.name),
                };
                let row = RowType::new(
                    req.columns
                        .iter()
                        .map(|c| ColumnType {
                            name: c.name.clone(),
                            pg_type: normalize_pg_type(&c.type_sql),
                            nullable: c.nullable,
                        })
                        .collect(),
                );
                return Some(HoverInfo {
                    range: req.name_range,
                    contents: format!("{header} → {}", row.format_multiline()),
                    doc: req.doc.clone(),
                });
            }
        }

        // 5. Table alias declaration: `from get_user($id) u`
        if parent.kind() == SyntaxKind::TABLE_ALIAS {
            let relations = self.relations_in_scope(&canonical, &parsed.syntax, offset);
            if let Some((_, row)) = relations.iter().find(|(a, _)| a == name) {
                return Some(HoverInfo {
                    range: token.text_range(),
                    contents: format!("alias {name} → {}", row.format_multiline()),
                    doc: None,
                });
            }
        }

        // 6. Column reference (qualified `u.email` or unqualified `created_at`)
        if parent.kind() == SyntaxKind::COLUMN_REF {
            let relations = self.relations_in_scope(&canonical, &parsed.syntax, offset);
            let toks = non_trivia_tokens(&parent);
            if toks.len() >= 3 && toks[1].kind() == SyntaxKind::DOT {
                let qual = ident_text(&toks[0]);
                let qual = qual.as_str();
                let col_name = ident_text(&toks[2]);
                let col_name = col_name.as_str();
                if token.text_range() == toks[0].text_range() {
                    if let Some((_, row)) = relations.iter().find(|(a, _)| a == qual) {
                        return Some(HoverInfo {
                            range: token.text_range(),
                            contents: format!("{qual} → {}", row.format_multiline()),
                            doc: None,
                        });
                    }
                } else if token.text_range() == toks[2].text_range() {
                    if let Some((_, row)) = relations.iter().find(|(a, _)| a == qual) {
                        if let Some(col) = row.get(col_name) {
                            return Some(HoverInfo {
                                range: token.text_range(),
                                contents: format!(
                                    "(column) {qual}.{}: {}",
                                    col.name,
                                    col.value_type().format()
                                ),
                                doc: None,
                            });
                        }
                    }
                }
            } else {
                // Unqualified column: search in-scope relations first
                let matches: Vec<(&str, &ColumnType)> = relations
                    .iter()
                    .filter_map(|(alias, row)| row.get(name).map(|c| (alias.as_str(), c)))
                    .collect();
                if matches.len() == 1 {
                    let (alias, col) = matches[0];
                    return Some(HoverInfo {
                        range: token.text_range(),
                        contents: format!(
                            "(column) {alias}.{}: {}",
                            col.name,
                            col.value_type().format()
                        ),
                        doc: None,
                    });
                }
                // Fallback: SELECT output alias referenced in ORDER BY
                if let Some(def) = enclosing_def(module, offset) {
                    if let Ok(sig) = checker.infer_definition(&canonical, &def.name) {
                        if let Some(col) = sig.returns.as_ref().and_then(|r| r.get(name)) {
                            return Some(HoverInfo {
                                range: token.text_range(),
                                contents: format!(
                                    "(column) {}: {}",
                                    col.name,
                                    col.value_type().format()
                                ),
                                doc: None,
                            });
                        }
                    }
                }
            }
        }

        // 7. SELECT output alias: `rolling_avg(...) as rolling_7d_avg`
        if parent.kind() == SyntaxKind::SELECT_ITEM {
            if let Some(def) = enclosing_def(module, offset) {
                if let Ok(sig) = checker.infer_definition(&canonical, &def.name) {
                    if let Some(col) = sig.returns.as_ref().and_then(|r| r.get(name)) {
                        return Some(HoverInfo {
                            range: token.text_range(),
                            contents: format!(
                                "(column) {}: {}",
                                col.name,
                                col.value_type().format()
                            ),
                            doc: None,
                        });
                    }
                }
            }
        }

        None
    }

    pub fn goto_definition(&self, path: &Path, offset: TextSize) -> Option<GotoTarget> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let module = self.project.modules.get(&canonical)?;
        let parsed = parse_sqlm(&module.source);
        let token = token_at(&parsed.syntax, offset)?;
        if !token.kind().is_soft_ident() {
            return None;
        }
        let name = ident_text(&token);
        let name = name.as_str();
        let parent = token.parent()?;

        // 1. Function call or import/re-export item -> jump to target fn or extern definition
        if parent.kind() == SyntaxKind::CALL_EXPR {
            if let Some((target_path, target_def)) = self.project.get_fn(&canonical, name) {
                return Some(GotoTarget {
                    path: target_path.clone(),
                    range: target_def.range,
                });
            }
            if let Some((target_path, overloads)) = self.project.get_extern(&canonical, name) {
                if let Some(first) = overloads.first() {
                    return Some(GotoTarget {
                        path: target_path.clone(),
                        range: first.range,
                    });
                }
            }
        }
        if parent.kind() == SyntaxKind::IMPORT_ITEM {
            if let Some((target_path, target_def)) =
                self.resolve_import_item_node(&canonical, &parent, name)
            {
                return Some(GotoTarget {
                    path: target_path.clone(),
                    range: target_def.range,
                });
            }
        }

        // 2. Table reference -> jump to CREATE TABLE in schema.sql or `requires table` in requires file
        if parent.kind() == SyntaxKind::TABLE_REF {
            let tbl_name = table_ref_name_and_range(&parent)
                .map(|(n, _)| n)
                .unwrap_or_else(|| name.to_string());
            match self.project.lookup_table(&canonical, &tbl_name) {
                Ok(TableLookup::Physical(tbl)) => {
                    if let Some(schema_path) = self.project.schema.path.as_ref() {
                        return Some(GotoTarget {
                            path: schema_path.clone(),
                            range: tbl.name_range,
                        });
                    }
                }
                Ok(TableLookup::Required {
                    decl,
                    decl_path: Some(dp),
                    ..
                }) => {
                    return Some(GotoTarget {
                        path: dp.clone(),
                        range: decl.name_range,
                    });
                }
                _ => {}
            }
        }

        None
    }

    pub fn compiled_sql(&self, path: &Path) -> Result<String, Vec<Diagnostic>> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let module = self.project.modules.get(&canonical).ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Module '{}' not loaded", canonical.display()),
                TextRange::default(),
            )]
        })?;

        let compiler = Compiler::new(&self.project);
        let mut sections = Vec::new();
        for def in &module.definitions {
            if matches!(def.kind, DefKind::Query | DefKind::Mut) {
                let compiled = compiler.compile_definition(&canonical, &def.name)?;
                sections.push(format!(
                    "-- {}: {}\n{};",
                    compiled.name,
                    compiled.signature.format(),
                    compiled.sql
                ));
            }
        }

        if sections.is_empty() {
            Ok("-- No query or mut entry points in this file (only reusable fn definitions).".to_string())
        } else {
            Ok(sections.join("\n\n"))
        }
    }

    // =========================================================================
    // Phase 6: Completion, Signature Help, Find References, Rename
    // =========================================================================

    pub fn complete(&self, path: &Path, offset: TextSize) -> Vec<CompletionEntry> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let Some(module) = self.project.modules.get(&canonical) else {
            return Vec::new();
        };
        let src = &module.source;
        let off = usize::from(offset).min(src.len());
        let prefix = &src[..off];
        let parsed = parse_sqlm(src);

        // 1. Parameter completion after `$` (e.g. `$` or `$st`)
        if is_param_completion(prefix) {
            if let Some(def) = enclosing_def(module, offset) {
                return def
                    .params
                    .iter()
                    .map(|p| {
                        CompletionEntry::new(
                            format!("${}", p.name),
                            crate::types::format_param_type(p),
                            CompletionKind::Param,
                        )
                    })
                    .collect();
            }
            return Vec::new();
        }

        // 2. Qualified column completion after `alias.` or `alias.prefix`
        if let Some(qualifier) = dot_qualifier_before(prefix) {
            let relations = self.relations_in_scope(&canonical, &parsed.syntax, offset);
            if let Some((_, row)) = relations.iter().find(|(a, _)| a == &qualifier) {
                return row
                    .columns
                    .iter()
                    .map(|c| {
                        CompletionEntry::new(
                            c.name.clone(),
                            c.value_type().format(),
                            CompletionKind::Column,
                        )
                    })
                    .collect();
            }
            return Vec::new();
        }

        // 3. Top-level module position (outside any fn/query/mut definition)
        if enclosing_def(module, offset).is_none() {
            if let Some(partial_path) = import_path_prefix(prefix) {
                return self.complete_import_path(&canonical, &partial_path);
            }
            if let Some(target_rel) = import_items_target_path(prefix) {
                return self.complete_import_items(&canonical, &target_rel);
            }
            return top_level_keyword_completions(prefix);
        }

        let typed_prefix = ident_prefix_before(prefix);

        // 4. Table / function position (after FROM, JOIN, USING, UPDATE, INTO)
        if is_table_position(prefix) {
            let mut items = Vec::new();
            let mut seen_fns: HashSet<String> = HashSet::new();
            for (tbl, bound_phys) in self.project.visible_tables(&canonical) {
                let detail = match bound_phys {
                    Some(phys) => format!("requires table (bound to {phys})"),
                    None => "table".to_string(),
                };
                items.push(CompletionEntry::new(
                    tbl.name.clone(),
                    detail,
                    CompletionKind::Table,
                ));
            }
            let mut checker = TypeChecker::new(&self.project);
            if let Some(env) = self.project.fn_env.get(&canonical) {
                let mut fn_names: Vec<&String> = env.keys().collect();
                fn_names.sort();
                for local_name in fn_names {
                    let resolved = &env[local_name];
                    let detail = checker
                        .infer_definition(&resolved.module_path, &resolved.fn_name)
                        .map(|s| s.format())
                        .unwrap_or_else(|_| "fn".to_string());
                    seen_fns.insert(local_name.clone());
                    items.push(CompletionEntry::new(
                        local_name.clone(),
                        detail,
                        CompletionKind::Function,
                    ));
                }
            }

            // Global safe Postgres set-returning functions (`extern fn`)
            if typed_prefix.len() >= 2 {
                for (name, decls) in self
                    .project
                    .matching_global_dialect_externs(&canonical, typed_prefix)
                {
                    if decls.iter().any(|d| d.kind == crate::dialect::ExternKind::Fn)
                        && seen_fns.insert(name.to_string())
                    {
                        items.push(CompletionEntry::new(
                            name,
                            format_extern_completion_detail(&decls),
                            CompletionKind::Function,
                        ));
                    }
                }
            }

            // Auto-import table `fn`s from declared dependencies (preferring `.` root export)
            for (name, spec, detail) in self.auto_import_dep_candidates(
                &canonical,
                typed_prefix,
                DefKind::Fn,
                &seen_fns,
            ) {
                let edit = import_insert_edit(src, &spec, &name);
                items.push(
                    CompletionEntry::new(
                        name,
                        format!("auto-import from '{spec}' — {detail}"),
                        CompletionKind::Function,
                    )
                    .with_edit(edit),
                );
            }
            return items;
        }

        // 5. General expression/projection position: in-scope columns, params, fns, global built-ins, auto-imports
        let mut items = Vec::new();
        let mut seen_fns: HashSet<String> = HashSet::new();
        let relations = self.relations_in_scope(&canonical, &parsed.syntax, offset);
        if !relations.is_empty() {
            let mut col_counts: HashMap<&str, usize> = HashMap::new();
            for (_, row) in &relations {
                for c in &row.columns {
                    *col_counts.entry(c.name.as_str()).or_insert(0) += 1;
                }
            }
            for (alias, row) in &relations {
                for c in &row.columns {
                    let label = if col_counts.get(c.name.as_str()).copied().unwrap_or(0) > 1
                        && !alias.is_empty()
                    {
                        format!("{alias}.{}", c.name)
                    } else {
                        c.name.clone()
                    };
                    items.push(CompletionEntry::new(
                        label,
                        c.value_type().format(),
                        CompletionKind::Column,
                    ));
                }
            }
        } else {
            // No FROM in scope yet: suggest visible table columns qualified by table
            for (tbl, _) in self.project.visible_tables(&canonical) {
                for c in &tbl.columns {
                    let suffix = if c.nullable { "?" } else { "!" };
                    items.push(CompletionEntry::new(
                        format!("{}.{}", tbl.name, c.name),
                        format!("{}{suffix}", normalize_pg_type(&c.type_sql)),
                        CompletionKind::Column,
                    ));
                }
            }
        }

        if let Some(def) = enclosing_def(module, offset) {
            for p in &def.params {
                items.push(CompletionEntry::new(
                    format!("${}", p.name),
                    crate::types::format_param_type(p),
                    CompletionKind::Param,
                ));
            }
        }

        let mut checker = TypeChecker::new(&self.project);
        if let Some(env) = self.project.fn_env.get(&canonical) {
            let mut fn_names: Vec<&String> = env.keys().collect();
            fn_names.sort();
            for local_name in fn_names {
                let resolved = &env[local_name];
                let detail = checker
                    .infer_definition(&resolved.module_path, &resolved.fn_name)
                    .map(|s| s.format())
                    .unwrap_or_else(|_| "fn".to_string());
                seen_fns.insert(local_name.clone());
                items.push(CompletionEntry::new(
                    local_name.clone(),
                    detail,
                    CompletionKind::Function,
                ));
            }
        }

        if let Some(ext_env) = self.project.extern_env.get(&canonical) {
            for local_name in ext_env.keys() {
                seen_fns.insert(local_name.clone());
            }
        }

        // Global safe dialect built-ins + `pg/unsafe` auto-imports + dependency `expr` auto-imports
        if typed_prefix.len() >= 2 {
            let lower_pref = typed_prefix.to_ascii_lowercase();
            for (syn_name, syn_detail) in [
                ("coalesce", "SQL syntax: coalesce(a, b, ...)"),
                ("nullif", "SQL syntax: nullif(a, b)"),
                ("greatest", "SQL syntax: greatest(a, b, ...)"),
                ("least", "SQL syntax: least(a, b, ...)"),
                ("trim", "SQL syntax: trim(text)"),
            ] {
                if syn_name.starts_with(&lower_pref) && seen_fns.insert(syn_name.to_string()) {
                    items.push(CompletionEntry::new(
                        syn_name,
                        syn_detail,
                        CompletionKind::Function,
                    ));
                }
            }

            for (name, decls) in self
                .project
                .matching_global_dialect_externs(&canonical, typed_prefix)
            {
                if decls.iter().any(|d| d.kind != crate::dialect::ExternKind::Fn)
                    && seen_fns.insert(name.to_string())
                {
                    items.push(CompletionEntry::new(
                        name,
                        format_extern_completion_detail(&decls),
                        CompletionKind::Function,
                    ));
                }
            }

            // `pg/unsafe` auto-import completions
            for (name, decls) in self
                .project
                .matching_unsafe_dialect_externs(&canonical, typed_prefix)
            {
                if seen_fns.insert(name.to_string()) {
                    let edit = import_insert_edit(src, "pg/unsafe", name);
                    items.push(
                        CompletionEntry::new(
                            name,
                            format!(
                                "auto-import from 'pg/unsafe' — {}",
                                format_extern_completion_detail(&decls)
                            ),
                            CompletionKind::Function,
                        )
                        .with_edit(edit),
                    );
                }
            }

            // Dependency `expr` auto-import completions (preferring `.` root export)
            for (name, spec, detail) in self.auto_import_dep_candidates(
                &canonical,
                typed_prefix,
                DefKind::Expr,
                &seen_fns,
            ) {
                let edit = import_insert_edit(src, &spec, &name);
                items.push(
                    CompletionEntry::new(
                        name,
                        format!("auto-import from '{spec}' — {detail}"),
                        CompletionKind::Function,
                    )
                    .with_edit(edit),
                );
            }
        }

        items.extend(sql_body_keyword_completions());

        items
    }

    pub fn signature_help(&self, path: &Path, offset: TextSize) -> Option<SignatureHelpInfo> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let module = self.project.modules.get(&canonical)?;
        let src = &module.source;
        let off = usize::from(offset).min(src.len());

        let (fn_name, active_param) = find_enclosing_call(&src[..off])?;
        let (target_path, target_def) = self.project.get_fn(&canonical, &fn_name)?;
        let mut checker = TypeChecker::new(&self.project);
        let sig = checker
            .infer_definition(target_path, &target_def.name)
            .ok()?;

        let parameters: Vec<String> = sig
            .params
            .iter()
            .map(crate::types::format_param)
            .collect();

        Some(SignatureHelpInfo {
            label: sig.format(),
            parameters,
            active_parameter: active_param,
        })
    }

    pub fn find_references(
        &self,
        path: &Path,
        offset: TextSize,
        include_declaration: bool,
    ) -> Vec<GotoTarget> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let Some(sym) = self.symbol_at(&canonical, offset) else {
            return Vec::new();
        };

        let mut refs = Vec::new();
        match sym {
            SymbolKind::Fn {
                target_path,
                fn_name,
            } => {
                for (mod_path, module) in &self.project.modules {
                    let parsed = parse_sqlm(&module.source);
                    let is_def_mod = mod_path == &target_path;

                    // 1. Definition site
                    if include_declaration && is_def_mod {
                        for node in parsed.syntax.descendants() {
                            if node.kind() == SyntaxKind::DEF_ITEM {
                                if let Some(name_tok) = def_item_name_token(&node) {
                                    if ident_text(&name_tok) == fn_name {
                                        refs.push(GotoTarget {
                                            path: mod_path.clone(),
                                            range: name_tok.text_range(),
                                        });
                                    }
                                }
                            }
                        }
                    }

                    // 2. Import items pointing to (target_path, fn_name)
                    let parent_dir = mod_path.parent().unwrap_or_else(|| Path::new("."));
                    for imp_node in parsed
                        .syntax
                        .descendants()
                        .filter(|n| n.kind() == SyntaxKind::IMPORT_STMT)
                    {
                        let Some(src_tok) = non_trivia_tokens(&imp_node)
                            .into_iter()
                            .find(|t| t.kind() == SyntaxKind::STRING)
                        else {
                            continue;
                        };
                        let raw_src = crate::ast::unquote_string(src_tok.text());
                        let resolved_target = parent_dir
                            .join(&raw_src)
                            .canonicalize()
                            .unwrap_or_else(|_| parent_dir.join(&raw_src));
                        if resolved_target != target_path {
                            continue;
                        }
                        for item_node in imp_node
                            .children()
                            .filter(|c| c.kind() == SyntaxKind::IMPORT_ITEM)
                        {
                            let toks = non_trivia_tokens(&item_node);
                            if let Some(orig_tok) = toks.first() {
                                if ident_text(orig_tok) == fn_name {
                                    refs.push(GotoTarget {
                                        path: mod_path.clone(),
                                        range: orig_tok.text_range(),
                                    });
                                }
                            }
                        }
                    }

                    // 3. Call expressions resolving to (target_path, fn_name)
                    for call_node in parsed
                        .syntax
                        .descendants()
                        .filter(|n| n.kind() == SyntaxKind::CALL_EXPR)
                    {
                        let Some(name_tok) = non_trivia_tokens(&call_node).into_iter().next() else {
                            continue;
                        };
                        let call_name = ident_text(&name_tok);
                        if let Some((tp, td)) = self.project.get_fn(mod_path, &call_name) {
                            if tp == &target_path && td.name == fn_name {
                                refs.push(GotoTarget {
                                    path: mod_path.clone(),
                                    range: name_tok.text_range(),
                                });
                            }
                        }
                    }
                }
            }
            SymbolKind::Param {
                module_path,
                def_range,
                param_name,
            } => {
                if let Some(module) = self.project.modules.get(&module_path) {
                    let parsed = parse_sqlm(&module.source);
                    let target_text = format!("${param_name}");
                    for node in parsed.syntax.descendants() {
                        if !def_range.contains_range(node.text_range()) {
                            continue;
                        }
                        let is_decl = node.kind() == SyntaxKind::PARAM_DEF;
                        let is_use = node.kind() == SyntaxKind::PARAM_EXPR;
                        if (is_decl && include_declaration) || is_use {
                            for tok in non_trivia_tokens(&node) {
                                if tok.kind() == SyntaxKind::PARAM && tok.text() == target_text {
                                    refs.push(GotoTarget {
                                        path: module_path.clone(),
                                        range: tok.text_range(),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            SymbolKind::Table { table_name } => {
                if include_declaration {
                    if let (Some(schema_path), Some(tbl)) = (
                        self.project.schema.path.as_ref(),
                        self.project.schema.get_table(&table_name),
                    ) {
                        refs.push(GotoTarget {
                            path: schema_path.clone(),
                            range: tbl.name_range,
                        });
                    }
                }
                for (mod_path, module) in &self.project.modules {
                    let parsed = parse_sqlm(&module.source);
                    for tbl_node in parsed
                        .syntax
                        .descendants()
                        .filter(|n| n.kind() == SyntaxKind::TABLE_REF)
                    {
                        if let Some((ref_name, ref_range)) = table_ref_name_and_range(&tbl_node) {
                            if self
                                .project
                                .schema
                                .get_table(&ref_name)
                                .map(|t| t.name.as_str())
                                == Some(table_name.as_str())
                            {
                                refs.push(GotoTarget {
                                    path: mod_path.clone(),
                                    range: ref_range,
                                });
                            }
                        }
                    }
                }
            }
        }

        // Deduplicate & sort deterministically
        let mut seen = HashSet::new();
        refs.retain(|r| seen.insert((r.path.clone(), r.range)));
        refs.sort_by(|a, b| a.path.cmp(&b.path).then(a.range.start().cmp(&b.range.start())));
        refs
    }

    pub fn rename(
        &self,
        path: &Path,
        offset: TextSize,
        new_name: &str,
    ) -> Result<BTreeMap<PathBuf, Vec<TextEditInfo>>, String> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let Some(sym) = self.symbol_at(&canonical, offset) else {
            return Err("No renamable symbol at cursor".to_string());
        };

        let mut edits: BTreeMap<PathBuf, Vec<TextEditInfo>> = BTreeMap::new();
        match sym {
            SymbolKind::Fn {
                target_path,
                fn_name,
            } => {
                if !is_valid_ident(new_name) {
                    return Err(format!("'{new_name}' is not a valid SQL identifier"));
                }
                if self.project.schema.tables.contains_key(new_name) {
                    return Err(format!(
                        "Cannot rename to '{new_name}': collides with schema table"
                    ));
                }

                for (mod_path, module) in &self.project.modules {
                    let parsed = parse_sqlm(&module.source);
                    let is_def_mod = mod_path == &target_path;

                    if is_def_mod {
                        for node in parsed.syntax.descendants() {
                            if node.kind() == SyntaxKind::DEF_ITEM {
                                if let Some(name_tok) = def_item_name_token(&node) {
                                    if ident_text(&name_tok) == fn_name {
                                        edits.entry(mod_path.clone()).or_default().push(
                                            TextEditInfo {
                                                range: name_tok.text_range(),
                                                new_text: new_name.to_string(),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }

                    // Track if this module imports `fn_name` under an alias (`import old as local_alias`)
                    let mut aliased_in_mod = false;
                    let parent_dir = mod_path.parent().unwrap_or_else(|| Path::new("."));
                    for imp_node in parsed
                        .syntax
                        .descendants()
                        .filter(|n| n.kind() == SyntaxKind::IMPORT_STMT)
                    {
                        let Some(src_tok) = non_trivia_tokens(&imp_node)
                            .into_iter()
                            .find(|t| t.kind() == SyntaxKind::STRING)
                        else {
                            continue;
                        };
                        let raw_src = crate::ast::unquote_string(src_tok.text());
                        let resolved_target = parent_dir
                            .join(&raw_src)
                            .canonicalize()
                            .unwrap_or_else(|_| parent_dir.join(&raw_src));
                        if resolved_target != target_path {
                            continue;
                        }
                        for item_node in imp_node
                            .children()
                            .filter(|c| c.kind() == SyntaxKind::IMPORT_ITEM)
                        {
                            let toks = non_trivia_tokens(&item_node);
                            if let Some(orig_tok) = toks.first() {
                                if ident_text(orig_tok) == fn_name {
                                    if toks.len() >= 3 && toks[1].kind() == SyntaxKind::AS_KW {
                                        aliased_in_mod = true;
                                    }
                                    edits.entry(mod_path.clone()).or_default().push(TextEditInfo {
                                        range: orig_tok.text_range(),
                                        new_text: new_name.to_string(),
                                    });
                                }
                            }
                        }
                    }

                    // Rename calls that use the unaliased name
                    if !aliased_in_mod {
                        for call_node in parsed
                            .syntax
                            .descendants()
                            .filter(|n| n.kind() == SyntaxKind::CALL_EXPR)
                        {
                            let Some(name_tok) = non_trivia_tokens(&call_node).into_iter().next()
                            else {
                                continue;
                            };
                            let call_name = ident_text(&name_tok);
                            if call_name == fn_name {
                                if let Some((tp, td)) = self.project.get_fn(mod_path, &call_name) {
                                    if tp == &target_path && td.name == fn_name {
                                        edits.entry(mod_path.clone()).or_default().push(
                                            TextEditInfo {
                                                range: name_tok.text_range(),
                                                new_text: new_name.to_string(),
                                            },
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                Ok(edits)
            }
            SymbolKind::Param {
                module_path,
                def_range,
                param_name,
            } => {
                let clean = new_name.strip_prefix('$').unwrap_or(new_name);
                if !is_valid_ident(clean) {
                    return Err(format!("'{new_name}' is not a valid parameter name"));
                }
                let replacement = format!("${clean}");
                let refs = self.find_references(&module_path, offset, true);
                for r in refs {
                    if r.path == module_path && def_range.contains_range(r.range) {
                        edits.entry(r.path).or_default().push(TextEditInfo {
                            range: r.range,
                            new_text: replacement.clone(),
                        });
                    }
                }
                let _ = param_name;
                Ok(edits)
            }
            SymbolKind::Table { table_name } => Err(format!(
                "Renaming schema table '{table_name}' is not supported; edit schema.sql directly"
            )),
        }
    }

    fn resolve_import_item_node(
        &self,
        canonical: &Path,
        item_node: &SyntaxNode,
        fallback_name: &str,
    ) -> Option<(&PathBuf, &Definition)> {
        let toks = non_trivia_tokens(item_node);
        let local_name = if toks.len() >= 3 && toks[1].kind() == SyntaxKind::AS_KW {
            ident_text(&toks[2])
        } else {
            fallback_name.to_string()
        };
        let is_reexport = item_node.parent().is_some_and(|stmt| {
            non_trivia_tokens(&stmt)
                .iter()
                .any(|t| t.kind() == SyntaxKind::EXPORT_KW)
        });
        if is_reexport {
            let resolved = self.project.exports_env.get(canonical)?.get(&local_name)?;
            let module = self.project.modules.get(&resolved.module_path)?;
            let def = module.get_def(&resolved.fn_name)?;
            Some((&resolved.module_path, def))
        } else {
            self.project.get_fn(canonical, &local_name)
        }
    }

    fn resolve_specifier_for_completion(
        &self,
        current_path: &Path,
        spec: &str,
    ) -> Option<(PathBuf, Option<PathBuf>)> {
        match parse_import_specifier(spec) {
            ImportSpecifier::Relative(rel) => {
                let parent_dir = current_path.parent().unwrap_or_else(|| Path::new("."));
                let target_path = parent_dir.join(rel);
                let canonical = target_path.canonicalize().unwrap_or(target_path);
                let pkg_root = self
                    .project
                    .package_for(current_path)
                    .and_then(|p| p.root.clone());
                Some((canonical, pkg_root))
            }
            ImportSpecifier::Package { package, subpath } => {
                let pkg = self.project.package_for(current_path)?;
                let DepTarget::Package(dep_id) = pkg.deps.get(package)? else {
                    return None;
                };
                let dep_pkg = self.project.packages.get(dep_id.0)?;
                let dep_root = dep_pkg.root.as_ref()?;
                let rel_export = dep_pkg.meta.as_ref()?.exports.get(subpath)?;
                let target_path = dep_root.join(rel_export);
                let canonical = target_path.canonicalize().unwrap_or(target_path);
                Some((canonical, Some(dep_root.clone())))
            }
            ImportSpecifier::Scoped { .. } => None,
        }
    }

    fn complete_import_path(&self, current_path: &Path, partial: &str) -> Vec<CompletionEntry> {
        let base_dir = current_path.parent().unwrap_or_else(|| Path::new("."));
        let mut items = Vec::new();
        let pkg = self.project.package_for(current_path);

        if let Some(slash_idx) = partial.rfind('/') {
            // If `partial` does not start with `.` or `/`, check declared package subpaths (e.g. `sqlm-utils/`)
            if !partial.starts_with('.') && !partial.starts_with('/') {
                if let Some((pkg_key, _)) = partial.split_once('/') {
                    let sub_prefix = &partial[pkg_key.len() + 1..];
                    if !sub_prefix.contains('/') {
                        if let Some(DepTarget::Package(dep_id)) =
                            pkg.and_then(|p| p.deps.get(pkg_key))
                        {
                            if let Some(meta) = self
                                .project
                                .packages
                                .get(dep_id.0)
                                .and_then(|p| p.meta.as_ref())
                            {
                                for subpath in meta.exports.keys() {
                                    if subpath != "." {
                                        items.push(CompletionEntry::new(
                                            subpath.clone(),
                                            format!("package export ({pkg_key})"),
                                            CompletionKind::Module,
                                        ));
                                    }
                                }
                            }
                        } else if pkg_key == "pg" && self.project.bundled_pg.is_some() {
                            items.push(CompletionEntry::new(
                                "unsafe",
                                "bundled pg unsafe built-ins",
                                CompletionKind::Module,
                            ));
                        }
                    }
                    items.sort_by(|a, b| a.label.cmp(&b.label));
                    return items;
                }
            }

            let dir_part = &partial[..=slash_idx];
            let search_dir = base_dir.join(dir_part);
            let Ok(entries) = std::fs::read_dir(&search_dir) else {
                return items;
            };
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            paths.sort();

            for p in paths {
                let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if p.is_dir() {
                    if matches!(
                        name,
                        ".git" | "target" | "node_modules" | ".venv" | ".uv-cache" | "__pycache__"
                    ) {
                        continue;
                    }
                    items.push(CompletionEntry::new(
                        format!("{name}/"),
                        "directory",
                        CompletionKind::Folder,
                    ));
                } else if p.extension().is_some_and(|e| e == "sqlm") {
                    let canon = p.canonicalize().unwrap_or_else(|_| p.clone());
                    if canon == current_path {
                        continue;
                    }
                    items.push(CompletionEntry::new(
                        name.to_string(),
                        "sqlm module",
                        CompletionKind::File,
                    ));
                }
            }
            return items;
        }

        // No `/` typed yet: suggest declared dependencies (root and subpaths) plus local .sqlm modules
        if let Some(pkg) = pkg {
            for (dep_key, target) in &pkg.deps {
                let DepTarget::Package(dep_id) = target else {
                    continue;
                };
                let Some(meta) = self
                    .project
                    .packages
                    .get(dep_id.0)
                    .and_then(|p| p.meta.as_ref())
                else {
                    continue;
                };
                for subpath in meta.exports.keys() {
                    if subpath == "." {
                        items.push(CompletionEntry::new(
                            dep_key.clone(),
                            format!("package {} {}", meta.name, meta.version),
                            CompletionKind::Module,
                        ));
                    } else {
                        items.push(CompletionEntry::new(
                            format!("{dep_key}/{subpath}"),
                            format!("package {} {}", meta.name, meta.version),
                            CompletionKind::Module,
                        ));
                    }
                }
            }
        }

        if let Some(snap) = self.project.bundled_pg {
            if !pkg.is_some_and(|p| p.deps.contains_key("pg")) {
                items.push(CompletionEntry::new(
                    "pg",
                    format!("bundled pg {}", snap.version),
                    CompletionKind::Module,
                ));
                items.push(CompletionEntry::new(
                    "pg/unsafe",
                    format!("bundled pg {} unsafe built-ins", snap.version),
                    CompletionKind::Module,
                ));
            }
        }

        let project_root = pkg
            .and_then(|p| p.root.as_deref())
            .or_else(|| self.project.schema.path.as_deref().and_then(Path::parent))
            .unwrap_or(base_dir);
        let all_files = collect_workspace_sqlm_files(project_root);
        for file in all_files {
            if file == current_path {
                continue;
            }
            if let Some(rel) = relative_path(base_dir, &file) {
                items.push(CompletionEntry::new(
                    rel,
                    "sqlm module",
                    CompletionKind::File,
                ));
            }
        }
        items.sort_by(|a, b| a.label.cmp(&b.label));
        items
    }

    fn complete_import_items(&self, current_path: &Path, target_spec: &str) -> Vec<CompletionEntry> {
        let Some((canonical, owner_root)) =
            self.resolve_specifier_for_completion(current_path, target_spec)
        else {
            return Vec::new();
        };

        let collect_from_project = |proj: &ResolvedProject| -> Option<Vec<CompletionEntry>> {
            let exports = proj.exports_env.get(&canonical)?;
            let mut checker = TypeChecker::new(proj);
            let mut names: Vec<&String> = exports.keys().collect();
            names.sort();
            let mut items: Vec<CompletionEntry> = names
                .into_iter()
                .filter_map(|export_name| {
                    let resolved = &exports[export_name];
                    let def = proj
                        .modules
                        .get(&resolved.module_path)?
                        .get_def(&resolved.fn_name)?;
                    let mut detail = checker
                        .infer_definition(&resolved.module_path, &resolved.fn_name)
                        .map(|s| s.format())
                        .unwrap_or_else(|_| format!("export {}", def.kind.as_str()));
                    if resolved.module_path != canonical || resolved.fn_name != *export_name {
                        detail.push_str(" (re-export)");
                    }
                    Some(CompletionEntry::new(
                        export_name.clone(),
                        detail,
                        CompletionKind::Function,
                    ))
                })
                .collect();

            if let Some(ext_exports) = proj.extern_exports_env.get(&canonical) {
                let mut ext_names: Vec<&String> = ext_exports.keys().collect();
                ext_names.sort();
                for export_name in ext_names {
                    let resolved = &ext_exports[export_name];
                    let Some(ext_mod) = proj.modules.get(&resolved.module_path) else {
                        continue;
                    };
                    let overloads: Vec<_> = ext_mod
                        .externs
                        .iter()
                        .filter(|e| e.name == resolved.extern_name)
                        .collect();
                    let detail = match overloads.as_slice() {
                        [] => "extern".to_string(),
                        [one] => one.format_signature(),
                        many => format!(
                            "{} (+{} overloads)",
                            many[0].format_signature(),
                            many.len() - 1
                        ),
                    };
                    items.push(CompletionEntry::new(
                        export_name.clone(),
                        detail,
                        CompletionKind::Function,
                    ));
                }
            }

            if let Some(type_exports) = proj.extern_type_exports.get(&canonical) {
                let mut tnames: Vec<&String> = type_exports.iter().collect();
                tnames.sort();
                for tname in tnames {
                    items.push(CompletionEntry::new(
                        tname.clone(),
                        "extern type",
                        CompletionKind::Table,
                    ));
                }
            }

            Some(items)
        };

        if let Some(items) = collect_from_project(&self.project) {
            return items;
        }

        if !canonical.is_file() {
            return Vec::new();
        }
        let owner_cfg = owner_root
            .map(|r| r.join("sqlm.toml"))
            .filter(|p| p.is_file())
            .and_then(|p| crate::config::load_config(&p).ok());
        let (tmp_proj, _) = resolve_project_with_config(
            &[canonical.clone()],
            self.project.schema.clone(),
            owner_cfg.as_ref(),
            &HashMap::new(),
        );
        collect_from_project(&tmp_proj).unwrap_or_default()
    }

    /// Collect auto-importable `fn` or `expr` exports from declared dependencies of `current_path`'s
    /// package, preferring the `"."` root export over subpaths when a symbol is exported by both.
    fn auto_import_dep_candidates(
        &self,
        current_path: &Path,
        typed_prefix: &str,
        want_kind: DefKind,
        already_in_scope: &HashSet<String>,
    ) -> Vec<(String, String, String)> {
        let Some(pkg) = self.project.package_for(current_path) else {
            return Vec::new();
        };
        let lower_prefix = typed_prefix.to_ascii_lowercase();
        let mut results: Vec<(String, String, String)> = Vec::new();
        let mut seen_names: HashSet<String> = already_in_scope.clone();

        for (dep_key, target) in &pkg.deps {
            let DepTarget::Package(dep_id) = target else {
                continue;
            };
            let Some(dep_pkg) = self.project.packages.get(dep_id.0) else {
                continue;
            };
            if dep_pkg.name == "pg" {
                continue;
            }
            let (Some(dep_root), Some(meta)) = (&dep_pkg.root, &dep_pkg.meta) else {
                continue;
            };

            // Visit `.` root export FIRST so root specifier always wins over subpaths.
            let mut ordered_subpaths: Vec<(&String, &PathBuf)> = Vec::new();
            if let Some(root_rel) = meta.exports.get(".") {
                if let Some((k, _)) = meta.exports.get_key_value(".") {
                    ordered_subpaths.push((k, root_rel));
                }
            }
            for (sub, rel) in &meta.exports {
                if sub != "." {
                    ordered_subpaths.push((sub, rel));
                }
            }

            let dep_cfg = load_optional_dep_config(dep_root);
            for (subpath, rel_file) in ordered_subpaths {
                let target_file = dep_root.join(rel_file);
                let canon = target_file
                    .canonicalize()
                    .unwrap_or_else(|_| target_file.clone());
                if !canon.is_file() {
                    continue;
                }
                let spec = if subpath == "." {
                    dep_key.clone()
                } else {
                    format!("{dep_key}/{subpath}")
                };

                // Reuse already-loaded exports if available, else resolve that export module.
                let exports_list: Vec<(String, DefKind)> =
                    if let Some(exports) = self.project.exports_env.get(&canon) {
                        exports
                            .iter()
                            .filter_map(|(name, res)| {
                                let k = self
                                    .project
                                    .modules
                                    .get(&res.module_path)?
                                    .get_def(&res.fn_name)?
                                    .kind;
                                Some((name.clone(), k))
                            })
                            .collect()
                    } else {
                        let (tmp, _) = resolve_project_with_config(
                            &[canon.clone()],
                            self.project.schema.clone(),
                            dep_cfg.as_ref(),
                            &HashMap::new(),
                        );
                        tmp.exports_env
                            .get(&canon)
                            .map(|exports| {
                                exports
                                    .iter()
                                    .filter_map(|(name, res)| {
                                        let k = tmp
                                            .modules
                                            .get(&res.module_path)?
                                            .get_def(&res.fn_name)?
                                            .kind;
                                        Some((name.clone(), k))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default()
                    };

                for (export_name, kind) in exports_list {
                    if kind != want_kind {
                        continue;
                    }
                    if !lower_prefix.is_empty()
                        && !export_name.to_ascii_lowercase().starts_with(&lower_prefix)
                    {
                        continue;
                    }
                    if seen_names.insert(export_name.clone()) {
                        results.push((
                            export_name,
                            spec.clone(),
                            format!("export {}", kind.as_str()),
                        ));
                    }
                }
            }
        }
        results.sort_by(|a, b| a.0.cmp(&b.0));
        results
    }

    fn symbol_at(&self, canonical: &Path, offset: TextSize) -> Option<SymbolKind> {
        let module = self.project.modules.get(canonical)?;
        let parsed = parse_sqlm(&module.source);
        let token = token_at(&parsed.syntax, offset)?;
        let parent = token.parent()?;

        if token.kind() == SyntaxKind::PARAM
            && matches!(parent.kind(), SyntaxKind::PARAM_DEF | SyntaxKind::PARAM_EXPR)
        {
            let def_node = parent
                .ancestors()
                .find(|a| a.kind() == SyntaxKind::DEF_ITEM)?;
            return Some(SymbolKind::Param {
                module_path: canonical.to_path_buf(),
                def_range: def_node.text_range(),
                param_name: token.text().trim_start_matches('$').to_string(),
            });
        }

        if !token.kind().is_soft_ident() {
            return None;
        }
        let name = ident_text(&token);
        let name = name.as_str();

        if parent.kind() == SyntaxKind::DEF_ITEM {
            if let Some(def) = module.get_def(name) {
                if matches!(def.kind, DefKind::Fn | DefKind::Expr) {
                    return Some(SymbolKind::Fn {
                        target_path: canonical.to_path_buf(),
                        fn_name: def.name.clone(),
                    });
                }
            }
        }

        if matches!(parent.kind(), SyntaxKind::CALL_EXPR | SyntaxKind::IMPORT_ITEM) {
            if let Some((target_path, target_def)) = self.project.get_fn(canonical, name) {
                return Some(SymbolKind::Fn {
                    target_path: target_path.clone(),
                    fn_name: target_def.name.clone(),
                });
            }
        }

        if parent.kind() == SyntaxKind::TABLE_REF {
            let tbl_name = table_ref_name_and_range(&parent)
                .map(|(n, _)| n)
                .unwrap_or_else(|| name.to_string());
            if let Some(tbl) = self.project.schema.get_table(&tbl_name) {
                return Some(SymbolKind::Table {
                    table_name: tbl.name.clone(),
                });
            }
        }

        None
    }

    fn relations_in_scope(
        &self,
        module_path: &Path,
        root: &SyntaxNode,
        offset: TextSize,
    ) -> Vec<(String, RowType)> {
        let Some(tok) = token_at(root, offset) else {
            return Vec::new();
        };
        let Some(stmt_node) = tok.parent().and_then(|p| {
            p.ancestors().find(|a| {
                matches!(
                    a.kind(),
                    SyntaxKind::SELECT_STMT
                        | SyntaxKind::UPDATE_STMT
                        | SyntaxKind::DELETE_STMT
                        | SyntaxKind::INSERT_STMT
                )
            })
        }) else {
            return Vec::new();
        };

        let Some(stmt) = lower_stmt(&stmt_node) else {
            return Vec::new();
        };

        let mut checker = TypeChecker::new(&self.project);
        let mut ctes: HashMap<String, RowType> = HashMap::new();
        let mut relations: Vec<(String, RowType)> = Vec::new();

        // Collect WITH CTEs from enclosing statement(s)
        let with_opt = match &stmt {
            Stmt::Select(s) => s.with.as_ref(),
            Stmt::SetOp(_) => None,
            Stmt::Update(u) => u.with.as_ref(),
            Stmt::Delete(d) => d.with.as_ref(),
            Stmt::Insert(i) => i.with.as_ref(),
        };
        if let Some(w) = with_opt {
            for cte in &w.ctes {
                if let CteBody::Call(call) = &cte.body {
                    if let Some((tp, td)) = self.project.get_fn(module_path, &call.name) {
                        if let Ok(sig) = checker.infer_definition(tp, &td.name) {
                            if let Some(row) = sig.returns {
                                ctes.insert(cte.name.clone(), row);
                            }
                        }
                    }
                }
            }
        }

        let enc_def = self
            .project
            .modules
            .get(module_path)
            .and_then(|m| enclosing_def(m, offset));

        let mut push_tf = |tf: &TableFactor, nullable_wrap: bool| {
            match tf {
                TableFactor::Table { name, alias, .. } => {
                    let rel_alias = alias
                        .as_ref()
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| table_default_alias(name).to_string());
                    let row = ctes.get(name).cloned().or_else(|| {
                        self.project.lookup_table(module_path, name).ok().map(|lookup| {
                            let (tbl, resolve_domains) = match lookup {
                                TableLookup::Physical(t) => (t, true),
                                TableLookup::Required { decl, .. } => (decl, false),
                            };
                            RowType::new(
                                tbl.columns
                                    .iter()
                                    .map(|c| {
                                        let ty = if resolve_domains {
                                            self.project.schema.resolve_domain(&c.type_sql)
                                        } else {
                                            c.type_sql.clone()
                                        };
                                        ColumnType {
                                            name: c.name.clone(),
                                            pg_type: normalize_pg_type(&ty),
                                            nullable: c.nullable,
                                        }
                                    })
                                    .collect(),
                            )
                        })
                    });
                    if let Some(mut r) = row {
                        if nullable_wrap {
                            r = r.as_nullable();
                        }
                        relations.push((rel_alias, r));
                    }
                }
                TableFactor::FnCall { call, alias, .. } => {
                    if let Some((tp, td)) = self.project.get_fn(module_path, &call.name) {
                        let inferred_row = enc_def
                            .and_then(|d| checker.infer_call_in_def(call, module_path, d, &ctes))
                            .or_else(|| {
                                checker
                                    .infer_definition(tp, &td.name)
                                    .ok()
                                    .and_then(|s| s.returns)
                            });
                        if let Some(mut r) = inferred_row {
                            if nullable_wrap {
                                r = r.as_nullable();
                            }
                            let rel_alias = alias
                                .as_ref()
                                .map(|a| a.name.clone())
                                .unwrap_or_else(|| td.name.clone());
                            relations.push((rel_alias, r));
                        }
                    }
                }
                TableFactor::Param { name, alias, .. } => {
                    if let Some(spec) = enc_def
                        .and_then(|d| d.params.iter().find(|p| p.name == *name))
                        .and_then(|p| p.table_spec.as_ref())
                    {
                        let mut r = RowType::new(
                            spec.required_columns
                                .iter()
                                .map(|c| ColumnType {
                                    name: c.name.clone(),
                                    pg_type: normalize_pg_type(&c.type_sql),
                                    nullable: c.nullable,
                                })
                                .collect(),
                        );
                        if nullable_wrap {
                            r = r.as_nullable();
                        }
                        let rel_alias = alias
                            .as_ref()
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| name.clone());
                        relations.push((rel_alias, r));
                    }
                }
                TableFactor::Subquery { alias, .. } => {
                    let _ = alias;
                }
            }
        };

        match &stmt {
            Stmt::Select(s) => {
                for tf in &s.from {
                    push_tf(tf, false);
                }
                for j in &s.joins {
                    let is_left = matches!(j.kind, crate::ast::JoinKind::Left | crate::ast::JoinKind::Full);
                    push_tf(&j.table, is_left);
                }
            }
            Stmt::Update(u) => {
                push_tf(&u.target, false);
                for tf in &u.from {
                    push_tf(tf, false);
                }
                for j in &u.joins {
                    push_tf(&j.table, false);
                }
            }
            Stmt::Delete(d) => {
                push_tf(&d.target, false);
                for tf in &d.using {
                    push_tf(tf, false);
                }
            }
            Stmt::Insert(i) => {
                push_tf(&i.target, false);
            }
            Stmt::SetOp(_) => {}
        }

        relations
    }
}

enum SymbolKind {
    Fn {
        target_path: PathBuf,
        fn_name: String,
    },
    Param {
        module_path: PathBuf,
        def_range: TextRange,
        param_name: String,
    },
    Table {
        table_name: String,
    },
}

/// Compute a relative POSIX-style path from `from_dir` to `to_file` (e.g. `./orders.sqlm` or `../lib/orders.sqlm`).
fn relative_path(from_dir: &Path, to_file: &Path) -> Option<String> {
    let from_comps: Vec<_> = from_dir.components().collect();
    let to_comps: Vec<_> = to_file.components().collect();
    let mut common = 0;
    while common < from_comps.len()
        && common < to_comps.len()
        && from_comps[common] == to_comps[common]
    {
        common += 1;
    }
    let up_count = from_comps.len() - common;
    let mut parts: Vec<String> = Vec::new();
    if up_count == 0 {
        parts.push(".".to_string());
    } else {
        for _ in 0..up_count {
            parts.push("..".to_string());
        }
    }
    for comp in &to_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }
    Some(parts.join("/"))
}

/// If the cursor is inside the path string of `from '<partial>`, return `<partial>`.
fn import_path_prefix(prefix: &str) -> Option<String> {
    let stmt_start = prefix.rfind(';').map(|i| i + 1).unwrap_or(0);
    let stmt = prefix[stmt_start..].trim_start();
    let rest = stmt
        .strip_prefix("from")
        .or_else(|| stmt.strip_prefix("FROM"))?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let after_open = &rest[quote.len_utf8()..];
    if after_open.contains(quote) {
        // Closing quote already passed
        return None;
    }
    Some(after_open.to_string())
}

fn non_trivia_tokens(node: &SyntaxNode) -> Vec<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| match el {
            NodeOrToken::Token(t) if !t.kind().is_trivia() => Some(t),
            _ => None,
        })
        .collect()
}

fn def_item_name_token(node: &SyntaxNode) -> Option<SyntaxToken> {
    let toks = non_trivia_tokens(node);
    let mut idx = 0;
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::EXPORT_KW) {
        idx += 1;
    }
    if toks.get(idx).is_some_and(|t| {
        matches!(
            t.kind(),
            SyntaxKind::FN_KW | SyntaxKind::EXPR_KW | SyntaxKind::QUERY_KW | SyntaxKind::MUT_KW
        )
    }) {
        toks.get(idx + 1).cloned()
    } else {
        None
    }
}

fn enclosing_def(module: &crate::ast::Module, offset: TextSize) -> Option<&Definition> {
    module
        .definitions
        .iter()
        .find(|d| d.range.contains_inclusive(offset))
}

fn is_valid_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_param_completion(prefix: &str) -> bool {
    let trimmed = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    trimmed.ends_with('$')
}

fn dot_qualifier_before(prefix: &str) -> Option<String> {
    let before_partial = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let before_dot = before_partial.strip_suffix('.')?;
    let qual_start = before_dot
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let qual = &before_dot[qual_start..];
    if is_valid_ident(qual) {
        Some(qual.to_ascii_lowercase())
    } else {
        None
    }
}

fn is_table_position(prefix: &str) -> bool {
    let trimmed = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let trimmed = trimmed.trim_end();
    let word_start = trimmed
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let prev_word = trimmed[word_start..].to_ascii_lowercase();
    matches!(prev_word.as_str(), "from" | "join" | "using" | "update" | "into")
}

/// If the cursor is in the `import ...` list of `from '<path>' import ...`, return `<path>`.
fn import_items_target_path(prefix: &str) -> Option<String> {
    let stmt_start = prefix.rfind(';').map(|i| i + 1).unwrap_or(0);
    let stmt = prefix[stmt_start..].trim_start();
    let rest = stmt
        .strip_prefix("from")
        .or_else(|| stmt.strip_prefix("FROM"))?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let quote = rest.chars().next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let after_open = &rest[quote.len_utf8()..];
    let close_idx = after_open.find(quote)?;
    let path = &after_open[..close_idx];
    let after_path = after_open[close_idx + quote.len_utf8()..].trim_start();
    let after_kw = after_path
        .strip_prefix("import")
        .or_else(|| after_path.strip_prefix("IMPORT"))
        .or_else(|| after_path.strip_prefix("export"))
        .or_else(|| after_path.strip_prefix("EXPORT"))?;
    if after_kw.is_empty() || after_kw.starts_with(char::is_whitespace) {
        Some(path.to_string())
    } else {
        None
    }
}

fn top_level_keyword_completions(prefix: &str) -> Vec<CompletionEntry> {
    let stmt_start = prefix.rfind(';').map(|i| i + 1).unwrap_or(0);
    let stmt = prefix[stmt_start..].trim_start();

    // After `from '<path>' ` -> suggest `import` (and `export` for relative paths)
    if let Some(rest) = stmt.strip_prefix("from").or_else(|| stmt.strip_prefix("FROM")) {
        let rest = rest.trim_start();
        if let Some(quote @ ('\'' | '"')) = rest.chars().next() {
            if let Some(close_idx) = rest[1..].find(quote) {
                let spec = &rest[1..1 + close_idx];
                let after = rest[1 + close_idx + 1..].trim_start();
                if !after.contains(char::is_whitespace) {
                    let mut out = vec![CompletionEntry::new(
                        "import",
                        "import exported functions from module",
                        CompletionKind::Keyword,
                    )];
                    if matches!(parse_import_specifier(spec), ImportSpecifier::Relative(_)) {
                        out.push(CompletionEntry::new(
                            "export",
                            "re-export functions from relative module",
                            CompletionKind::Keyword,
                        ));
                    }
                    return out;
                }
            }
        }
    }

    let trimmed = prefix.trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let trimmed = trimmed.trim_end();
    let word_start = trimmed
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|i| i + 1)
        .unwrap_or(0);
    let prev_word = trimmed[word_start..].to_ascii_lowercase();

    if prev_word == "export" {
        return vec![
            CompletionEntry::new("fn", "exported reusable SQL table function", CompletionKind::Keyword)
                .with_snippet("fn $1($2) as (\n\t$0\n);"),
            CompletionEntry::new("expr", "exported reusable SQL scalar/window expression", CompletionKind::Keyword)
                .with_snippet("expr $1($2) as (\n\t$0\n);"),
        ];
    }

    vec![
        CompletionEntry::new(
            "from",
            "from '<path>' import ... — import functions/expressions from another .sqlm module",
            CompletionKind::Keyword,
        ),
        CompletionEntry::new("export", "export a reusable SQL fn or expr", CompletionKind::Keyword),
        CompletionEntry::new("export fn", "exported reusable SQL table function", CompletionKind::Keyword)
            .with_snippet("export fn $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("export expr", "exported reusable SQL scalar/window expression", CompletionKind::Keyword)
            .with_snippet("export expr $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("fn", "private reusable SQL table function", CompletionKind::Keyword)
            .with_snippet("fn $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("expr", "private reusable SQL scalar/window expression", CompletionKind::Keyword)
            .with_snippet("expr $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("query", "read-only entry point for build and codegen", CompletionKind::Keyword)
            .with_snippet("query $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("query one", "single-row read-only entry point (compiler-verified ≤ 1 row)", CompletionKind::Keyword)
            .with_snippet("query one $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("mut", "data-modifying entry point for build and codegen", CompletionKind::Keyword)
            .with_snippet("mut $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("mut one", "single-row data-modifying entry point (compiler-verified ≤ 1 row)", CompletionKind::Keyword)
            .with_snippet("mut one $1($2) as (\n\t$0\n);"),
        CompletionEntry::new("requires table", "declare a required table contract", CompletionKind::Keyword)
            .with_snippet("requires table $1 {\n\t$0\n};"),
    ]
}

fn sql_body_keyword_completions() -> Vec<CompletionEntry> {
    let keywords = [
        "select",
        "from",
        "where",
        "join",
        "left join",
        "right join",
        "full join",
        "cross join",
        "group by",
        "having",
        "order by",
        "limit",
        "offset",
        "with",
        "as materialized",
        "as not materialized",
        "distinct",
        "and",
        "or",
        "not",
        "is null",
        "is not null",
        "in",
        "case",
        "coalesce",
        "update",
        "set",
        "delete from",
        "insert into",
        "returning",
    ];
    keywords
        .into_iter()
        .map(|kw| CompletionEntry::new(kw, "keyword", CompletionKind::Keyword))
        .collect()
}

fn ident_prefix_before(prefix: &str) -> &str {
    let start = prefix
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .map(|i| i + 1)
        .unwrap_or(0);
    &prefix[start..]
}

fn format_extern_completion_detail(decls: &[&crate::dialect::ExternDecl]) -> String {
    match decls {
        [] => "extern".to_string(),
        [one] => one.format_signature(),
        many => format!(
            "{} (+{} overloads)",
            many[0].format_signature(),
            many.len() - 1
        ),
    }
}

fn import_insert_edit(source: &str, spec: &str, item: &str) -> TextEditInfo {
    // Insert right after the last top-level `from ... import/export ...;` statement,
    // or at offset 0 if there are no imports yet.
    let parsed = parse_sqlm(source);
    let insert_offset = parsed
        .syntax
        .children()
        .filter(|n| n.kind() == SyntaxKind::IMPORT_STMT)
        .last()
        .map(|n| {
            let end = usize::from(n.text_range().end());
            if source.as_bytes().get(end) == Some(&b'\n') {
                end + 1
            } else {
                end
            }
        })
        .unwrap_or(0);
    let needs_leading_nl = insert_offset > 0
        && source.as_bytes().get(insert_offset - 1) != Some(&b'\n');
    let prefix_nl = if needs_leading_nl { "\n" } else { "" };
    let new_text = format!("{prefix_nl}from '{spec}' import {item};\n");
    let pos = TextSize::from(insert_offset as u32);
    TextEditInfo {
        range: TextRange::new(pos, pos),
        new_text,
    }
}

fn load_optional_dep_config(dep_root: &Path) -> Option<crate::config::ProjectConfig> {
    let manifest = dep_root.join("sqlm.toml");
    if manifest.is_file() {
        crate::config::load_config(&manifest).ok()
    } else {
        None
    }
}

/// Scan forward to `prefix` to find the innermost unclosed `fn_name(` call and
/// count top-level commas to determine the active parameter index (even if the
/// cursor is currently inside a string literal argument).
fn find_enclosing_call(prefix: &str) -> Option<(String, u32)> {
    let bytes = prefix.as_bytes();
    let mut stack: Vec<(Option<String>, u32)> = Vec::new();
    let mut in_single_quote = false;
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        if in_single_quote {
            if b == b'\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    i += 2;
                    continue;
                }
                in_single_quote = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' => {
                in_single_quote = true;
                i += 1;
            }
            b'(' => {
                let before = prefix[..i].trim_end();
                let name_start = before
                    .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .map(|p| p + 1)
                    .unwrap_or(0);
                let cand = &before[name_start..];
                let fn_name = if is_valid_ident(cand) {
                    Some(cand.to_string())
                } else {
                    None
                };
                stack.push((fn_name, 0));
                i += 1;
            }
            b')' => {
                stack.pop();
                i += 1;
            }
            b',' => {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    for (fn_name, commas) in stack.into_iter().rev() {
        if let Some(name) = fn_name {
            return Some((name, commas));
        }
    }
    None
}

fn token_at(root: &SyntaxNode, offset: TextSize) -> Option<SyntaxToken> {
    match root.token_at_offset(offset) {
        TokenAtOffset::None => None,
        TokenAtOffset::Single(t) => Some(t),
        TokenAtOffset::Between(left, right) => {
            if right.kind().is_soft_ident() || right.kind() == SyntaxKind::PARAM {
                Some(right)
            } else {
                Some(left)
            }
        }
    }
}

fn format_def_hover(signature: &str, def: &Definition) -> String {
    let mat_names = materialized_cte_names(def);
    if mat_names.is_empty() {
        signature.to_string()
    } else {
        format!("{signature}\n\nmaterializes: {}", mat_names.join(", "))
    }
}

fn materialized_cte_names(def: &Definition) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(stmt) = &def.body {
        collect_materialized_names(stmt, &mut out);
    }
    out
}

fn collect_materialized_names(stmt: &Stmt, out: &mut Vec<String>) {
    if let Stmt::SetOp(so) = stmt {
        collect_materialized_names(&so.left, out);
        collect_materialized_names(&so.right, out);
        return;
    }
    let with_opt = match stmt {
        Stmt::Select(s) => &s.with,
        Stmt::Update(u) => &u.with,
        Stmt::Delete(d) => &d.with,
        Stmt::Insert(i) => &i.with,
        Stmt::SetOp(_) => unreachable!(),
    };
    if let Some(w) = with_opt {
        for cte in &w.ctes {
            if cte.materialized == Some(true) {
                out.push(cte.name.clone());
            }
            if let CteBody::Stmt(inner) = &cte.body {
                collect_materialized_names(inner, out);
            }
        }
    }
}
