use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rowan::TextRange;

use crate::ast::{
    CallExpr, ConflictAction, ConflictTarget, CteBody, DefKind, Definition, DeleteStmt, Expr,
    InsertStmt, JoinKind, Literal, Param, SelectItem, SelectStmt, SetOpStmt, Stmt, TableFactor,
    UpdateStmt, WithClause, table_default_alias,
};
use crate::diagnostic::Diagnostic;
use crate::dialect::{
    CallArgInfo, CallPosition, Dialect, ExternKind, RecordedExternCall, suggest_similar_name,
};
use crate::resolver::{ResolvedProject, TableLookup};

pub fn normalize_pg_type(raw: &str) -> String {
    Dialect::builtin_pg().normalize_type(raw)
}

fn types_compatible(actual: &str, expected: &str, is_string_literal: bool) -> bool {
    Dialect::builtin_pg().types_compatible(actual, expected, is_string_literal)
}

fn promote_numeric(a: &str, b: &str) -> String {
    Dialect::builtin_pg().promote_numeric(a, b)
}

fn common_type(types: &[String]) -> String {
    Dialect::builtin_pg().common_type(types)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueType {
    pub pg_type: String,
    pub nullable: bool,
}

impl ValueType {
    pub fn format(&self) -> String {
        let suffix = if self.nullable { "?" } else { "!" };
        format!("{}{}", self.pg_type, suffix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnType {
    pub name: String,
    pub pg_type: String,
    pub nullable: bool,
}

impl ColumnType {
    pub fn value_type(&self) -> ValueType {
        ValueType {
            pg_type: self.pg_type.clone(),
            nullable: self.nullable,
        }
    }

    pub fn format(&self) -> String {
        let suffix = if self.nullable { "?" } else { "!" };
        format!("{} {}{}", self.name, self.pg_type, suffix)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowType {
    pub columns: Vec<ColumnType>,
    pub rest_from: Vec<String>,
}

impl RowType {
    pub fn new(columns: Vec<ColumnType>) -> Self {
        Self {
            columns,
            rest_from: Vec::new(),
        }
    }

    pub fn get(&self, name: &str) -> Option<&ColumnType> {
        self.columns.iter().find(|c| c.name == name)
    }

    pub fn as_nullable(&self) -> Self {
        Self {
            columns: self
                .columns
                .iter()
                .map(|c| ColumnType {
                    name: c.name.clone(),
                    pg_type: c.pg_type.clone(),
                    nullable: true,
                })
                .collect(),
            rest_from: self.rest_from.clone(),
        }
    }

    pub fn format(&self) -> String {
        let mut parts: Vec<String> = self.columns.iter().map(ColumnType::format).collect();
        for param in &self.rest_from {
            parts.push(format!("..${param}"));
        }
        format!("{{{}}}", parts.join(", "))
    }

    pub fn format_multiline(&self) -> String {
        let mut parts: Vec<String> = self.columns.iter().map(ColumnType::format).collect();
        for param in &self.rest_from {
            parts.push(format!("..${param}"));
        }
        if parts.is_empty() {
            return "{}".to_string();
        }
        let body = parts
            .iter()
            .map(|p| format!("  {p}"))
            .collect::<Vec<_>>()
            .join(",\n");
        format!("{{\n{body}\n}}")
    }
}

pub fn format_param_type(p: &Param) -> String {
    if let Some(spec) = &p.table_spec {
        let mut parts: Vec<String> = spec
            .required_columns
            .iter()
            .map(|c| {
                let suffix = if c.nullable { "?" } else { "!" };
                format!("{} {}{}", c.name, normalize_pg_type(&c.type_sql), suffix)
            })
            .collect();
        if spec.open {
            parts.push("..".to_string());
        }
        format!("table {{{}}}", parts.join(", "))
    } else {
        let q = if p.nullable { "?" } else { "" };
        format!("{}{}", normalize_pg_type(&p.type_sql), q)
    }
}

pub fn format_param(p: &Param) -> String {
    format!("${} {}", p.name, format_param_type(p))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowCardinality {
    /// Zero or more rows (`query` / `mut` returning rows without `one`).
    Many,
    /// Provably exactly one row (`query one` / `mut one`).
    One,
    /// Provably zero or one row (`query one` / `mut one`).
    Optional,
    /// No rows returned (`mut` without `RETURNING` or `expr`).
    Void,
}

#[derive(Debug, Clone)]
pub struct Signature {
    pub kind: DefKind,
    pub name: String,
    pub params: Vec<Param>,
    pub returns: Option<RowType>,
    pub returns_value: Option<ValueType>,
    pub cardinality: RowCardinality,
}

impl Signature {
    pub fn format(&self) -> String {
        let params = self
            .params
            .iter()
            .map(format_param)
            .collect::<Vec<_>>()
            .join(", ");
        let ret = match (&self.returns, &self.returns_value) {
            (Some(row), _) => match self.cardinality {
                RowCardinality::One => format!("{}!", row.format()),
                RowCardinality::Optional => format!("{}?", row.format()),
                RowCardinality::Many | RowCardinality::Void => row.format(),
            },
            (None, Some(vt)) => vt.format(),
            (None, None) => "void".to_string(),
        };
        format!("{}({}) → {}", self.name, params, ret)
    }

    pub fn format_multiline(&self) -> String {
        let param_items: Vec<String> = self.params.iter().map(format_param).collect();
        let inline_params = param_items.join(", ");
        let params_block = if param_items.len() > 3 || inline_params.len() > 60 {
            let body = param_items
                .iter()
                .map(|p| format!("  {p}"))
                .collect::<Vec<_>>()
                .join(",\n");
            format!("(\n{body}\n)")
        } else {
            format!("({inline_params})")
        };
        let ret = match (&self.returns, &self.returns_value) {
            (Some(row), _) => match self.cardinality {
                RowCardinality::One => format!("{}!", row.format_multiline()),
                RowCardinality::Optional => format!("{}?", row.format_multiline()),
                RowCardinality::Many | RowCardinality::Void => row.format_multiline(),
            },
            (None, Some(vt)) => vt.format(),
            (None, None) => "void".to_string(),
        };
        format!("{}{} → {}", self.name, params_block, ret)
    }
}

#[derive(Clone)]
struct Scope<'a> {
    params: HashMap<String, ValueType>,
    table_params: HashMap<String, RowType>,
    ctes: HashMap<String, RowType>,
    relations: Vec<(String, RowType)>,
    /// Maps unaliased schema-qualified table names (`stripe.charges`) to their
    /// default unqualified relation alias (`charges`).
    qualified_relations: HashMap<String, String>,
    aliased_sources: HashMap<String, String>,
    parent: Option<&'a Scope<'a>>,
}

impl<'a> Scope<'a> {
    fn new(params: HashMap<String, ValueType>, table_params: HashMap<String, RowType>) -> Self {
        Self {
            params,
            table_params,
            ctes: HashMap::new(),
            relations: Vec::new(),
            qualified_relations: HashMap::new(),
            aliased_sources: HashMap::new(),
            parent: None,
        }
    }

    fn child(&'a self) -> Self {
        Self {
            params: self.params.clone(),
            table_params: self.table_params.clone(),
            ctes: self.ctes.clone(),
            relations: Vec::new(),
            qualified_relations: HashMap::new(),
            aliased_sources: HashMap::new(),
            parent: Some(self),
        }
    }

    fn get_table_param(&self, name: &str) -> Option<&RowType> {
        self.table_params
            .get(name)
            .or_else(|| self.parent.and_then(|p| p.get_table_param(name)))
    }

    fn record_alias(&mut self, source: &TableFactor, resolved_alias: &str) {
        match source {
            TableFactor::Table {
                name,
                alias: Some(_),
                ..
            } => {
                if name != resolved_alias {
                    self.aliased_sources
                        .insert(name.clone(), resolved_alias.to_string());
                }
                let bare = table_default_alias(name);
                if bare != resolved_alias {
                    self.aliased_sources
                        .insert(bare.to_string(), resolved_alias.to_string());
                }
            }
            TableFactor::Table {
                name, alias: None, ..
            } => {
                if name != resolved_alias {
                    self.qualified_relations
                        .insert(name.clone(), resolved_alias.to_string());
                }
            }
            TableFactor::FnCall {
                call,
                alias: Some(_),
                ..
            } => {
                if call.name != resolved_alias {
                    self.aliased_sources
                        .insert(call.name.clone(), resolved_alias.to_string());
                }
            }
            _ => {}
        }
    }

    fn find_alias_hint(&self, orig: &str) -> Option<&str> {
        self.aliased_sources
            .get(orig)
            .map(String::as_str)
            .or_else(|| self.parent.and_then(|p| p.find_alias_hint(orig)))
    }

    fn get_cte(&self, name: &str) -> Option<&RowType> {
        self.ctes
            .get(name)
            .or_else(|| self.parent.and_then(|p| p.get_cte(name)))
    }

    fn get_relation(&self, alias: &str) -> Option<&RowType> {
        let lookup = self
            .qualified_relations
            .get(alias)
            .map(String::as_str)
            .unwrap_or(alias);
        self.relations
            .iter()
            .find(|(a, _)| a == lookup)
            .map(|(_, r)| r)
            .or_else(|| self.parent.and_then(|p| p.get_relation(alias)))
    }

    fn resolve_column(
        &self,
        table: Option<&str>,
        name: &str,
        range: TextRange,
    ) -> Result<ValueType, Diagnostic> {
        if let Some(tbl) = table {
            let row = self.get_relation(tbl).ok_or_else(|| {
                if let Some(alias) = self.find_alias_hint(tbl) {
                    Diagnostic::error(
                        format!("Table '{tbl}' is aliased as '{alias}'; use '{alias}' instead"),
                        range,
                    )
                } else {
                    Diagnostic::error(format!("Unknown table or alias '{tbl}'"), range)
                }
            })?;
            let col = row.get(name).ok_or_else(|| {
                Diagnostic::error(format!("Unknown column '{name}' on '{tbl}'"), range)
            })?;
            return Ok(col.value_type());
        }

        let mut matches: Vec<(&str, &ColumnType)> = Vec::new();
        for (alias, row) in &self.relations {
            if let Some(col) = row.get(name) {
                matches.push((alias.as_str(), col));
            }
        }
        match matches.len() {
            1 => Ok(matches[0].1.value_type()),
            n if n > 1 => {
                let sources = matches
                    .iter()
                    .map(|(a, _)| *a)
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(Diagnostic::error(
                    format!("Ambiguous column '{name}' (present in: {sources})"),
                    range,
                ))
            }
            _ => {
                if let Some(p) = self.parent {
                    p.resolve_column(None, name, range)
                } else {
                    Err(Diagnostic::error(format!("Unknown column '{name}'"), range))
                }
            }
        }
    }
}

pub struct TypeChecker<'a> {
    project: &'a ResolvedProject,
    cache: HashMap<(PathBuf, String), Signature>,
    in_progress: HashSet<(PathBuf, String)>,
    recorded_extern_calls: Vec<RecordedExternCall>,
}

impl<'a> TypeChecker<'a> {
    pub fn new(project: &'a ResolvedProject) -> Self {
        Self {
            project,
            cache: HashMap::new(),
            in_progress: HashSet::new(),
            recorded_extern_calls: Vec::new(),
        }
    }

    pub fn recorded_extern_calls(&self) -> &[RecordedExternCall] {
        &self.recorded_extern_calls
    }

    fn record_extern_call(
        &mut self,
        module_path: &Path,
        extern_source_path: &Path,
        position: CallPosition,
        args: Vec<CallArgInfo>,
        resolved: crate::dialect::ResolvedExternCall,
    ) {
        let pkg = self.project.package_for(module_path);
        let pkg_name = pkg
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "<root>".to_string());
        let is_dependency = pkg.is_some_and(|p| p.is_dependency);
        let from_dialect_pkg = self.project.is_dialect_extern_source(extern_source_path);
        self.recorded_extern_calls.push(RecordedExternCall {
            package_name: pkg_name,
            is_dependency,
            from_dialect_pkg,
            extern_name: resolved.extern_name.clone(),
            position,
            args,
            resolved,
        });
    }

    /// Re-resolve every recorded `pg` call site made inside dependency packages against
    /// the root project's active `pg` package.
    pub fn verify_package_pg_calls(&self) -> Vec<Diagnostic> {
        let dep_calls: Vec<RecordedExternCall> = self
            .recorded_extern_calls
            .iter()
            .filter(|r| r.is_dependency && r.from_dialect_pkg)
            .cloned()
            .collect();
        if dep_calls.is_empty() {
            return Vec::new();
        }
        let Some((target_label, target_overloads)) = self.project.root_active_pg_overloads() else {
            return Vec::new();
        };
        let root_manifest = self
            .project
            .packages
            .first()
            .and_then(|p| p.root.as_ref().map(|r| r.join("sqlm.toml")));
        self.project
            .dialect
            .verify_recorded_calls(&dep_calls, &target_overloads, &target_label)
            .into_iter()
            .map(|msg| {
                let mut d = Diagnostic::error(msg, TextRange::default());
                if let Some(ref p) = root_manifest {
                    d = d.with_path(p.clone());
                }
                d
            })
            .collect()
    }

    fn unknown_function_diagnostic(
        &self,
        module_path: &Path,
        call_name: &str,
        range: TextRange,
    ) -> Diagnostic {
        if self
            .project
            .is_unsafe_dialect_builtin(module_path, call_name)
        {
            return Diagnostic::error(
                format!(
                    "Function '{call_name}' is in 'pg/unsafe' and is not in global scope; add `from 'pg/unsafe' import {call_name};` to use it"
                ),
                range,
            );
        }
        let candidates = self.project.all_in_scope_function_names(module_path);
        if let Some(suggestion) = suggest_similar_name(call_name, candidates) {
            Diagnostic::error(
                format!("Unknown function '{call_name}' (did you mean '{suggestion}'?)"),
                range,
            )
        } else {
            Diagnostic::error(format!("Unknown function '{call_name}'"), range)
        }
    }

    fn infer_call_arg_infos(
        &mut self,
        args: &[Expr],
        module_path: &Path,
        scope: &Scope<'_>,
        has_group_by: bool,
    ) -> Result<Vec<CallArgInfo>, Vec<Diagnostic>> {
        let mut out = Vec::with_capacity(args.len());
        for arg in args {
            if matches!(arg, Expr::Star { .. }) {
                out.push(CallArgInfo {
                    pg_type: "unknown".to_string(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: true,
                });
                continue;
            }
            let is_string_literal = matches!(
                arg,
                Expr::Literal {
                    value: Literal::String(_),
                    ..
                }
            );
            let is_null_literal = matches!(
                arg,
                Expr::Literal {
                    value: Literal::Null,
                    ..
                }
            );
            let vt = self.infer_expr(arg, module_path, scope, has_group_by)?;
            out.push(CallArgInfo {
                pg_type: vt.pg_type,
                nullable: vt.nullable,
                is_string_literal,
                is_null_literal,
                is_star: false,
            });
        }
        Ok(out)
    }

    pub fn check_all(&mut self) -> Result<HashMap<(PathBuf, String), Signature>, Vec<Diagnostic>> {
        let mut errors = Vec::new();
        let keys: Vec<(PathBuf, String)> = self
            .project
            .modules
            .iter()
            .flat_map(|(path, m)| {
                m.definitions
                    .iter()
                    .map(move |d| (path.clone(), d.name.clone()))
            })
            .collect();

        for (path, name) in keys {
            if let Err(mut diags) = self.infer_definition(&path, &name) {
                errors.append(&mut diags);
            }
        }

        errors.extend(self.verify_package_pg_calls());

        if errors.is_empty() {
            Ok(self.cache.clone())
        } else {
            Err(errors)
        }
    }

    pub fn infer_definition(
        &mut self,
        module_path: &Path,
        name: &str,
    ) -> Result<Signature, Vec<Diagnostic>> {
        let canonical = module_path
            .canonicalize()
            .unwrap_or_else(|_| module_path.to_path_buf());
        let key = (canonical.clone(), name.to_string());
        if let Some(sig) = self.cache.get(&key) {
            return Ok(sig.clone());
        }
        if self.in_progress.contains(&key) {
            return Err(vec![
                Diagnostic::error(
                    format!("Recursive function '{name}' is not supported"),
                    TextRange::default(),
                )
                .with_path(canonical),
            ]);
        }

        let module = self.project.modules.get(&canonical).ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Unknown module '{}'", canonical.display()),
                TextRange::default(),
            )]
        })?;
        let def = module.get_def(name).ok_or_else(|| {
            vec![
                Diagnostic::error(format!("Unknown definition '{name}'"), TextRange::default())
                    .with_path(canonical.clone()),
            ]
        })?;

        self.in_progress.insert(key.clone());
        let res = self.check_def(&canonical, def);
        self.in_progress.remove(&key);

        match res {
            Ok(sig) => {
                self.cache.insert(key, sig.clone());
                Ok(sig)
            }
            Err(diags) => Err(diags
                .into_iter()
                .map(|d| {
                    if d.path.is_none() {
                        d.with_path(canonical.clone())
                    } else {
                        d
                    }
                })
                .collect()),
        }
    }

    fn schema_table_row(
        &self,
        module_path: &Path,
        name: &str,
        range: TextRange,
    ) -> Result<RowType, Diagnostic> {
        let lookup = self
            .project
            .lookup_table(module_path, name)
            .map_err(|msg| Diagnostic::error(msg, range))?;
        let (tbl, resolve_domains) = match lookup {
            TableLookup::Physical(t) => (t, true),
            TableLookup::Required { decl, .. } => (decl, false),
        };
        Ok(RowType::new(
            tbl.columns
                .iter()
                .map(|c| {
                    let type_str = if resolve_domains {
                        self.project.schema.resolve_domain(&c.type_sql)
                    } else {
                        c.type_sql.clone()
                    };
                    ColumnType {
                        name: c.name.clone(),
                        pg_type: normalize_pg_type(&type_str),
                        nullable: c.nullable,
                    }
                })
                .collect(),
        ))
    }

    fn check_def(&mut self, module_path: &Path, def: &Definition) -> Result<Signature, Vec<Diagnostic>> {
        let mut table_env = HashMap::new();
        for p in &def.params {
            if let Some(spec) = &p.table_spec {
                let cols = spec
                    .required_columns
                    .iter()
                    .map(|c| ColumnType {
                        name: c.name.clone(),
                        pg_type: normalize_pg_type(&c.type_sql),
                        nullable: c.nullable,
                    })
                    .collect();
                let rest_from = vec![p.name.clone()];
                table_env.insert(
                    p.name.clone(),
                    RowType {
                        columns: cols,
                        rest_from,
                    },
                );
            }
        }
        self.check_def_with_table_env(module_path, def, table_env)
    }

    fn check_def_with_table_env(
        &mut self,
        module_path: &Path,
        def: &Definition,
        table_env: HashMap<String, RowType>,
    ) -> Result<Signature, Vec<Diagnostic>> {
        let mut param_env = HashMap::new();
        for p in &def.params {
            if !p.is_table() {
                param_env.insert(
                    p.name.clone(),
                    ValueType {
                        pg_type: normalize_pg_type(&p.type_sql),
                        nullable: p.nullable,
                    },
                );
            }
        }
        let scope = Scope::new(param_env, table_env);
        if def.kind == DefKind::Expr {
            let expr = def.expr_body.as_ref().ok_or_else(|| {
                vec![Diagnostic::error(
                    format!("Missing body in expr '{}'", def.name),
                    def.range,
                )]
            })?;
            let vt = self.infer_expr(expr, module_path, &scope, false)?;
            return Ok(Signature {
                kind: def.kind,
                name: def.name.clone(),
                params: def.params.clone(),
                returns: None,
                returns_value: Some(vt),
                cardinality: RowCardinality::Void,
            });
        }

        let stmt = def.body.as_ref().ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Missing body in {} '{}'", def.kind.as_str(), def.name),
                def.range,
            )]
        })?;

        if def.kind == DefKind::Mut && matches!(stmt, Stmt::Select(_) | Stmt::SetOp(_)) {
            let unsafe_names: HashSet<String> = self
                .project
                .modules
                .get(module_path)
                .map(|m| {
                    m.imports
                        .iter()
                        .filter(|imp| imp.source == "pg/unsafe")
                        .flat_map(|imp| imp.items.iter())
                        .map(|it| it.alias.as_deref().unwrap_or(&it.name).to_ascii_lowercase())
                        .collect()
                })
                .unwrap_or_default();
            if !stmt_has_dml_cte(stmt) && !stmt_calls_any_fn(stmt, &unsafe_names) {
                return Err(vec![Diagnostic::error(
                    format!(
                        "mut '{}' must be an INSERT, UPDATE, DELETE, or a SELECT calling a 'pg/unsafe' function or data-modifying CTE",
                        def.name
                    ),
                    def.range,
                )]);
            }
        }

        let returns = match stmt {
            Stmt::Select(sel) => Some(self.infer_select(sel, module_path, &scope)?),
            Stmt::SetOp(set_op) => Some(self.infer_set_op(set_op, module_path, &scope)?),
            Stmt::Update(upd) => self.infer_update(upd, module_path, &scope)?,
            Stmt::Delete(del) => self.infer_delete(del, module_path, &scope)?,
            Stmt::Insert(ins) => self.infer_insert(ins, module_path, &scope)?,
        };

        let cardinality = if returns.is_none() {
            if def.single_row {
                return Err(vec![Diagnostic::error(
                    format!(
                        "{} one '{}' requires a RETURNING clause",
                        def.kind.as_str(),
                        def.name
                    ),
                    def.range,
                )]);
            }
            RowCardinality::Void
        } else if def.single_row {
            let inferred = self.infer_stmt_cardinality(stmt, module_path);
            match inferred {
                RowCardinality::One | RowCardinality::Optional => inferred,
                RowCardinality::Many | RowCardinality::Void => {
                    return Err(vec![Diagnostic::error(
                        format!(
                            "Cannot prove {} one '{}' returns at most one row; add LIMIT 1, an ungrouped aggregate, a single-row VALUES insert, or filter by a PRIMARY KEY / UNIQUE column",
                            def.kind.as_str(),
                            def.name
                        ),
                        def.range,
                    )]);
                }
            }
        } else {
            RowCardinality::Many
        };

        Ok(Signature {
            kind: def.kind,
            name: def.name.clone(),
            params: def.params.clone(),
            returns,
            returns_value: None,
            cardinality,
        })
    }

    /// Infer the concrete return RowType of a `fn` call expression inside `enclosing_def`
    /// (used by LSP completions so `from exclude_soft_deleted(users) u` resolves `users`'s columns).
    pub fn infer_call_in_def(
        &mut self,
        call: &CallExpr,
        module_path: &Path,
        enclosing_def: &Definition,
        ctes: &HashMap<String, RowType>,
    ) -> Option<RowType> {
        let mut param_env = HashMap::new();
        let mut table_env = HashMap::new();
        for p in &enclosing_def.params {
            if let Some(spec) = &p.table_spec {
                table_env.insert(
                    p.name.clone(),
                    RowType {
                        columns: spec
                            .required_columns
                            .iter()
                            .map(|c| ColumnType {
                                name: c.name.clone(),
                                pg_type: normalize_pg_type(&c.type_sql),
                                nullable: c.nullable,
                            })
                            .collect(),
                        rest_from: vec![p.name.clone()],
                    },
                );
            } else {
                param_env.insert(
                    p.name.clone(),
                    ValueType {
                        pg_type: normalize_pg_type(&p.type_sql),
                        nullable: p.nullable,
                    },
                );
            }
        }
        let mut scope = Scope::new(param_env, table_env);
        scope.ctes = ctes.clone();
        self.infer_fn_call(call, module_path, &scope)
            .ok()
            .map(|(_, row)| row)
    }

    fn process_with<'b>(
        &mut self,
        with: Option<&WithClause>,
        module_path: &Path,
        parent: &'b Scope<'b>,
    ) -> Result<Scope<'b>, Vec<Diagnostic>> {
        let mut child = parent.child();
        let Some(with_clause) = with else {
            return Ok(child);
        };
        for cte in &with_clause.ctes {
            let row = match &cte.body {
                CteBody::Call(call) => self.infer_fn_call(call, module_path, &child)?.1,
                CteBody::Stmt(stmt) => match stmt.as_ref() {
                    Stmt::SetOp(set_op) => self.infer_set_op(set_op, module_path, &child)?,
                    Stmt::Select(sel) => self.infer_select(sel, module_path, &child)?,
                    Stmt::Update(upd) => self
                        .infer_update(upd, module_path, &child)?
                        .ok_or_else(|| {
                            vec![Diagnostic::error(
                                format!("Data-modifying CTE '{}' must have a RETURNING clause", cte.name),
                                cte.range,
                            )]
                        })?,
                    Stmt::Delete(del) => self
                        .infer_delete(del, module_path, &child)?
                        .ok_or_else(|| {
                            vec![Diagnostic::error(
                                format!("Data-modifying CTE '{}' must have a RETURNING clause", cte.name),
                                cte.range,
                            )]
                        })?,
                    Stmt::Insert(ins) => self
                        .infer_insert(ins, module_path, &child)?
                        .ok_or_else(|| {
                            vec![Diagnostic::error(
                                format!("Data-modifying CTE '{}' must have a RETURNING clause", cte.name),
                                cte.range,
                            )]
                        })?,
                },
            };
            child.ctes.insert(cte.name.clone(), row);
        }
        Ok(child)
    }

    fn infer_relation_arg(
        &mut self,
        arg: &Expr,
        module_path: &Path,
        scope: &Scope<'_>,
        param_name: &str,
    ) -> Result<RowType, Vec<Diagnostic>> {
        match arg {
            Expr::Column {
                table: None,
                name,
                range,
            } => {
                if let Some(cte_row) = scope.get_cte(name) {
                    Ok(cte_row.clone())
                } else {
                    self.schema_table_row(module_path, name, *range)
                        .map_err(|d| vec![d])
                }
            }
            Expr::Column {
                table: Some(schema),
                name,
                range,
            } => {
                let qualified = format!("{schema}.{name}");
                self.schema_table_row(module_path, &qualified, *range)
                    .map_err(|d| vec![d])
            }
            Expr::Call(inner_call) => Ok(self.infer_fn_call(inner_call, module_path, scope)?.1),
            Expr::Param { name, range } => scope.get_table_param(name).cloned().ok_or_else(|| {
                vec![Diagnostic::error(
                    format!("Unknown table parameter '${name}'"),
                    *range,
                )]
            }),
            Expr::Subquery { stmt, range } => match stmt.as_ref() {
                Stmt::Select(sel) => self.infer_select(sel, module_path, scope),
                Stmt::SetOp(set_op) => self.infer_set_op(set_op, module_path, scope),
                _ => Err(vec![Diagnostic::error(
                    format!("Subquery passed to '${param_name}' must be a SELECT statement"),
                    *range,
                )]),
            },
            _ => Err(vec![Diagnostic::error(
                format!(
                    "Expected a table, CTE, or fn call for table parameter '${param_name}'"
                ),
                arg.range(),
            )]),
        }
    }

    fn infer_fn_call(
        &mut self,
        call: &CallExpr,
        module_path: &Path,
        scope: &Scope<'_>,
    ) -> Result<(String, RowType), Vec<Diagnostic>> {
        if let Some((target_path, target_def)) = self.project.get_fn(module_path, &call.name) {
            if target_def.kind == DefKind::Expr {
                return Err(vec![Diagnostic::error(
                    format!(
                        "'{}' is an 'expr', not a table 'fn', and cannot be used in FROM/JOIN",
                        target_def.name
                    ),
                    call.range,
                )]);
            }
            let target_path = target_path.clone();
            let target_def = target_def.clone();
            let target_name = target_def.name.clone();
            let sig = self.infer_definition(&target_path, &target_name)?;

            if call.args.len() != sig.params.len() {
                return Err(vec![Diagnostic::error(
                    format!(
                        "Function '{}' expects {} argument(s), got {}",
                        sig.name,
                        sig.params.len(),
                        call.args.len()
                    ),
                    call.range,
                )]);
            }

            let mut errors = Vec::new();
            let mut concrete_table_env: HashMap<String, RowType> = HashMap::new();

            for (arg, param) in call.args.iter().zip(sig.params.iter()) {
                if let Some(spec) = &param.table_spec {
                    match self.infer_relation_arg(arg, module_path, scope, &param.name) {
                        Ok(arg_row) => {
                            for req in &spec.required_columns {
                                let req_type = normalize_pg_type(&req.type_sql);
                                match arg_row.get(&req.name) {
                                    None => {
                                        let suffix = if req.nullable { "?" } else { "!" };
                                        errors.push(Diagnostic::error(
                                            format!(
                                                "Relation passed to '${}' of '{}' is missing required column '{} {}{}'",
                                                param.name, sig.name, req.name, req_type, suffix
                                            ),
                                            arg.range(),
                                        ));
                                    }
                                    Some(actual) => {
                                        if !types_compatible(&actual.pg_type, &req.type_sql, false) {
                                            errors.push(Diagnostic::error(
                                                format!(
                                                    "Column '{}' on relation passed to '${}' of '{}' has type '{}', expected '{}'",
                                                    req.name, param.name, sig.name, actual.pg_type, req_type
                                                ),
                                                arg.range(),
                                            ));
                                        }
                                        if actual.nullable && !req.nullable {
                                            errors.push(Diagnostic::error(
                                                format!(
                                                    "Column '{}' on relation passed to '${}' of '{}' is nullable, but '{}' requires '{} {}!'",
                                                    req.name, param.name, sig.name, sig.name, req.name, req_type
                                                ),
                                                arg.range(),
                                            ));
                                        }
                                    }
                                }
                            }
                            concrete_table_env.insert(param.name.clone(), arg_row);
                        }
                        Err(mut diags) => errors.append(&mut diags),
                    }
                } else {
                    match self.infer_expr(arg, module_path, scope, false) {
                        Ok(arg_type) => {
                            let is_str_lit = matches!(
                                arg,
                                Expr::Literal {
                                    value: Literal::String(_),
                                    ..
                                }
                            );
                            if !types_compatible(&arg_type.pg_type, &param.type_sql, is_str_lit) {
                                errors.push(Diagnostic::error(
                                    format!(
                                        "Argument for '${}' of '{}' has type '{}', expected '{}'",
                                        param.name,
                                        sig.name,
                                        arg_type.pg_type,
                                        normalize_pg_type(&param.type_sql)
                                    ),
                                    arg.range(),
                                ));
                            }
                            if arg_type.nullable && !param.nullable {
                                errors.push(Diagnostic::error(
                                    format!(
                                        "Nullable argument passed to non-null parameter '${}' of '{}'",
                                        param.name, sig.name
                                    ),
                                    arg.range(),
                                ));
                            }
                        }
                        Err(mut diags) => errors.append(&mut diags),
                    }
                }
            }
            if !errors.is_empty() {
                return Err(errors);
            }

            let row = if !concrete_table_env.is_empty() {
                let instantiated =
                    self.check_def_with_table_env(&target_path, &target_def, concrete_table_env)?;
                instantiated.returns.unwrap_or_else(|| RowType::new(vec![]))
            } else {
                sig.returns.unwrap_or_else(|| RowType::new(vec![]))
            };
            return Ok((sig.name, row));
        }

        if let Some((ext_path, overloads)) = self.project.get_extern(module_path, &call.name) {
            let ext_path = ext_path.clone();
            let owned_overloads: Vec<_> = overloads.into_iter().cloned().collect();
            let arg_infos = self.infer_call_arg_infos(&call.args, module_path, scope, false)?;
            let pos = CallPosition::Table;
            let resolved = self
                .project
                .dialect
                .resolve_overload(&call.name, &owned_overloads, &arg_infos, pos)
                .map_err(|msg| vec![Diagnostic::error(msg, call.range)])?;
            let row = resolved
                .return_row
                .clone()
                .unwrap_or_else(|| RowType::new(Vec::new()));
            let alias = resolved.extern_name.clone();
            self.record_extern_call(module_path, &ext_path, pos, arg_infos, resolved);
            return Ok((alias, row));
        }

        Err(vec![self.unknown_function_diagnostic(
            module_path,
            &call.name,
            call.range,
        )])
    }

    fn infer_source(
        &mut self,
        source: &TableFactor,
        module_path: &Path,
        scope: &Scope<'_>,
    ) -> Result<(String, RowType), Vec<Diagnostic>> {
        match source {
            TableFactor::Table { name, alias, range } => {
                let rel_alias = alias
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| table_default_alias(name).to_string());
                let row = if let Some(cte_row) = scope.get_cte(name) {
                    cte_row.clone()
                } else {
                    self.schema_table_row(module_path, name, *range)
                        .map_err(|d| vec![d])?
                };
                Ok((rel_alias, row))
            }
            TableFactor::FnCall { call, alias, .. } => {
                let (default_alias, mut row) = self.infer_fn_call(call, module_path, scope)?;
                let rel_alias = alias
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or(default_alias);
                if let Some(a) = alias {
                    if !a.columns.is_empty() {
                        row = RowType::new(
                            a.columns
                                .iter()
                                .enumerate()
                                .map(|(i, cname)| {
                                    let base = row.columns.get(i);
                                    ColumnType {
                                        name: cname.clone(),
                                        pg_type: base
                                            .map(|b| b.pg_type.clone())
                                            .unwrap_or_else(|| "unknown".to_string()),
                                        nullable: base.map(|b| b.nullable).unwrap_or(true),
                                    }
                                })
                                .collect(),
                        );
                    }
                }
                Ok((rel_alias, row))
            }
            TableFactor::Subquery { stmt, alias, range } => {
                let row = match stmt.as_ref() {
                    Stmt::Select(sel) => self.infer_select(sel, module_path, scope)?,
                    Stmt::SetOp(set_op) => self.infer_set_op(set_op, module_path, scope)?,
                    _ => {
                        return Err(vec![Diagnostic::error(
                            "Subquery in FROM must be a SELECT statement",
                            *range,
                        )]);
                    }
                };
                let rel_alias = alias
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_default();
                Ok((rel_alias, row))
            }
            TableFactor::Param { name, alias, range } => {
                let row = scope.get_table_param(name).cloned().ok_or_else(|| {
                    vec![Diagnostic::error(
                        format!("Unknown table parameter '${name}'"),
                        *range,
                    )]
                })?;
                let rel_alias = alias
                    .as_ref()
                    .map(|a| a.name.clone())
                    .unwrap_or_else(|| name.clone());
                Ok((rel_alias, row))
            }
        }
    }

    fn infer_set_op(
        &mut self,
        set_op: &SetOpStmt,
        module_path: &Path,
        parent: &Scope<'_>,
    ) -> Result<RowType, Vec<Diagnostic>> {
        self.infer_set_op_inner(set_op, module_path, parent, true)
    }

    fn infer_set_op_inner(
        &mut self,
        set_op: &SetOpStmt,
        module_path: &Path,
        parent: &Scope<'_>,
        require_named: bool,
    ) -> Result<RowType, Vec<Diagnostic>> {
        let left_row = match set_op.left.as_ref() {
            Stmt::Select(s) => self.infer_select_inner(s, module_path, parent, require_named)?,
            Stmt::SetOp(so) => self.infer_set_op_inner(so, module_path, parent, require_named)?,
            _ => {
                return Err(vec![Diagnostic::error(
                    "Set operation branch must be a SELECT query",
                    set_op.range,
                )]);
            }
        };
        // Right branch of UNION/INTERSECT/EXCEPT inherits output column names from the left branch.
        let right_row = match set_op.right.as_ref() {
            Stmt::Select(s) => self.infer_select_inner(s, module_path, parent, false)?,
            Stmt::SetOp(so) => self.infer_set_op_inner(so, module_path, parent, false)?,
            _ => {
                return Err(vec![Diagnostic::error(
                    "Set operation branch must be a SELECT query",
                    set_op.range,
                )]);
            }
        };

        if left_row.columns.len() != right_row.columns.len() {
            return Err(vec![Diagnostic::error(
                format!(
                    "{} branches have different column counts ({} vs {})",
                    set_op.op.as_sql(),
                    left_row.columns.len(),
                    right_row.columns.len()
                ),
                set_op.range,
            )]);
        }

        let columns = left_row
            .columns
            .iter()
            .zip(right_row.columns.iter())
            .map(|(l, r)| ColumnType {
                name: l.name.clone(),
                pg_type: common_type(&[l.pg_type.clone(), r.pg_type.clone()]),
                nullable: l.nullable || r.nullable,
            })
            .collect();

        Ok(RowType::new(columns))
    }

    fn infer_select(
        &mut self,
        sel: &SelectStmt,
        module_path: &Path,
        parent: &Scope<'_>,
    ) -> Result<RowType, Vec<Diagnostic>> {
        self.infer_select_inner(sel, module_path, parent, true)
    }

    fn infer_select_inner(
        &mut self,
        sel: &SelectStmt,
        module_path: &Path,
        parent: &Scope<'_>,
        require_named: bool,
    ) -> Result<RowType, Vec<Diagnostic>> {
        let with_scope = self.process_with(sel.with.as_ref(), module_path, parent)?;
        let mut block_scope = with_scope.child();
        let mut errors = Vec::new();

        for src in &sel.from {
            match self.infer_source(src, module_path, &block_scope) {
                Ok((alias, row)) => {
                    block_scope.record_alias(src, &alias);
                    block_scope.relations.push((alias, row));
                }
                Err(mut diags) => errors.append(&mut diags),
            }
        }

        for join in &sel.joins {
            match self.infer_source(&join.table, module_path, &block_scope) {
                Ok((j_alias, mut j_row)) => {
                    block_scope.record_alias(&join.table, &j_alias);
                    match join.kind {
                        JoinKind::Left => j_row = j_row.as_nullable(),
                        JoinKind::Right => {
                            for (_, r) in &mut block_scope.relations {
                                *r = r.as_nullable();
                            }
                        }
                        JoinKind::Full => {
                            for (_, r) in &mut block_scope.relations {
                                *r = r.as_nullable();
                            }
                            j_row = j_row.as_nullable();
                        }
                        JoinKind::Inner | JoinKind::Cross => {}
                    }
                    block_scope.relations.push((j_alias, j_row));
                }
                Err(mut diags) => errors.append(&mut diags),
            }
            if let Some(ref on_expr) = join.on {
                if let Err(mut diags) = self.infer_expr(on_expr, module_path, &block_scope, false) {
                    errors.append(&mut diags);
                }
            }
        }

        let has_group_by = !sel.group_by.is_empty();

        for d_expr in &sel.distinct_on {
            if let Err(mut diags) = self.infer_expr(d_expr, module_path, &block_scope, has_group_by) {
                errors.append(&mut diags);
            }
        }
        if let Some(ref where_expr) = sel.selection {
            if let Err(mut diags) = self.infer_expr(where_expr, module_path, &block_scope, false) {
                errors.append(&mut diags);
            }
        }
        for g in &sel.group_by {
            if let Err(mut diags) = self.infer_expr(g, module_path, &block_scope, false) {
                errors.append(&mut diags);
            }
        }
        if let Some(ref having_expr) = sel.having {
            if let Err(mut diags) =
                self.infer_expr(having_expr, module_path, &block_scope, has_group_by)
            {
                errors.append(&mut diags);
            }
        }

        let mut out_cols: Vec<ColumnType> = Vec::new();
        let mut out_rest: Vec<String> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();

        for item in &sel.projection {
            match item {
                SelectItem::Star { range } => {
                    for (_, row) in &block_scope.relations {
                        for col in &row.columns {
                            if !seen_names.insert(col.name.clone()) {
                                errors.push(Diagnostic::error(
                                    format!("Duplicate output column name '{}'", col.name),
                                    *range,
                                ));
                            } else {
                                out_cols.push(col.clone());
                            }
                        }
                        for r in &row.rest_from {
                            if !out_rest.contains(r) {
                                out_rest.push(r.clone());
                            }
                        }
                    }
                }
                SelectItem::QualifiedStar { table, range } => {
                    if let Some(row) = block_scope.get_relation(table) {
                        for col in &row.columns {
                            if !seen_names.insert(col.name.clone()) {
                                errors.push(Diagnostic::error(
                                    format!("Duplicate output column name '{}'", col.name),
                                    *range,
                                ));
                            } else {
                                out_cols.push(col.clone());
                            }
                        }
                        for r in &row.rest_from {
                            if !out_rest.contains(r) {
                                out_rest.push(r.clone());
                            }
                        }
                    } else {
                        errors.push(Diagnostic::error(
                            format!("Unknown table or alias '{table}'"),
                            *range,
                        ));
                    }
                }
                SelectItem::Expr { expr, alias, range } => {
                    match self.infer_expr(expr, module_path, &block_scope, has_group_by) {
                        Ok(vt) => {
                            let inferred = alias.clone().or_else(|| default_output_name(expr));
                            let Some(cname) = inferred else {
                                if require_named {
                                    errors.push(Diagnostic::error(
                                        "Unnamed output column; add an explicit alias (e.g. `as <name>`)",
                                        *range,
                                    ));
                                } else {
                                    out_cols.push(ColumnType {
                                        name: "?column?".to_string(),
                                        pg_type: vt.pg_type,
                                        nullable: vt.nullable,
                                    });
                                }
                                continue;
                            };
                            if !seen_names.insert(cname.clone()) {
                                errors.push(Diagnostic::error(
                                    format!("Duplicate output column name '{cname}'"),
                                    *range,
                                ));
                            } else {
                                out_cols.push(ColumnType {
                                    name: cname,
                                    pg_type: vt.pg_type,
                                    nullable: vt.nullable,
                                });
                            }
                        }
                        Err(mut diags) => errors.append(&mut diags),
                    }
                }
            }
        }

        // Validate ORDER BY (SELECT aliases are visible)
        let alias_row = RowType::new(out_cols.clone());
        for item in &sel.order_by {
            if let Expr::Column {
                table: None, name, ..
            } = &item.expr
            {
                if alias_row.get(name).is_some() {
                    continue;
                }
            }
            if let Err(mut diags) =
                self.infer_expr(&item.expr, module_path, &block_scope, has_group_by)
            {
                errors.append(&mut diags);
            }
        }

        if !errors.is_empty() {
            return Err(errors);
        }

        Ok(RowType {
            columns: out_cols,
            rest_from: out_rest,
        })
    }

    fn infer_update(
        &mut self,
        upd: &UpdateStmt,
        module_path: &Path,
        parent: &Scope<'_>,
    ) -> Result<Option<RowType>, Vec<Diagnostic>> {
        let with_scope = self.process_with(upd.with.as_ref(), module_path, parent)?;
        let mut block_scope = with_scope.child();
        let mut errors = Vec::new();

        match self.infer_source(&upd.target, module_path, &block_scope) {
            Ok((alias, row)) => {
                block_scope.record_alias(&upd.target, &alias);
                block_scope.relations.push((alias, row));
            }
            Err(mut diags) => errors.append(&mut diags),
        }
        for src in &upd.from {
            match self.infer_source(src, module_path, &block_scope) {
                Ok((alias, row)) => {
                    block_scope.record_alias(src, &alias);
                    block_scope.relations.push((alias, row));
                }
                Err(mut diags) => errors.append(&mut diags),
            }
        }
        for join in &upd.joins {
            match self.infer_source(&join.table, module_path, &block_scope) {
                Ok((alias, row)) => {
                    block_scope.record_alias(&join.table, &alias);
                    block_scope.relations.push((alias, row));
                }
                Err(mut diags) => errors.append(&mut diags),
            }
        }
        for (_, val) in &upd.assignments {
            if let Err(mut diags) = self.infer_expr(val, module_path, &block_scope, false) {
                errors.append(&mut diags);
            }
        }
        if let Some(ref where_expr) = upd.selection {
            if let Err(mut diags) = self.infer_expr(where_expr, module_path, &block_scope, false) {
                errors.append(&mut diags);
            }
        }

        let ret = self.infer_returning(&upd.returning, module_path, &block_scope, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(ret)
    }

    fn infer_delete(
        &mut self,
        del: &DeleteStmt,
        module_path: &Path,
        parent: &Scope<'_>,
    ) -> Result<Option<RowType>, Vec<Diagnostic>> {
        let with_scope = self.process_with(del.with.as_ref(), module_path, parent)?;
        let mut block_scope = with_scope.child();
        let mut errors = Vec::new();

        match self.infer_source(&del.target, module_path, &block_scope) {
            Ok((alias, row)) => {
                block_scope.record_alias(&del.target, &alias);
                block_scope.relations.push((alias, row));
            }
            Err(mut diags) => errors.append(&mut diags),
        }
        for src in &del.using {
            match self.infer_source(src, module_path, &block_scope) {
                Ok((alias, row)) => {
                    block_scope.record_alias(src, &alias);
                    block_scope.relations.push((alias, row));
                }
                Err(mut diags) => errors.append(&mut diags),
            }
        }
        if let Some(ref where_expr) = del.selection {
            if let Err(mut diags) = self.infer_expr(where_expr, module_path, &block_scope, false) {
                errors.append(&mut diags);
            }
        }

        let ret = self.infer_returning(&del.returning, module_path, &block_scope, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(ret)
    }

    fn infer_insert(
        &mut self,
        ins: &InsertStmt,
        module_path: &Path,
        parent: &Scope<'_>,
    ) -> Result<Option<RowType>, Vec<Diagnostic>> {
        let with_scope = self.process_with(ins.with.as_ref(), module_path, parent)?;
        let mut block_scope = with_scope.child();
        let mut errors = Vec::new();

        let mut target_info: Option<(String, RowType)> = None;
        match self.infer_source(&ins.target, module_path, &block_scope) {
            Ok((alias, row)) => {
                for col in &ins.columns {
                    if !row.columns.iter().any(|c| c.name == *col) {
                        errors.push(Diagnostic::error(
                            format!("Unknown column '{col}' on table '{alias}'"),
                            ins.range,
                        ));
                    }
                }
                block_scope.record_alias(&ins.target, &alias);
                target_info = Some((alias.clone(), row.clone()));
                block_scope.relations.push((alias, row));
            }
            Err(mut diags) => errors.append(&mut diags),
        }
        for row in &ins.values {
            if !ins.columns.is_empty() && row.len() != ins.columns.len() {
                errors.push(Diagnostic::error(
                    format!(
                        "INSERT has {} target column(s) but VALUES row has {} expression(s)",
                        ins.columns.len(),
                        row.len()
                    ),
                    ins.range,
                ));
            }
            for expr in row {
                if let Err(mut diags) = self.infer_expr(expr, module_path, &with_scope, false) {
                    errors.append(&mut diags);
                }
            }
        }
        if let Some(ref q) = ins.query {
            if let Stmt::Select(sel) = q.as_ref() {
                if let Err(mut diags) = self.infer_select_inner(sel, module_path, &block_scope, false) {
                    errors.append(&mut diags);
                }
            }
        }
        if let Some(ref oc) = ins.on_conflict {
            if let Some(ConflictTarget::Columns {
                columns,
                where_clause,
            }) = &oc.target
            {
                if let Some((ref alias, ref row)) = target_info {
                    for col in columns {
                        if !row.columns.iter().any(|c| c.name == *col) {
                            errors.push(Diagnostic::error(
                                format!("Unknown ON CONFLICT column '{col}' on table '{alias}'"),
                                oc.range,
                            ));
                        }
                    }
                }
                if let Some(wc) = where_clause {
                    if let Err(mut diags) = self.infer_expr(wc, module_path, &block_scope, false) {
                        errors.append(&mut diags);
                    }
                }
            }
            if let ConflictAction::DoUpdate {
                assignments,
                selection,
            } = &oc.action
            {
                let mut conflict_scope = block_scope.child();
                if let Some((_, ref row)) = target_info {
                    conflict_scope
                        .relations
                        .push(("excluded".to_string(), row.clone()));
                }
                for (col, expr) in assignments {
                    if let Some((ref alias, ref row)) = target_info {
                        if !row.columns.iter().any(|c| c.name == *col) {
                            errors.push(Diagnostic::error(
                                format!(
                                    "Unknown column '{col}' in ON CONFLICT DO UPDATE on table '{alias}'"
                                ),
                                oc.range,
                            ));
                        }
                    }
                    if let Err(mut diags) =
                        self.infer_expr(expr, module_path, &conflict_scope, false)
                    {
                        errors.append(&mut diags);
                    }
                }
                if let Some(sel) = selection {
                    if let Err(mut diags) =
                        self.infer_expr(sel, module_path, &conflict_scope, false)
                    {
                        errors.append(&mut diags);
                    }
                }
            }
        }

        let ret = self.infer_returning(&ins.returning, module_path, &block_scope, &mut errors);
        if !errors.is_empty() {
            return Err(errors);
        }
        Ok(ret)
    }

    fn infer_returning(
        &mut self,
        items: &[SelectItem],
        module_path: &Path,
        scope: &Scope<'_>,
        errors: &mut Vec<Diagnostic>,
    ) -> Option<RowType> {
        if items.is_empty() {
            return None;
        }
        let mut out_cols = Vec::new();
        let mut seen = HashSet::new();
        for item in items {
            match item {
                SelectItem::Star { range } => {
                    for (_, row) in &scope.relations {
                        for col in &row.columns {
                            if !seen.insert(col.name.clone()) {
                                errors.push(Diagnostic::error(
                                    format!("Duplicate output column name '{}'", col.name),
                                    *range,
                                ));
                            } else {
                                out_cols.push(col.clone());
                            }
                        }
                    }
                }
                SelectItem::QualifiedStar { table, range } => {
                    if let Some(row) = scope.get_relation(table) {
                        for col in &row.columns {
                            if !seen.insert(col.name.clone()) {
                                errors.push(Diagnostic::error(
                                    format!("Duplicate output column name '{}'", col.name),
                                    *range,
                                ));
                            } else {
                                out_cols.push(col.clone());
                            }
                        }
                    } else {
                        errors.push(Diagnostic::error(
                            format!("Unknown table or alias '{table}'"),
                            *range,
                        ));
                    }
                }
                SelectItem::Expr { expr, alias, range } => {
                    match self.infer_expr(expr, module_path, scope, false) {
                        Ok(vt) => {
                            let Some(cname) = alias.clone().or_else(|| default_output_name(expr)) else {
                                errors.push(Diagnostic::error(
                                    "Unnamed output column in RETURNING; add an explicit alias (e.g. `as <name>`)",
                                    *range,
                                ));
                                continue;
                            };
                            if !seen.insert(cname.clone()) {
                                errors.push(Diagnostic::error(
                                    format!("Duplicate output column name '{cname}'"),
                                    *range,
                                ));
                            } else {
                                out_cols.push(ColumnType {
                                    name: cname,
                                    pg_type: vt.pg_type,
                                    nullable: vt.nullable,
                                });
                            }
                        }
                        Err(mut diags) => errors.append(&mut diags),
                    }
                }
            }
        }
        Some(RowType::new(out_cols))
    }

    fn infer_expr(
        &mut self,
        expr: &Expr,
        module_path: &Path,
        scope: &Scope<'_>,
        has_group_by: bool,
    ) -> Result<ValueType, Vec<Diagnostic>> {
        match expr {
            Expr::Paren { inner, .. } => self.infer_expr(inner, module_path, scope, has_group_by),
            Expr::Literal { value, .. } => Ok(match value {
                Literal::Null => ValueType {
                    pg_type: "unknown".to_string(),
                    nullable: true,
                },
                Literal::Bool(_) => ValueType {
                    pg_type: "boolean".to_string(),
                    nullable: false,
                },
                Literal::String(_) => ValueType {
                    pg_type: "text".to_string(),
                    nullable: false,
                },
                Literal::Number(n) => ValueType {
                    pg_type: if n.contains('.') {
                        "numeric".to_string()
                    } else {
                        "integer".to_string()
                    },
                    nullable: false,
                },
            }),
            Expr::TypedLiteral { type_sql, .. } => Ok(ValueType {
                pg_type: normalize_pg_type(type_sql),
                nullable: false,
            }),
            Expr::Interval { .. } => Ok(ValueType {
                pg_type: "interval".to_string(),
                nullable: false,
            }),
            Expr::Param { name, range } => scope.params.get(name).cloned().ok_or_else(|| {
                vec![Diagnostic::error(
                    format!("Undeclared parameter '${name}'"),
                    *range,
                )]
            }),
            Expr::BindParam { .. } => Ok(ValueType {
                pg_type: "unknown".to_string(),
                nullable: true,
            }),
            Expr::Column { table, name, range } => scope
                .resolve_column(table.as_deref(), name, *range)
                .map_err(|d| vec![d]),
            Expr::Star { .. } => Ok(ValueType {
                pg_type: "unknown".to_string(),
                nullable: false,
            }),
            Expr::Cast { expr, type_sql, .. } => {
                let inner = self.infer_expr(expr, module_path, scope, has_group_by)?;
                Ok(ValueType {
                    pg_type: normalize_pg_type(type_sql),
                    nullable: inner.nullable,
                })
            }
            Expr::Unary { op, expr, .. } => {
                let inner = self.infer_expr(expr, module_path, scope, has_group_by)?;
                if op == "NOT" {
                    Ok(ValueType {
                        pg_type: "boolean".to_string(),
                        nullable: inner.nullable,
                    })
                } else {
                    Ok(inner)
                }
            }
            Expr::IsNull { expr, .. } => {
                self.infer_expr(expr, module_path, scope, has_group_by)?;
                Ok(ValueType {
                    pg_type: "boolean".to_string(),
                    nullable: false,
                })
            }
            Expr::InList { expr, list, .. } => {
                let lt = self.infer_expr(expr, module_path, scope, has_group_by)?;
                let mut nullable = lt.nullable;
                for item in list {
                    let it = self.infer_expr(item, module_path, scope, has_group_by)?;
                    nullable |= it.nullable;
                }
                Ok(ValueType {
                    pg_type: "boolean".to_string(),
                    nullable,
                })
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                let et = self.infer_expr(expr, module_path, scope, has_group_by)?;
                let lt = self.infer_expr(low, module_path, scope, has_group_by)?;
                let ht = self.infer_expr(high, module_path, scope, has_group_by)?;
                Ok(ValueType {
                    pg_type: "boolean".to_string(),
                    nullable: et.nullable || lt.nullable || ht.nullable,
                })
            }
            Expr::Exists { stmt, .. } => {
                match stmt.as_ref() {
                    Stmt::Select(sel) => {
                        self.infer_select_inner(sel, module_path, scope, false)?;
                    }
                    Stmt::SetOp(so) => {
                        self.infer_set_op_inner(so, module_path, scope, false)?;
                    }
                    _ => {}
                }
                Ok(ValueType {
                    pg_type: "boolean".to_string(),
                    nullable: false,
                })
            }
            Expr::Extract { expr, .. } => {
                let inner = self.infer_expr(expr, module_path, scope, has_group_by)?;
                Ok(ValueType {
                    pg_type: "numeric".to_string(),
                    nullable: inner.nullable,
                })
            }
            Expr::Over {
                expr,
                partition_by,
                order_by,
                frame,
                range,
            } => {
                for p in partition_by {
                    self.infer_expr(p, module_path, scope, has_group_by)?;
                }
                for o in order_by {
                    self.infer_expr(&o.expr, module_path, scope, has_group_by)?;
                }
                if let Some(frame_sql) = frame {
                    for tok in crate::lexer::lex(frame_sql) {
                        if tok.kind == crate::syntax::SyntaxKind::PARAM {
                            let name = tok.text.trim_start_matches('$');
                            if !scope.params.contains_key(name) {
                                return Err(vec![Diagnostic::error(
                                    format!("Unknown parameter '${name}'"),
                                    *range,
                                )]);
                            }
                        }
                    }
                }
                self.infer_window_expr(expr, module_path, scope, frame.is_some())
            }
            Expr::Binary {
                left, op, right, ..
            } => {
                let lt = self.infer_expr(left, module_path, scope, has_group_by)?;
                let rt = self.infer_expr(right, module_path, scope, has_group_by)?;
                let nullable = lt.nullable || rt.nullable;
                let pg_type = match op.as_str() {
                    "AND" | "OR" | "=" | "<>" | "!=" | "<" | "<=" | ">" | ">=" | "LIKE"
                    | "ILIKE" | "NOT LIKE" | "NOT ILIKE" => "boolean".to_string(),
                    "||" => "text".to_string(),
                    "+" | "-" => {
                        if matches!(lt.pg_type.as_str(), "timestamptz" | "timestamp" | "date")
                            && rt.pg_type == "interval"
                        {
                            if lt.pg_type == "timestamptz" {
                                "timestamptz".to_string()
                            } else {
                                "timestamp".to_string()
                            }
                        } else if matches!(lt.pg_type.as_str(), "timestamptz" | "timestamp")
                            && matches!(rt.pg_type.as_str(), "timestamptz" | "timestamp")
                        {
                            "interval".to_string()
                        } else {
                            promote_numeric(&lt.pg_type, &rt.pg_type)
                        }
                    }
                    "*" | "/" | "%" => promote_numeric(&lt.pg_type, &rt.pg_type),
                    _ => "unknown".to_string(),
                };
                Ok(ValueType { pg_type, nullable })
            }
            Expr::Filter {
                agg, where_expr, ..
            } => {
                self.infer_expr(where_expr, module_path, scope, false)?;
                match agg.as_ref() {
                    Expr::Call(call) => self.infer_call_expr(call, module_path, scope, has_group_by, true),
                    other => self.infer_expr(other, module_path, scope, has_group_by),
                }
            }
            Expr::Call(call) => self.infer_call_expr(call, module_path, scope, has_group_by, false),
            Expr::Case {
                operand,
                whens,
                else_expr,
                ..
            } => {
                if let Some(op) = operand {
                    self.infer_expr(op, module_path, scope, has_group_by)?;
                }
                let mut branch_types = Vec::new();
                for (cond, then_e) in whens {
                    self.infer_expr(cond, module_path, scope, has_group_by)?;
                    branch_types.push(self.infer_expr(then_e, module_path, scope, has_group_by)?);
                }
                let nullable = if let Some(el) = else_expr {
                    branch_types.push(self.infer_expr(el, module_path, scope, has_group_by)?);
                    branch_types.iter().any(|t| t.nullable)
                } else {
                    true
                };
                let pg_type = common_type(
                    &branch_types
                        .iter()
                        .map(|t| t.pg_type.clone())
                        .collect::<Vec<_>>(),
                );
                Ok(ValueType { pg_type, nullable })
            }
            Expr::Subquery { stmt, range } => match stmt.as_ref() {
                Stmt::Select(sel) => {
                    let row = self.infer_select_inner(sel, module_path, scope, false)?;
                    if row.columns.len() != 1 {
                        return Err(vec![Diagnostic::error(
                            format!(
                                "Scalar subquery must return 1 column, got {}",
                                row.columns.len()
                            ),
                            *range,
                        )]);
                    }
                    Ok(ValueType {
                        pg_type: row.columns[0].pg_type.clone(),
                        nullable: true,
                    })
                }
                _ => Err(vec![Diagnostic::error(
                    "Scalar subquery must be a SELECT statement",
                    *range,
                )]),
            },
        }
    }

    fn infer_call_expr(
        &mut self,
        call: &CallExpr,
        module_path: &Path,
        scope: &Scope<'_>,
        has_group_by: bool,
        has_filter: bool,
    ) -> Result<ValueType, Vec<Diagnostic>> {
        if let Some((target_path, target_def)) = self.project.get_fn(module_path, &call.name) {
            if target_def.kind == DefKind::Fn {
                return Err(vec![Diagnostic::error(
                    format!(
                        "'{}' is a table 'fn', not a scalar 'expr', and cannot be called in expression position",
                        target_def.name
                    ),
                    call.range,
                )]);
            }
            if target_def.kind == DefKind::Expr {
                let target_path = target_path.clone();
                let target_def = target_def.clone();
                let sig = self.infer_definition(&target_path, &target_def.name)?;

                if call.args.len() != sig.params.len() {
                    return Err(vec![Diagnostic::error(
                        format!(
                            "Expression '{}' expects {} argument(s), got {}",
                            sig.name,
                            sig.params.len(),
                            call.args.len()
                        ),
                        call.range,
                    )]);
                }

                let mut errors = Vec::new();
                let mut concrete_param_env = HashMap::new();
                for (arg, param) in call.args.iter().zip(sig.params.iter()) {
                    match self.infer_expr(arg, module_path, scope, has_group_by) {
                        Ok(arg_type) => {
                            let is_str_lit = matches!(
                                arg,
                                Expr::Literal {
                                    value: Literal::String(_),
                                    ..
                                }
                            );
                            if !types_compatible(&arg_type.pg_type, &param.type_sql, is_str_lit) {
                                errors.push(Diagnostic::error(
                                    format!(
                                        "Argument for '${}' of '{}' has type '{}', expected '{}'",
                                        param.name,
                                        sig.name,
                                        arg_type.pg_type,
                                        normalize_pg_type(&param.type_sql)
                                    ),
                                    arg.range(),
                                ));
                            }
                            if arg_type.nullable && !param.nullable {
                                errors.push(Diagnostic::error(
                                    format!(
                                        "Nullable argument passed to non-null parameter '${}' of '{}'",
                                        param.name, sig.name
                                    ),
                                    arg.range(),
                                ));
                            }
                            concrete_param_env.insert(
                                param.name.clone(),
                                ValueType {
                                    pg_type: normalize_pg_type(&param.type_sql),
                                    nullable: arg_type.nullable,
                                },
                            );
                        }
                        Err(mut diags) => errors.append(&mut diags),
                    }
                }
                if !errors.is_empty() {
                    return Err(errors);
                }

                // Instantiate the expr body with concrete argument nullability
                if let Some(ref expr_body) = target_def.expr_body {
                    let inst_scope = Scope::new(concrete_param_env, HashMap::new());
                    return self.infer_expr(expr_body, &target_path, &inst_scope, has_group_by);
                }
                return Ok(sig.returns_value.unwrap_or(ValueType {
                    pg_type: "unknown".to_string(),
                    nullable: true,
                }));
            }
        }

        if let Some((ext_path, overloads)) = self.project.get_extern(module_path, &call.name) {
            let ext_path = ext_path.clone();
            let owned_overloads: Vec<_> = overloads.into_iter().cloned().collect();
            let arg_infos =
                self.infer_call_arg_infos(&call.args, module_path, scope, has_group_by)?;
            for oi in &call.order_by {
                self.infer_expr(&oi.expr, module_path, scope, false)?;
            }
            let pos = CallPosition::Scalar {
                has_group_by,
                has_filter,
            };
            let resolved = self
                .project
                .dialect
                .resolve_overload(&call.name, &owned_overloads, &arg_infos, pos)
                .map_err(|msg| vec![Diagnostic::error(msg, call.range)])?;
            let vt = resolved.return_value.clone().unwrap_or(ValueType {
                pg_type: "unknown".to_string(),
                nullable: true,
            });
            self.record_extern_call(module_path, &ext_path, pos, arg_infos, resolved);
            return Ok(vt);
        }

        let arg_infos = self.infer_call_arg_infos(&call.args, module_path, scope, has_group_by)?;
        if let Some(vt) = self
            .project
            .dialect
            .infer_syntax_builtin(&call.name, &arg_infos)
        {
            return Ok(vt);
        }

        Err(vec![self.unknown_function_diagnostic(
            module_path,
            &call.name,
            call.range,
        )])
    }

    fn infer_window_expr(
        &mut self,
        expr: &Expr,
        module_path: &Path,
        scope: &Scope<'_>,
        has_frame: bool,
    ) -> Result<ValueType, Vec<Diagnostic>> {
        let (call, has_filter) = match expr {
            Expr::Call(c) => (c, false),
            Expr::Filter { agg, where_expr, .. } => {
                self.infer_expr(where_expr, module_path, scope, false)?;
                match agg.as_ref() {
                    Expr::Call(c) => (c, true),
                    other => return self.infer_expr(other, module_path, scope, false),
                }
            }
            other => return self.infer_expr(other, module_path, scope, false),
        };

        if let Some((ext_path, overloads)) = self.project.get_extern(module_path, &call.name) {
            let ext_path = ext_path.clone();
            let owned_overloads: Vec<_> = overloads.into_iter().cloned().collect();
            let arg_infos = self.infer_call_arg_infos(&call.args, module_path, scope, false)?;
            for oi in &call.order_by {
                self.infer_expr(&oi.expr, module_path, scope, false)?;
            }
            let pos = CallPosition::Window {
                has_filter,
                has_frame,
            };
            let resolved = self
                .project
                .dialect
                .resolve_overload(&call.name, &owned_overloads, &arg_infos, pos)
                .map_err(|msg| vec![Diagnostic::error(msg, call.range)])?;
            let vt = resolved.return_value.clone().unwrap_or(ValueType {
                pg_type: "unknown".to_string(),
                nullable: true,
            });
            self.record_extern_call(module_path, &ext_path, pos, arg_infos, resolved);
            return Ok(vt);
        }

        Err(vec![self.unknown_function_diagnostic(
            module_path,
            &call.name,
            call.range,
        )])
    }

    fn infer_stmt_cardinality(&self, stmt: &Stmt, module_path: &Path) -> RowCardinality {
        let mut cte_info: HashMap<String, (RowCardinality, Vec<Vec<String>>)> = HashMap::new();
        let table_param_info: HashMap<String, (RowCardinality, Vec<Vec<String>>)> = HashMap::new();
        let mut visited: HashSet<(PathBuf, String)> = HashSet::new();
        self.infer_stmt_card_and_keys(stmt, module_path, &mut cte_info, &table_param_info, &mut visited)
            .0
    }

    fn infer_stmt_card_and_keys(
        &self,
        stmt: &Stmt,
        module_path: &Path,
        cte_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        table_param_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        visited: &mut HashSet<(PathBuf, String)>,
    ) -> (RowCardinality, Vec<Vec<String>>) {
        match stmt {
            Stmt::Select(sel) => {
                let mut local_ctes = cte_info.clone();
                if let Some(w) = &sel.with {
                    for cte in &w.ctes {
                        let info = match &cte.body {
                            CteBody::Stmt(inner) => self.infer_stmt_card_and_keys(
                                inner,
                                module_path,
                                &local_ctes,
                                table_param_info,
                                visited,
                            ),
                            CteBody::Call(call) => self.infer_fn_call_card_and_keys(
                                call,
                                module_path,
                                &local_ctes,
                                table_param_info,
                                visited,
                            ),
                        };
                        local_ctes.insert(cte.name.clone(), info);
                    }
                }

                let limit_num = sel.limit.as_ref().and_then(expr_literal_u64);
                let has_srf = sel.projection.iter().any(|item| match item {
                    SelectItem::Expr { expr, .. } => self.expr_has_srf(expr, module_path),
                    _ => false,
                });
                let has_agg = sel.projection.iter().any(|item| match item {
                    SelectItem::Expr { expr, .. } => self.expr_has_aggregate(expr, module_path),
                    _ => false,
                });

                // Compute output unique keys for downstream callers/joins
                let out_keys = self.infer_select_unique_keys(
                    sel,
                    module_path,
                    &local_ctes,
                    table_param_info,
                    visited,
                );

                if has_srf {
                    return if limit_num.is_some_and(|n| n <= 1) {
                        (RowCardinality::Optional, out_keys)
                    } else {
                        (RowCardinality::Many, Vec::new())
                    };
                }

                if sel.from.is_empty() {
                    let card = if sel.selection.is_none()
                        && sel.having.is_none()
                        && limit_num != Some(0)
                    {
                        RowCardinality::One
                    } else {
                        RowCardinality::Optional
                    };
                    return (card, out_keys);
                }

                if has_agg && sel.group_by.is_empty() {
                    let card = if sel.having.is_none() && limit_num != Some(0) {
                        RowCardinality::One
                    } else {
                        RowCardinality::Optional
                    };
                    return (card, out_keys);
                }

                if limit_num.is_some_and(|n| n <= 1) {
                    return (RowCardinality::Optional, out_keys);
                }

                if sel.from.len() == 1 {
                    let (base_aliases, base_card, base_keys) = self.infer_tf_card_and_keys(
                        &sel.from[0],
                        module_path,
                        &local_ctes,
                        table_param_info,
                        visited,
                    );

                    let mut all_joins_at_most_one = true;
                    let mut all_joins_preserve_one = true;
                    for j in &sel.joins {
                        let (r_aliases, r_card, r_keys) = self.infer_tf_card_and_keys(
                            &j.table,
                            module_path,
                            &local_ctes,
                            table_param_info,
                            visited,
                        );
                        let right_unique = matches!(
                            r_card,
                            RowCardinality::One | RowCardinality::Optional
                        ) || j.on.as_ref().is_some_and(|on_e| {
                            join_on_covers_unique_key(on_e, &r_aliases, &r_keys)
                        });
                        if !right_unique || matches!(j.kind, JoinKind::Right | JoinKind::Full) {
                            all_joins_at_most_one = false;
                            all_joins_preserve_one = false;
                            break;
                        }
                        if j.kind != JoinKind::Left && r_card != RowCardinality::One {
                            all_joins_preserve_one = false;
                        }
                    }

                    if all_joins_at_most_one {
                        if base_card == RowCardinality::One
                            && sel.selection.is_none()
                            && sel.having.is_none()
                            && all_joins_preserve_one
                        {
                            return (RowCardinality::One, out_keys);
                        }
                        if matches!(base_card, RowCardinality::One | RowCardinality::Optional) {
                            return (RowCardinality::Optional, out_keys);
                        }
                        if sel.selection.as_ref().is_some_and(|w| {
                            where_covers_unique_key(w, &base_aliases, &base_keys)
                        }) {
                            return (RowCardinality::Optional, out_keys);
                        }
                    }
                }

                (RowCardinality::Many, out_keys)
            }
            Stmt::Insert(ins) => {
                if ins.returning.is_empty() {
                    return (RowCardinality::Void, Vec::new());
                }
                let mut local_ctes = cte_info.clone();
                if let Some(w) = &ins.with {
                    for cte in &w.ctes {
                        let info = match &cte.body {
                            CteBody::Stmt(inner) => self.infer_stmt_card_and_keys(
                                inner,
                                module_path,
                                &local_ctes,
                                table_param_info,
                                visited,
                            ),
                            CteBody::Call(call) => self.infer_fn_call_card_and_keys(
                                call,
                                module_path,
                                &local_ctes,
                                table_param_info,
                                visited,
                            ),
                        };
                        local_ctes.insert(cte.name.clone(), info);
                    }
                }
                let conflict_may_skip = ins.on_conflict.as_ref().is_some_and(|oc| {
                    matches!(
                        oc.action,
                        ConflictAction::DoNothing
                            | ConflictAction::DoUpdate {
                                selection: Some(_),
                                ..
                            }
                    )
                });
                let card = if !ins.values.is_empty() {
                    if ins.values.len() == 1 {
                        if conflict_may_skip {
                            RowCardinality::Optional
                        } else {
                            RowCardinality::One
                        }
                    } else {
                        RowCardinality::Many
                    }
                } else if let Some(q) = &ins.query {
                    let (q_card, _) = self.infer_stmt_card_and_keys(
                        q,
                        module_path,
                        &local_ctes,
                        table_param_info,
                        visited,
                    );
                    match (q_card, conflict_may_skip) {
                        (RowCardinality::One, false) => RowCardinality::One,
                        (RowCardinality::One, true) | (RowCardinality::Optional, _) => {
                            RowCardinality::Optional
                        }
                        _ => RowCardinality::Many,
                    }
                } else {
                    RowCardinality::Many
                };
                (card, Vec::new())
            }
            Stmt::Update(upd) => {
                if upd.returning.is_empty() {
                    return (RowCardinality::Void, Vec::new());
                }
                if upd.from.is_empty() && upd.joins.is_empty() {
                    let (aliases, _, keys) = self.infer_tf_card_and_keys(
                        &upd.target,
                        module_path,
                        cte_info,
                        table_param_info,
                        visited,
                    );
                    if upd
                        .selection
                        .as_ref()
                        .is_some_and(|w| where_covers_unique_key(w, &aliases, &keys))
                    {
                        return (RowCardinality::Optional, Vec::new());
                    }
                }
                (RowCardinality::Many, Vec::new())
            }
            Stmt::Delete(del) => {
                if del.returning.is_empty() {
                    return (RowCardinality::Void, Vec::new());
                }
                if del.using.is_empty() {
                    let (aliases, _, keys) = self.infer_tf_card_and_keys(
                        &del.target,
                        module_path,
                        cte_info,
                        table_param_info,
                        visited,
                    );
                    if del
                        .selection
                        .as_ref()
                        .is_some_and(|w| where_covers_unique_key(w, &aliases, &keys))
                    {
                        return (RowCardinality::Optional, Vec::new());
                    }
                }
                (RowCardinality::Many, Vec::new())
            }
            Stmt::SetOp(_) => (RowCardinality::Many, Vec::new()),
        }
    }

    fn infer_select_unique_keys(
        &self,
        sel: &SelectStmt,
        module_path: &Path,
        cte_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        table_param_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        visited: &mut HashSet<(PathBuf, String)>,
    ) -> Vec<Vec<String>> {
        // GROUP BY columns form a unique key if all of them are projected cleanly.
        if !sel.group_by.is_empty() {
            let group_cols: Option<Vec<String>> = sel
                .group_by
                .iter()
                .map(|e| match e {
                    Expr::Column { name, .. } => Some(name.clone()),
                    _ => None,
                })
                .collect();
            if let Some(gcols) = group_cols {
                if let Some(mapped) = project_key_columns(&sel.projection, &gcols) {
                    return vec![mapped];
                }
            }
            return Vec::new();
        }

        if sel.from.len() == 1 && sel.joins.is_empty() {
            let (_, _, base_keys) = self.infer_tf_card_and_keys(
                &sel.from[0],
                module_path,
                cte_info,
                table_param_info,
                visited,
            );
            let mut out = Vec::new();
            for key in base_keys {
                if let Some(mapped) = project_key_columns(&sel.projection, &key) {
                    out.push(mapped);
                }
            }
            return out;
        }

        Vec::new()
    }

    fn infer_tf_card_and_keys(
        &self,
        tf: &TableFactor,
        module_path: &Path,
        cte_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        table_param_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        visited: &mut HashSet<(PathBuf, String)>,
    ) -> (Vec<String>, RowCardinality, Vec<Vec<String>>) {
        match tf {
            TableFactor::Table { name, alias, .. } => {
                let mut aliases = Vec::new();
                if let Some(a) = alias {
                    aliases.push(a.name.clone());
                } else {
                    aliases.push(name.clone());
                    let bare = table_default_alias(name);
                    if bare != *name {
                        aliases.push(bare.to_string());
                    }
                }
                if let Some((card, keys)) = cte_info.get(name) {
                    return (aliases, *card, keys.clone());
                }
                let keys = self
                    .project
                    .lookup_table(module_path, name)
                    .map(|l| l.schema().unique_keys.clone())
                    .unwrap_or_default();
                (aliases, RowCardinality::Many, keys)
            }
            TableFactor::FnCall { call, alias, .. } => {
                let aliases = vec![
                    alias
                        .as_ref()
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| call.name.clone()),
                ];
                let (card, keys) = self.infer_fn_call_card_and_keys(
                    call,
                    module_path,
                    cte_info,
                    table_param_info,
                    visited,
                );
                (aliases, card, keys)
            }
            TableFactor::Subquery { stmt, alias, .. } => {
                let aliases = alias.as_ref().map(|a| vec![a.name.clone()]).unwrap_or_default();
                let (card, keys) = self.infer_stmt_card_and_keys(
                    stmt,
                    module_path,
                    cte_info,
                    table_param_info,
                    visited,
                );
                (aliases, card, keys)
            }
            TableFactor::Param { name, alias, .. } => {
                let aliases = vec![
                    alias
                        .as_ref()
                        .map(|a| a.name.clone())
                        .unwrap_or_else(|| name.clone()),
                ];
                let (card, keys) = table_param_info
                    .get(name)
                    .cloned()
                    .unwrap_or((RowCardinality::Many, Vec::new()));
                (aliases, card, keys)
            }
        }
    }

    fn infer_fn_call_card_and_keys(
        &self,
        call: &CallExpr,
        module_path: &Path,
        cte_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        table_param_info: &HashMap<String, (RowCardinality, Vec<Vec<String>>)>,
        visited: &mut HashSet<(PathBuf, String)>,
    ) -> (RowCardinality, Vec<Vec<String>>) {
        let Some((target_path, target_def)) = self.project.get_fn(module_path, &call.name) else {
            return (RowCardinality::Many, Vec::new());
        };
        if target_def.kind != DefKind::Fn {
            return (RowCardinality::Many, Vec::new());
        }
        let key = (target_path.clone(), target_def.name.clone());
        if !visited.insert(key.clone()) {
            return (RowCardinality::Many, Vec::new());
        }

        let mut child_param_info: HashMap<String, (RowCardinality, Vec<Vec<String>>)> =
            HashMap::new();
        for (arg, param) in call.args.iter().zip(target_def.params.iter()) {
            if param.is_table() {
                let info = match arg {
                    Expr::Column { table, name, .. } => {
                        let full = match table {
                            Some(t) => format!("{t}.{name}"),
                            None => name.clone(),
                        };
                        if let Some(ci) = cte_info.get(&full) {
                            ci.clone()
                        } else if let Ok(l) =
                            self.project.lookup_table(module_path, &full)
                        {
                            (RowCardinality::Many, l.schema().unique_keys.clone())
                        } else {
                            (RowCardinality::Many, Vec::new())
                        }
                    }
                    Expr::Param { name, .. } => table_param_info
                        .get(name)
                        .cloned()
                        .unwrap_or((RowCardinality::Many, Vec::new())),
                    Expr::Call(inner_call) => self.infer_fn_call_card_and_keys(
                        inner_call,
                        module_path,
                        cte_info,
                        table_param_info,
                        visited,
                    ),
                    _ => (RowCardinality::Many, Vec::new()),
                };
                child_param_info.insert(param.name.clone(), info);
            }
        }

        let res = if let Some(body) = &target_def.body {
            self.infer_stmt_card_and_keys(
                body,
                &target_path,
                &HashMap::new(),
                &child_param_info,
                visited,
            )
        } else {
            (RowCardinality::Many, Vec::new())
        };
        visited.remove(&key);
        res
    }

    fn expr_has_aggregate(&self, expr: &Expr, module_path: &Path) -> bool {
        match expr {
            Expr::Filter { .. } => true,
            Expr::Over { .. } | Expr::Subquery { .. } | Expr::Exists { .. } => false,
            Expr::Call(c) => {
                if let Some((_, overloads)) = self.project.get_extern(module_path, &c.name) {
                    if overloads.iter().any(|o| o.kind == ExternKind::Agg) {
                        return true;
                    }
                }
                c.args.iter().any(|a| self.expr_has_aggregate(a, module_path))
            }
            Expr::Paren { inner, .. }
            | Expr::Unary { expr: inner, .. }
            | Expr::IsNull { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::Extract { expr: inner, .. } => self.expr_has_aggregate(inner, module_path),
            Expr::Binary { left, right, .. } => {
                self.expr_has_aggregate(left, module_path)
                    || self.expr_has_aggregate(right, module_path)
            }
            Expr::Between {
                expr, low, high, ..
            } => {
                self.expr_has_aggregate(expr, module_path)
                    || self.expr_has_aggregate(low, module_path)
                    || self.expr_has_aggregate(high, module_path)
            }
            Expr::InList { expr, list, .. } => {
                self.expr_has_aggregate(expr, module_path)
                    || list.iter().any(|e| self.expr_has_aggregate(e, module_path))
            }
            Expr::Case {
                operand,
                whens,
                else_expr,
                ..
            } => {
                operand
                    .as_deref()
                    .is_some_and(|e| self.expr_has_aggregate(e, module_path))
                    || whens.iter().any(|(w, t)| {
                        self.expr_has_aggregate(w, module_path)
                            || self.expr_has_aggregate(t, module_path)
                    })
                    || else_expr
                        .as_deref()
                        .is_some_and(|e| self.expr_has_aggregate(e, module_path))
            }
            _ => false,
        }
    }

    fn expr_has_srf(&self, expr: &Expr, module_path: &Path) -> bool {
        match expr {
            Expr::Subquery { .. } | Expr::Exists { .. } => false,
            Expr::Call(c) => {
                if self.project.dialect.is_srf_builtin(&c.name) {
                    return true;
                }
                if let Some((_, overloads)) = self.project.get_extern(module_path, &c.name) {
                    if overloads.iter().any(|o| o.kind == ExternKind::Fn) {
                        return true;
                    }
                }
                c.args.iter().any(|a| self.expr_has_srf(a, module_path))
            }
            Expr::Paren { inner, .. }
            | Expr::Unary { expr: inner, .. }
            | Expr::IsNull { expr: inner, .. }
            | Expr::Cast { expr: inner, .. }
            | Expr::Extract { expr: inner, .. } => self.expr_has_srf(inner, module_path),
            Expr::Binary { left, right, .. } => {
                self.expr_has_srf(left, module_path) || self.expr_has_srf(right, module_path)
            }
            _ => false,
        }
    }
}

fn expr_literal_u64(expr: &Expr) -> Option<u64> {
    match expr {
        Expr::Literal {
            value: Literal::Number(n),
            ..
        } => n.parse::<u64>().ok(),
        Expr::Paren { inner, .. } => expr_literal_u64(inner),
        _ => None,
    }
}

fn project_key_columns(projection: &[SelectItem], key: &[String]) -> Option<Vec<String>> {
    if projection.is_empty()
        || projection
            .iter()
            .any(|p| matches!(p, SelectItem::Star { .. } | SelectItem::QualifiedStar { .. }))
    {
        return Some(key.to_vec());
    }
    let mut mapped = Vec::with_capacity(key.len());
    for k in key {
        let found = projection.iter().find_map(|item| match item {
            SelectItem::Expr {
                expr: Expr::Column { name, .. },
                alias,
                ..
            } if name == k => Some(alias.clone().unwrap_or_else(|| name.clone())),
            _ => None,
        })?;
        mapped.push(found);
    }
    Some(mapped)
}

fn expr_is_row_independent(expr: &Expr) -> bool {
    match expr {
        Expr::Literal { .. }
        | Expr::TypedLiteral { .. }
        | Expr::Interval { .. }
        | Expr::Param { .. }
        | Expr::BindParam { .. } => true,
        Expr::Column { .. } | Expr::Star { .. } => false,
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::IsNull { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => expr_is_row_independent(inner),
        Expr::Binary { left, right, .. } => {
            expr_is_row_independent(left) && expr_is_row_independent(right)
        }
        Expr::Call(c) => c.args.iter().all(expr_is_row_independent),
        _ => false,
    }
}

fn collect_where_eq_cols(expr: &Expr, aliases: &[String], out: &mut HashSet<String>) {
    match expr {
        Expr::Paren { inner, .. } => collect_where_eq_cols(inner, aliases, out),
        Expr::Binary { op, left, right, .. } if op.eq_ignore_ascii_case("and") => {
            collect_where_eq_cols(left, aliases, out);
            collect_where_eq_cols(right, aliases, out);
        }
        Expr::Binary { op, left, right, .. } if op == "=" => {
            let mut try_side = |col_e: &Expr, val_e: &Expr| {
                if let Expr::Column { table, name, .. } = col_e {
                    if expr_is_row_independent(val_e)
                        && (table.is_none()
                            || table
                                .as_deref()
                                .is_some_and(|t| aliases.iter().any(|a| a == t)))
                    {
                        out.insert(name.clone());
                    }
                }
            };
            try_side(left, right);
            try_side(right, left);
        }
        _ => {}
    }
}

fn where_covers_unique_key(expr: &Expr, aliases: &[String], keys: &[Vec<String>]) -> bool {
    if keys.is_empty() {
        return false;
    }
    let mut eq_cols = HashSet::new();
    collect_where_eq_cols(expr, aliases, &mut eq_cols);
    keys.iter()
        .any(|key| !key.is_empty() && key.iter().all(|c| eq_cols.contains(c)))
}

fn expr_references_any_alias(expr: &Expr, aliases: &[String]) -> bool {
    match expr {
        Expr::Column { table, .. } => table
            .as_deref()
            .is_some_and(|t| aliases.iter().any(|a| a == t)),
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::IsNull { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => expr_references_any_alias(inner, aliases),
        Expr::Binary { left, right, .. } => {
            expr_references_any_alias(left, aliases) || expr_references_any_alias(right, aliases)
        }
        Expr::Call(c) => c
            .args
            .iter()
            .any(|a| expr_references_any_alias(a, aliases)),
        _ => false,
    }
}

fn collect_join_eq_cols(expr: &Expr, right_aliases: &[String], out: &mut HashSet<String>) {
    match expr {
        Expr::Paren { inner, .. } => collect_join_eq_cols(inner, right_aliases, out),
        Expr::Binary { op, left, right, .. } if op.eq_ignore_ascii_case("and") => {
            collect_join_eq_cols(left, right_aliases, out);
            collect_join_eq_cols(right, right_aliases, out);
        }
        Expr::Binary { op, left, right, .. } if op == "=" => {
            let mut try_side = |r_e: &Expr, other_e: &Expr| {
                if let Expr::Column {
                    table: Some(t),
                    name,
                    ..
                } = r_e
                {
                    if right_aliases.iter().any(|a| a == t)
                        && !expr_references_any_alias(other_e, right_aliases)
                    {
                        out.insert(name.clone());
                    }
                }
            };
            try_side(left, right);
            try_side(right, left);
        }
        _ => {}
    }
}

fn join_on_covers_unique_key(expr: &Expr, right_aliases: &[String], keys: &[Vec<String>]) -> bool {
    if keys.is_empty() {
        return false;
    }
    let mut eq_cols = HashSet::new();
    collect_join_eq_cols(expr, right_aliases, &mut eq_cols);
    keys.iter()
        .any(|key| !key.is_empty() && key.iter().all(|c| eq_cols.contains(c)))
}

fn stmt_has_dml_cte(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Select(s) => s.with.as_ref().is_some_and(|w| {
            w.ctes.iter().any(|c| {
                matches!(
                    c.body,
                    CteBody::Stmt(ref inner)
                        if matches!(**inner, Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_))
                )
            })
        }),
        Stmt::SetOp(so) => stmt_has_dml_cte(&so.left) || stmt_has_dml_cte(&so.right),
        Stmt::Insert(_) | Stmt::Update(_) | Stmt::Delete(_) => true,
    }
}

fn expr_calls_any_fn(expr: &Expr, names: &HashSet<String>) -> bool {
    match expr {
        Expr::Call(c) => {
            names.contains(&c.name.to_ascii_lowercase())
                || c.args.iter().any(|a| expr_calls_any_fn(a, names))
                || c.order_by
                    .iter()
                    .any(|oi| expr_calls_any_fn(&oi.expr, names))
        }
        Expr::Paren { inner, .. }
        | Expr::Unary { expr: inner, .. }
        | Expr::IsNull { expr: inner, .. }
        | Expr::Cast { expr: inner, .. }
        | Expr::Extract { expr: inner, .. } => expr_calls_any_fn(inner, names),
        Expr::Binary { left, right, .. } => {
            expr_calls_any_fn(left, names) || expr_calls_any_fn(right, names)
        }
        Expr::Between {
            expr, low, high, ..
        } => {
            expr_calls_any_fn(expr, names)
                || expr_calls_any_fn(low, names)
                || expr_calls_any_fn(high, names)
        }
        Expr::InList { expr, list, .. } => {
            expr_calls_any_fn(expr, names) || list.iter().any(|e| expr_calls_any_fn(e, names))
        }
        Expr::Case {
            operand,
            whens,
            else_expr,
            ..
        } => {
            operand.as_deref().is_some_and(|e| expr_calls_any_fn(e, names))
                || whens
                    .iter()
                    .any(|(w, t)| expr_calls_any_fn(w, names) || expr_calls_any_fn(t, names))
                || else_expr
                    .as_deref()
                    .is_some_and(|e| expr_calls_any_fn(e, names))
        }
        Expr::Filter {
            agg, where_expr, ..
        } => expr_calls_any_fn(agg, names) || expr_calls_any_fn(where_expr, names),
        Expr::Over {
            expr,
            partition_by,
            order_by,
            ..
        } => {
            expr_calls_any_fn(expr, names)
                || partition_by.iter().any(|e| expr_calls_any_fn(e, names))
                || order_by.iter().any(|o| expr_calls_any_fn(&o.expr, names))
        }
        Expr::Exists { stmt, .. } | Expr::Subquery { stmt, .. } => stmt_calls_any_fn(stmt, names),
        _ => false,
    }
}

fn stmt_calls_any_fn(stmt: &Stmt, names: &HashSet<String>) -> bool {
    if names.is_empty() {
        return false;
    }
    match stmt {
        Stmt::Select(s) => {
            s.with.as_ref().is_some_and(|w| {
                w.ctes.iter().any(|c| match &c.body {
                    CteBody::Stmt(inner) => stmt_calls_any_fn(inner, names),
                    CteBody::Call(call) => {
                        names.contains(&call.name.to_ascii_lowercase())
                            || call.args.iter().any(|a| expr_calls_any_fn(a, names))
                    }
                })
            }) || s.projection.iter().any(|item| match item {
                SelectItem::Expr { expr, .. } => expr_calls_any_fn(expr, names),
                _ => false,
            }) || s.from.iter().any(|tf| match tf {
                TableFactor::FnCall { call, .. } => {
                    names.contains(&call.name.to_ascii_lowercase())
                        || call.args.iter().any(|a| expr_calls_any_fn(a, names))
                }
                TableFactor::Subquery { stmt, .. } => stmt_calls_any_fn(stmt, names),
                _ => false,
            }) || s.selection.as_ref().is_some_and(|e| expr_calls_any_fn(e, names))
                || s.having.as_ref().is_some_and(|e| expr_calls_any_fn(e, names))
        }
        Stmt::SetOp(so) => stmt_calls_any_fn(&so.left, names) || stmt_calls_any_fn(&so.right, names),
        _ => false,
    }
}

fn default_output_name(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Column { name, .. } => Some(name.clone()),
        Expr::Call(c) => Some(c.name.to_ascii_lowercase()),
        Expr::Over { expr, .. } => default_output_name(expr),
        Expr::Extract { .. } => Some("extract".to_string()),
        Expr::Paren { inner, .. } => default_output_name(inner),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_pg_type;

    #[test]
    fn normalize_pg_type_arrays_and_modifiers() {
        assert_eq!(normalize_pg_type("varchar(255)"), "text");
        assert_eq!(normalize_pg_type("varchar(255)[]"), "text[]");
        assert_eq!(normalize_pg_type("character varying(255)[]"), "text[]");
        assert_eq!(normalize_pg_type("numeric(10, 2)[]"), "numeric[]");
        assert_eq!(normalize_pg_type("int4[]"), "integer[]");
        assert_eq!(normalize_pg_type("INT8[][]"), "bigint[][]");
        assert_eq!(normalize_pg_type("text []"), "text[]");
        assert_eq!(normalize_pg_type("double precision[]"), "double precision[]");
        assert_eq!(normalize_pg_type("vector(1536)"), "vector");
        assert_eq!(normalize_pg_type("vector(1536)[]"), "vector[]");
        assert_eq!(normalize_pg_type("geometry(Point, 4326)"), "geometry");
        assert_eq!(normalize_pg_type("timestamp(6) with time zone"), "timestamptz");
        assert_eq!(normalize_pg_type("timestamp(6) with time zone[]"), "timestamptz[]");
        assert_eq!(normalize_pg_type("bigserial"), "bigint");
        assert_eq!(normalize_pg_type("serial"), "integer");
        assert_eq!(normalize_pg_type("smallserial"), "smallint");
    }
}
