use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use rowan::TextRange;

use crate::ast::{
    CallExpr, CteBody, DefKind, Definition, DeleteStmt, Expr, InsertStmt, JoinKind, Literal, Param,
    SelectItem, SelectStmt, SetOpStmt, Stmt, TableFactor, UpdateStmt, WithClause,
};
use crate::diagnostic::Diagnostic;
use crate::resolver::{ResolvedProject, is_postgres_srf};

pub fn normalize_pg_type(raw: &str) -> String {
    let cleaned = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    // Peel off trailing array brackets (`[]`, `[][]`, ` []`) before stripping modifiers
    let mut without_arrays = cleaned.as_str();
    let mut array_dims = 0usize;
    while let Some(before_close) = without_arrays.strip_suffix(']') {
        let Some(before_open) = before_close.trim_end().strip_suffix('[') else {
            break;
        };
        without_arrays = before_open.trim_end();
        array_dims += 1;
    }

    // Strip parenthesized type modifiers while preserving trailing qualifiers
    // (e.g. `varchar(255)` -> `varchar`, `timestamp(6) with time zone` -> `timestamp with time zone`)
    let base = match without_arrays.find('(') {
        Some(open) => {
            let prefix = without_arrays[..open].trim();
            match without_arrays[open + 1..].find(')') {
                Some(rel_close) => {
                    let suffix = without_arrays[open + 1 + rel_close + 1..].trim();
                    if suffix.is_empty() {
                        prefix.to_string()
                    } else {
                        format!("{prefix} {suffix}")
                    }
                }
                None => prefix.to_string(),
            }
        }
        None => without_arrays.to_string(),
    };

    let mapped = match base.as_str() {
        "int8" | "bigint" => "bigint",
        "int4" | "int" | "integer" => "integer",
        "int2" | "smallint" => "smallint",
        "decimal" | "numeric" => "numeric",
        "float8" | "double precision" | "double" | "float" => "double precision",
        "float4" | "real" => "real",
        "text" | "varchar" | "character varying" | "char" | "character" => "text",
        "bool" | "boolean" => "boolean",
        "date" => "date",
        "timestamptz" | "timestamp with time zone" => "timestamptz",
        "timestamp" | "timestamp without time zone" => "timestamp",
        "time" | "time without time zone" => "time",
        "timetz" | "time with time zone" => "timetz",
        "interval" => "interval",
        "uuid" => "uuid",
        "json" => "json",
        "jsonb" => "jsonb",
        "bytea" => "bytea",
        other => other,
    };

    if array_dims == 0 {
        mapped.to_string()
    } else {
        let mut out = String::with_capacity(mapped.len() + array_dims * 2);
        out.push_str(mapped);
        for _ in 0..array_dims {
            out.push_str("[]");
        }
        out
    }
}

fn numeric_rank(pg_type: &str) -> Option<u8> {
    match pg_type {
        "smallint" => Some(1),
        "integer" => Some(2),
        "bigint" => Some(3),
        "numeric" => Some(4),
        "real" => Some(5),
        "double precision" => Some(6),
        _ => None,
    }
}

fn is_string_literal_coercible(pg_type: &str) -> bool {
    matches!(
        pg_type,
        "date"
            | "time"
            | "timetz"
            | "timestamp"
            | "timestamptz"
            | "interval"
            | "uuid"
            | "json"
            | "jsonb"
            | "numeric"
            | "bigint"
            | "integer"
            | "smallint"
            | "boolean"
            | "bytea"
    )
}

fn types_compatible(actual: &str, expected: &str, is_string_literal: bool) -> bool {
    let a = normalize_pg_type(actual);
    let e = normalize_pg_type(expected);
    if a == e || a == "unknown" || e == "unknown" {
        return true;
    }
    if is_string_literal && is_string_literal_coercible(&e) {
        return true;
    }
    if let (Some(ra), Some(re)) = (numeric_rank(&a), numeric_rank(&e)) {
        return ra <= re;
    }
    if a == "date" && matches!(e.as_str(), "timestamp" | "timestamptz") {
        return true;
    }
    if a == "timestamp" && e == "timestamptz" {
        return true;
    }
    false
}

fn promote_numeric(a: &str, b: &str) -> String {
    let na = normalize_pg_type(a);
    let nb = normalize_pg_type(b);
    if na == nb {
        return na;
    }
    if let (Some(ra), Some(rb)) = (numeric_rank(&na), numeric_rank(&nb)) {
        return if ra >= rb { na } else { nb };
    }
    if na == "unknown" {
        return nb;
    }
    if nb == "unknown" {
        return na;
    }
    na
}

fn common_type(types: &[String]) -> String {
    let concrete: Vec<String> = types
        .iter()
        .map(|t| normalize_pg_type(t))
        .filter(|t| t != "unknown")
        .collect();
    if concrete.is_empty() {
        return "unknown".to_string();
    }
    let mut acc = concrete[0].clone();
    for t in &concrete[1..] {
        acc = promote_numeric(&acc, t);
    }
    acc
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

#[derive(Debug, Clone)]
pub struct Signature {
    pub kind: DefKind,
    pub name: String,
    pub params: Vec<Param>,
    pub returns: Option<RowType>,
    pub returns_value: Option<ValueType>,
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
            (Some(row), _) => row.format(),
            (None, Some(vt)) => vt.format(),
            (None, None) => "void".to_string(),
        };
        format!("{}({}) → {}", self.name, params, ret)
    }
}

#[derive(Clone)]
struct Scope<'a> {
    params: HashMap<String, ValueType>,
    table_params: HashMap<String, RowType>,
    ctes: HashMap<String, RowType>,
    relations: Vec<(String, RowType)>,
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
        let orig = match source {
            TableFactor::Table { name, alias: Some(_), .. } => Some(name.as_str()),
            TableFactor::FnCall { call, alias: Some(_), .. } => Some(call.name.as_str()),
            _ => None,
        };
        if let Some(orig_name) = orig {
            if orig_name != resolved_alias {
                self.aliased_sources
                    .insert(orig_name.to_string(), resolved_alias.to_string());
            }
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
        self.relations
            .iter()
            .find(|(a, _)| a == alias)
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
}

impl<'a> TypeChecker<'a> {
    pub fn new(project: &'a ResolvedProject) -> Self {
        Self {
            project,
            cache: HashMap::new(),
            in_progress: HashSet::new(),
        }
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

    fn schema_table_row(&self, name: &str, range: TextRange) -> Result<RowType, Diagnostic> {
        let tbl = self
            .project
            .schema
            .tables
            .get(name)
            .ok_or_else(|| Diagnostic::error(format!("Unknown table '{name}'"), range))?;
        Ok(RowType::new(
            tbl.columns
                .iter()
                .map(|c| ColumnType {
                    name: c.name.clone(),
                    pg_type: normalize_pg_type(&c.type_sql),
                    nullable: c.nullable,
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
                let rest_from = if spec.open {
                    vec![p.name.clone()]
                } else {
                    Vec::new()
                };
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
            });
        }

        let stmt = def.body.as_ref().ok_or_else(|| {
            vec![Diagnostic::error(
                format!("Missing body in {} '{}'", def.kind.as_str(), def.name),
                def.range,
            )]
        })?;

        let returns = match stmt {
            Stmt::Select(sel) => Some(self.infer_select(sel, module_path, &scope)?),
            Stmt::SetOp(set_op) => Some(self.infer_set_op(set_op, module_path, &scope)?),
            Stmt::Update(upd) => self.infer_update(upd, module_path, &scope)?,
            Stmt::Delete(del) => self.infer_delete(del, module_path, &scope)?,
            Stmt::Insert(ins) => self.infer_insert(ins, module_path, &scope)?,
        };

        Ok(Signature {
            kind: def.kind,
            name: def.name.clone(),
            params: def.params.clone(),
            returns,
            returns_value: None,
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
                        rest_from: if spec.open {
                            vec![p.name.clone()]
                        } else {
                            Vec::new()
                        },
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
                    self.schema_table_row(name, *range).map_err(|d| vec![d])
                }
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

        if is_postgres_srf(&call.name) {
            return Ok((
                call.name.clone(),
                RowType::new(vec![ColumnType {
                    name: call.name.clone(),
                    pg_type: "unknown".to_string(),
                    nullable: false,
                }]),
            ));
        }

        Err(vec![Diagnostic::error(
            format!("Unknown function '{}'", call.name),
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
                    .unwrap_or_else(|| name.clone());
                let row = if let Some(cte_row) = scope.get_cte(name) {
                    cte_row.clone()
                } else {
                    self.schema_table_row(name, *range).map_err(|d| vec![d])?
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
        let left_row = match set_op.left.as_ref() {
            Stmt::Select(s) => self.infer_select(s, module_path, parent)?,
            Stmt::SetOp(so) => self.infer_set_op(so, module_path, parent)?,
            _ => {
                return Err(vec![Diagnostic::error(
                    "Set operation branch must be a SELECT query",
                    set_op.range,
                )]);
            }
        };
        let right_row = match set_op.right.as_ref() {
            Stmt::Select(s) => self.infer_select(s, module_path, parent)?,
            Stmt::SetOp(so) => self.infer_set_op(so, module_path, parent)?,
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
                            let cname = alias
                                .clone()
                                .unwrap_or_else(|| default_output_name(expr));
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
            Ok(pair) => block_scope.relations.push(pair),
            Err(mut diags) => errors.append(&mut diags),
        }
        for src in &upd.from {
            match self.infer_source(src, module_path, &block_scope) {
                Ok(pair) => block_scope.relations.push(pair),
                Err(mut diags) => errors.append(&mut diags),
            }
        }
        for join in &upd.joins {
            match self.infer_source(&join.table, module_path, &block_scope) {
                Ok(pair) => block_scope.relations.push(pair),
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
            Ok(pair) => block_scope.relations.push(pair),
            Err(mut diags) => errors.append(&mut diags),
        }
        for src in &del.using {
            match self.infer_source(src, module_path, &block_scope) {
                Ok(pair) => block_scope.relations.push(pair),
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

        match self.infer_source(&ins.target, module_path, &block_scope) {
            Ok(pair) => block_scope.relations.push(pair),
            Err(mut diags) => errors.append(&mut diags),
        }
        if let Some(ref q) = ins.query {
            if let Stmt::Select(sel) = q.as_ref() {
                if let Err(mut diags) = self.infer_select(sel, module_path, &block_scope) {
                    errors.append(&mut diags);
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
                            let cname = alias
                                .clone()
                                .unwrap_or_else(|| default_output_name(expr));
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
                        self.infer_select(sel, module_path, scope)?;
                    }
                    Stmt::SetOp(so) => {
                        self.infer_set_op(so, module_path, scope)?;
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
                    let row = self.infer_select(sel, module_path, scope)?;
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

        let lower = call.name.to_ascii_lowercase();
        match lower.as_str() {
            "count" => {
                for arg in &call.args {
                    if !matches!(arg, Expr::Star { .. }) {
                        self.infer_expr(arg, module_path, scope, false)?;
                    }
                }
                Ok(ValueType {
                    pg_type: "bigint".to_string(),
                    nullable: false,
                })
            }
            "sum" | "avg" | "min" | "max" => {
                let inner = match call.args.first() {
                    Some(arg) => self.infer_expr(arg, module_path, scope, false)?,
                    None => ValueType {
                        pg_type: "unknown".to_string(),
                        nullable: true,
                    },
                };
                let nullable = inner.nullable || !has_group_by || has_filter;
                let pg_type = match lower.as_str() {
                    "sum" => match inner.pg_type.as_str() {
                        "smallint" | "integer" => "bigint".to_string(),
                        "bigint" => "numeric".to_string(),
                        _ => inner.pg_type,
                    },
                    "avg" => match inner.pg_type.as_str() {
                        "smallint" | "integer" | "bigint" | "numeric" => "numeric".to_string(),
                        _ => "double precision".to_string(),
                    },
                    _ => inner.pg_type,
                };
                Ok(ValueType { pg_type, nullable })
            }
            "coalesce" => {
                let mut arg_types = Vec::new();
                for arg in &call.args {
                    arg_types.push(self.infer_expr(arg, module_path, scope, has_group_by)?);
                }
                let nullable = if arg_types.is_empty() {
                    true
                } else {
                    arg_types.iter().all(|t| t.nullable)
                };
                let pg_type = common_type(
                    &arg_types
                        .iter()
                        .map(|t| t.pg_type.clone())
                        .collect::<Vec<_>>(),
                );
                Ok(ValueType { pg_type, nullable })
            }
            "now" | "clock_timestamp" | "statement_timestamp" | "transaction_timestamp" => {
                Ok(ValueType {
                    pg_type: "timestamptz".to_string(),
                    nullable: false,
                })
            }
            "date_trunc" => {
                let mut arg_types = Vec::new();
                for arg in &call.args {
                    arg_types.push(self.infer_expr(arg, module_path, scope, has_group_by)?);
                }
                let nullable = arg_types.iter().any(|t| t.nullable);
                let res_type = match arg_types.get(1).map(|t| t.pg_type.as_str()) {
                    Some("timestamp") => "timestamp".to_string(),
                    Some("interval") => "interval".to_string(),
                    _ => "timestamptz".to_string(),
                };
                Ok(ValueType {
                    pg_type: res_type,
                    nullable,
                })
            }
            "random" => Ok(ValueType {
                pg_type: "double precision".to_string(),
                nullable: false,
            }),
            "lower" | "upper" | "trim" | "btrim" | "ltrim" | "rtrim" | "concat" | "substring" => {
                let mut nullable = false;
                for arg in &call.args {
                    nullable |= self
                        .infer_expr(arg, module_path, scope, has_group_by)?
                        .nullable;
                }
                Ok(ValueType {
                    pg_type: "text".to_string(),
                    nullable,
                })
            }
            "length" | "char_length" => {
                let mut nullable = false;
                for arg in &call.args {
                    nullable |= self
                        .infer_expr(arg, module_path, scope, has_group_by)?
                        .nullable;
                }
                Ok(ValueType {
                    pg_type: "integer".to_string(),
                    nullable,
                })
            }
            _ => {
                let mut nullable = false;
                for arg in &call.args {
                    nullable |= self
                        .infer_expr(arg, module_path, scope, has_group_by)?
                        .nullable;
                }
                Ok(ValueType {
                    pg_type: "unknown".to_string(),
                    nullable,
                })
            }
        }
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

        let lower = call.name.to_ascii_lowercase();
        match lower.as_str() {
            "row_number" | "rank" | "dense_rank" => Ok(ValueType {
                pg_type: "bigint".to_string(),
                nullable: false,
            }),
            "ntile" => {
                for a in &call.args {
                    self.infer_expr(a, module_path, scope, false)?;
                }
                Ok(ValueType {
                    pg_type: "integer".to_string(),
                    nullable: false,
                })
            }
            "percent_rank" | "cume_dist" => Ok(ValueType {
                pg_type: "double precision".to_string(),
                nullable: false,
            }),
            "lag" | "lead" => {
                let first = match call.args.first() {
                    Some(a) => self.infer_expr(a, module_path, scope, false)?,
                    None => ValueType {
                        pg_type: "unknown".to_string(),
                        nullable: true,
                    },
                };
                if let Some(offset_arg) = call.args.get(1) {
                    self.infer_expr(offset_arg, module_path, scope, false)?;
                }
                let nullable = if let Some(default_arg) = call.args.get(2) {
                    let dt = self.infer_expr(default_arg, module_path, scope, false)?;
                    first.nullable || dt.nullable
                } else {
                    true
                };
                Ok(ValueType {
                    pg_type: first.pg_type,
                    nullable,
                })
            }
            "first_value" | "last_value" => {
                let first = match call.args.first() {
                    Some(a) => self.infer_expr(a, module_path, scope, false)?,
                    None => ValueType {
                        pg_type: "unknown".to_string(),
                        nullable: true,
                    },
                };
                Ok(ValueType {
                    pg_type: first.pg_type,
                    nullable: first.nullable || has_frame,
                })
            }
            "nth_value" => {
                let first = match call.args.first() {
                    Some(a) => self.infer_expr(a, module_path, scope, false)?,
                    None => ValueType {
                        pg_type: "unknown".to_string(),
                        nullable: true,
                    },
                };
                if let Some(n_arg) = call.args.get(1) {
                    self.infer_expr(n_arg, module_path, scope, false)?;
                }
                Ok(ValueType {
                    pg_type: first.pg_type,
                    nullable: true,
                })
            }
            "count" => {
                for a in &call.args {
                    if !matches!(a, Expr::Star { .. }) {
                        self.infer_expr(a, module_path, scope, false)?;
                    }
                }
                Ok(ValueType {
                    pg_type: "bigint".to_string(),
                    nullable: false,
                })
            }
            "sum" | "avg" | "min" | "max" => {
                let inner = match call.args.first() {
                    Some(a) => self.infer_expr(a, module_path, scope, false)?,
                    None => ValueType {
                        pg_type: "unknown".to_string(),
                        nullable: true,
                    },
                };
                let nullable = inner.nullable || has_filter || has_frame;
                let pg_type = match lower.as_str() {
                    "sum" => match inner.pg_type.as_str() {
                        "smallint" | "integer" => "bigint".to_string(),
                        "bigint" => "numeric".to_string(),
                        _ => inner.pg_type,
                    },
                    "avg" => match inner.pg_type.as_str() {
                        "smallint" | "integer" | "bigint" | "numeric" => "numeric".to_string(),
                        _ => "double precision".to_string(),
                    },
                    _ => inner.pg_type,
                };
                Ok(ValueType { pg_type, nullable })
            }
            _ => self.infer_call_expr(call, module_path, scope, false, has_filter),
        }
    }
}

fn default_output_name(expr: &Expr) -> String {
    match expr {
        Expr::Column { name, .. } => name.clone(),
        Expr::Call(c) => c.name.to_ascii_lowercase(),
        Expr::Over { expr, .. } => default_output_name(expr),
        Expr::Extract { .. } => "extract".to_string(),
        Expr::Paren { inner, .. } => default_output_name(inner),
        _ => "?column?".to_string(),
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
    }
}
