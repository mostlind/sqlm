use std::path::PathBuf;

use rowan::{NodeOrToken, TextRange};

use crate::diagnostic::Diagnostic;
use crate::dialect::{
    Dialect, ExternDecl, ExternKind, ExternParam, ExternReturn, ExternTableCol, ExternTypeDecl,
    ReturnNullability, TypeExpr, TypeParam, TypeParamConstraint, Volatility,
};
use crate::syntax::{SyntaxKind, SyntaxNode, SyntaxToken};

#[derive(Debug, Clone)]
pub struct RequiresTableDecl {
    pub name: String,
    pub name_range: TextRange,
    pub columns: Vec<TableParamCol>,
    pub doc: Option<String>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct Module {
    pub path: PathBuf,
    pub source: String,
    pub imports: Vec<ImportStmt>,
    pub reexports: Vec<ImportStmt>,
    pub definitions: Vec<Definition>,
    pub externs: Vec<ExternDecl>,
    pub extern_types: Vec<ExternTypeDecl>,
    pub requires_tables: Vec<RequiresTableDecl>,
}

impl Module {
    pub fn get_def(&self, name: &str) -> Option<&Definition> {
        self.definitions.iter().find(|d| d.name == name)
    }
}

#[derive(Debug, Clone)]
pub struct ImportStmt {
    pub items: Vec<ImportItem>,
    pub source: String,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct ImportItem {
    pub name: String,
    pub alias: Option<String>,
    pub range: TextRange,
}

impl ImportItem {
    pub fn local_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefKind {
    Fn,
    Expr,
    Query,
    Mut,
}

impl DefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DefKind::Fn => "fn",
            DefKind::Expr => "expr",
            DefKind::Query => "query",
            DefKind::Mut => "mut",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableParamCol {
    pub name: String,
    pub type_sql: String,
    pub nullable: bool,
    pub range: TextRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableParamSpec {
    pub required_columns: Vec<TableParamCol>,
    pub open: bool,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub type_sql: String,
    pub nullable: bool,
    pub table_spec: Option<TableParamSpec>,
    pub range: TextRange,
}

impl Param {
    pub fn is_table(&self) -> bool {
        self.table_spec.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct Definition {
    pub kind: DefKind,
    pub exported: bool,
    pub single_row: bool,
    pub name: String,
    pub params: Vec<Param>,
    pub body: Option<Stmt>,
    pub expr_body: Option<Expr>,
    pub doc: Option<String>,
    pub range: TextRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetOpKind {
    Union,
    Intersect,
    Except,
}

impl SetOpKind {
    pub fn as_sql(self) -> &'static str {
        match self {
            SetOpKind::Union => "UNION",
            SetOpKind::Intersect => "INTERSECT",
            SetOpKind::Except => "EXCEPT",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SetOpStmt {
    pub op: SetOpKind,
    pub all: bool,
    pub left: Box<Stmt>,
    pub right: Box<Stmt>,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
    pub lock_clause: Option<String>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Select(SelectStmt),
    SetOp(SetOpStmt),
    Update(UpdateStmt),
    Delete(DeleteStmt),
    Insert(InsertStmt),
}

#[derive(Debug, Clone)]
pub struct WithClause {
    pub recursive: bool,
    pub ctes: Vec<Cte>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct Cte {
    pub name: String,
    pub materialized: Option<bool>,
    pub body: CteBody,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub enum CteBody {
    Stmt(Box<Stmt>),
    Call(CallExpr),
}

#[derive(Debug, Clone)]
pub struct SelectStmt {
    pub with: Option<WithClause>,
    pub distinct: bool,
    pub distinct_on: Vec<Expr>,
    pub projection: Vec<SelectItem>,
    pub from: Vec<TableFactor>,
    pub joins: Vec<JoinClause>,
    pub selection: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<OrderItem>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
    pub lock_clause: Option<String>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub enum SelectItem {
    Star {
        range: TextRange,
    },
    QualifiedStar {
        table: String,
        range: TextRange,
    },
    Expr {
        expr: Expr,
        alias: Option<String>,
        range: TextRange,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinKind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

#[derive(Debug, Clone)]
pub struct JoinClause {
    pub kind: JoinKind,
    pub table: TableFactor,
    pub on: Option<Expr>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct TableAlias {
    pub name: String,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone)]
pub enum TableFactor {
    Table {
        name: String,
        alias: Option<TableAlias>,
        range: TextRange,
    },
    FnCall {
        call: CallExpr,
        alias: Option<TableAlias>,
        range: TextRange,
    },
    Subquery {
        stmt: Box<Stmt>,
        alias: Option<TableAlias>,
        range: TextRange,
    },
    Param {
        name: String,
        alias: Option<TableAlias>,
        range: TextRange,
    },
}

#[derive(Debug, Clone)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: Option<bool>,
    pub nulls_first: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct UpdateStmt {
    pub with: Option<WithClause>,
    pub target: TableFactor,
    pub assignments: Vec<(String, Expr)>,
    pub from: Vec<TableFactor>,
    pub joins: Vec<JoinClause>,
    pub selection: Option<Expr>,
    pub returning: Vec<SelectItem>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct DeleteStmt {
    pub with: Option<WithClause>,
    pub target: TableFactor,
    pub using: Vec<TableFactor>,
    pub selection: Option<Expr>,
    pub returning: Vec<SelectItem>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub enum ConflictTarget {
    Columns {
        columns: Vec<String>,
        where_clause: Option<Expr>,
    },
    Constraint(String),
}

#[derive(Debug, Clone)]
pub enum ConflictAction {
    DoNothing,
    DoUpdate {
        assignments: Vec<(String, Expr)>,
        selection: Option<Expr>,
    },
}

#[derive(Debug, Clone)]
pub struct OnConflictClause {
    pub target: Option<ConflictTarget>,
    pub action: ConflictAction,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct InsertStmt {
    pub with: Option<WithClause>,
    pub target: TableFactor,
    pub columns: Vec<String>,
    pub values: Vec<Vec<Expr>>,
    pub query: Option<Box<Stmt>>,
    pub on_conflict: Option<OnConflictClause>,
    pub returning: Vec<SelectItem>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub struct CallExpr {
    pub name: String,
    pub raw_name: String,
    pub distinct: bool,
    pub args: Vec<Expr>,
    pub order_by: Vec<OrderItem>,
    pub range: TextRange,
}

#[derive(Debug, Clone)]
pub enum Literal {
    Number(String),
    String(String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Literal {
        value: Literal,
        range: TextRange,
    },
    TypedLiteral {
        type_sql: String,
        value: String,
        range: TextRange,
    },
    Interval {
        value: String,
        range: TextRange,
    },
    Param {
        name: String,
        range: TextRange,
    },
    BindParam {
        index: usize,
        range: TextRange,
    },
    Column {
        table: Option<String>,
        name: String,
        range: TextRange,
    },
    Star {
        range: TextRange,
    },
    Paren {
        inner: Box<Expr>,
        range: TextRange,
    },
    Unary {
        op: String,
        expr: Box<Expr>,
        range: TextRange,
    },
    Binary {
        left: Box<Expr>,
        op: String,
        right: Box<Expr>,
        range: TextRange,
    },
    IsNull {
        expr: Box<Expr>,
        negated: bool,
        target: String,
        range: TextRange,
    },
    InList {
        expr: Box<Expr>,
        negated: bool,
        list: Vec<Expr>,
        range: TextRange,
    },
    Between {
        expr: Box<Expr>,
        negated: bool,
        low: Box<Expr>,
        high: Box<Expr>,
        range: TextRange,
    },
    Exists {
        stmt: Box<Stmt>,
        range: TextRange,
    },
    Extract {
        field: String,
        expr: Box<Expr>,
        range: TextRange,
    },
    Cast {
        expr: Box<Expr>,
        type_sql: String,
        range: TextRange,
    },
    Call(CallExpr),
    Filter {
        agg: Box<Expr>,
        where_expr: Box<Expr>,
        range: TextRange,
    },
    Over {
        expr: Box<Expr>,
        partition_by: Vec<Expr>,
        order_by: Vec<OrderItem>,
        frame: Option<String>,
        range: TextRange,
    },
    Case {
        operand: Option<Box<Expr>>,
        whens: Vec<(Expr, Expr)>,
        else_expr: Option<Box<Expr>>,
        range: TextRange,
    },
    Subquery {
        stmt: Box<Stmt>,
        range: TextRange,
    },
}

impl Expr {
    pub fn range(&self) -> TextRange {
        match self {
            Expr::Literal { range, .. }
            | Expr::TypedLiteral { range, .. }
            | Expr::Interval { range, .. }
            | Expr::Param { range, .. }
            | Expr::BindParam { range, .. }
            | Expr::Column { range, .. }
            | Expr::Star { range }
            | Expr::Paren { range, .. }
            | Expr::Unary { range, .. }
            | Expr::Binary { range, .. }
            | Expr::IsNull { range, .. }
            | Expr::InList { range, .. }
            | Expr::Between { range, .. }
            | Expr::Exists { range, .. }
            | Expr::Extract { range, .. }
            | Expr::Cast { range, .. }
            | Expr::Filter { range, .. }
            | Expr::Over { range, .. }
            | Expr::Case { range, .. }
            | Expr::Subquery { range, .. } => *range,
            Expr::Call(c) => c.range,
        }
    }
}

// =============================================================================
// Lowering from rowan SyntaxNode -> typed AST
// =============================================================================

pub fn lower_module(
    root: &SyntaxNode,
    path: PathBuf,
    source: String,
) -> (Module, Vec<Diagnostic>) {
    let mut errors = Vec::new();
    let mut imports = Vec::new();
    let mut reexports = Vec::new();
    let mut definitions = Vec::new();
    let mut externs = Vec::new();
    let mut extern_types = Vec::new();
    let mut requires_tables = Vec::new();
    let dialect = Dialect::builtin_pg();

    for child in root.children() {
        match child.kind() {
            SyntaxKind::IMPORT_STMT => {
                if let Some((imp, is_export)) = lower_import(&child) {
                    if is_export {
                        reexports.push(imp);
                    } else {
                        imports.push(imp);
                    }
                }
            }
            SyntaxKind::DEF_ITEM => {
                if let Some(def) = lower_def(&child, &mut errors) {
                    definitions.push(def);
                }
            }
            SyntaxKind::EXTERN_ITEM => {
                if let Some(ext) = lower_extern(&child, &dialect, &mut errors) {
                    externs.push(ext);
                }
            }
            SyntaxKind::EXTERN_TYPE_ITEM => {
                if let Some(et) = lower_extern_type(&child) {
                    extern_types.push(et);
                }
            }
            SyntaxKind::REQUIRES_TABLE_ITEM => {
                if let Some(req) = lower_requires_table(&child) {
                    requires_tables.push(req);
                }
            }
            _ => {}
        }
    }

    (
        Module {
            path,
            source,
            imports,
            reexports,
            definitions,
            externs,
            extern_types,
            requires_tables,
        },
        errors,
    )
}

fn non_trivia_tokens(node: &SyntaxNode) -> Vec<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| match el {
            NodeOrToken::Token(t) if !t.kind().is_trivia() => Some(t),
            _ => None,
        })
        .collect()
}

pub fn unquote_string(raw: &str) -> String {
    if raw.len() >= 2 && raw.starts_with('\'') && raw.ends_with('\'') {
        raw[1..raw.len() - 1].replace("''", "'")
    } else if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        raw[1..raw.len() - 1].replace("\"\"", "\"")
    } else {
        raw.to_string()
    }
}

/// Fold an identifier token using Postgres rules: double-quoted identifiers
/// preserve exact case (unescaping `""`), while unquoted identifiers fold to
/// ASCII lowercase.
pub fn ident_text(tok: &SyntaxToken) -> String {
    if tok.kind() == SyntaxKind::QUOTED_IDENT {
        unquote_string(tok.text())
    } else {
        tok.text().to_ascii_lowercase()
    }
}

/// Format an identifier for emitted SQL, adding double quotes when it cannot be
/// written safely as a simple lowercase Postgres identifier (e.g. mixed case or
/// special characters originating from a quoted identifier).
pub fn sql_ident(name: &str) -> String {
    let is_simple_lower = !name.is_empty()
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if is_simple_lower {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

/// Format a possibly schema-qualified identifier (`schema.table`) for emitted SQL,
/// quoting each segment individually only when needed.
pub fn sql_qualified_ident(name: &str) -> String {
    if name.contains('.') {
        name.split('.').map(sql_ident).collect::<Vec<_>>().join(".")
    } else {
        sql_ident(name)
    }
}

/// Default unqualified relation alias for a table reference (`stripe.charges` -> `charges`).
pub fn table_default_alias(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Extract a possibly schema-qualified table name (`schema.table` or `table`) and its
/// span from a `TABLE_REF` CST node.
pub fn table_ref_name_and_range(node: &SyntaxNode) -> Option<(String, TextRange)> {
    let toks = non_trivia_tokens(node);
    let first = toks.first()?;
    if toks.get(1).is_some_and(|t| t.kind() == SyntaxKind::DOT) {
        let second = toks.get(2)?;
        Some((
            format!("{}.{}", ident_text(first), ident_text(second)),
            TextRange::new(first.text_range().start(), second.text_range().end()),
        ))
    } else {
        Some((ident_text(first), first.text_range()))
    }
}

fn lower_import(node: &SyntaxNode) -> Option<(ImportStmt, bool)> {
    let mut items = Vec::new();
    for child in node.children() {
        if child.kind() == SyntaxKind::IMPORT_ITEM {
            let toks = non_trivia_tokens(&child);
            let name = toks.first().map(ident_text)?;
            let alias = if toks.len() >= 3 && toks[1].kind() == SyntaxKind::AS_KW {
                Some(ident_text(&toks[2]))
            } else {
                None
            };
            items.push(ImportItem {
                name,
                alias,
                range: child.text_range(),
            });
        }
    }
    let toks = non_trivia_tokens(node);
    let is_export = toks.iter().any(|t| t.kind() == SyntaxKind::EXPORT_KW);
    let source = toks
        .into_iter()
        .find(|t| t.kind() == SyntaxKind::STRING)
        .map(|t| unquote_string(t.text()))?;

    Some((
        ImportStmt {
            items,
            source,
            range: node.text_range(),
        },
        is_export,
    ))
}

fn lower_requires_table(node: &SyntaxNode) -> Option<RequiresTableDecl> {
    let toks = non_trivia_tokens(node);
    // requires table [<schema>.]<name> { ... }
    let (name, name_range) = match (toks.get(2), toks.get(3), toks.get(4)) {
        (Some(s), Some(dot), Some(t)) if dot.kind() == SyntaxKind::DOT => (
            format!("{}.{}", ident_text(s), ident_text(t)),
            TextRange::new(s.text_range().start(), t.text_range().end()),
        ),
        (Some(t), _, _) => (ident_text(t), t.text_range()),
        _ => return None,
    };

    let mut columns = Vec::new();
    for col_node in node.children() {
        if col_node.kind() != SyntaxKind::TABLE_TYPE_COL {
            continue;
        }
        let ctoks = non_trivia_tokens(&col_node);
        let Some(col_name) = ctoks.first().map(ident_text) else {
            continue;
        };
        let col_type = col_node
            .children()
            .find(|c| c.kind() == SyntaxKind::TYPE_REF)
            .map(|c| c.text().to_string().trim().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let nullable = ctoks.iter().any(|t| t.kind() == SyntaxKind::QUESTION);
        columns.push(TableParamCol {
            name: col_name,
            type_sql: col_type,
            nullable,
            range: col_node.text_range(),
        });
    }

    Some(RequiresTableDecl {
        name,
        name_range,
        columns,
        doc: extract_leading_doc(node),
        range: node.text_range(),
    })
}

fn lower_extern_type(node: &SyntaxNode) -> Option<ExternTypeDecl> {
    let toks = non_trivia_tokens(node);
    let mut idx = 0;
    let mut exported = false;
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::EXPORT_KW) {
        exported = true;
        idx += 1;
    }
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::EXTERN_KW) {
        idx += 1;
    }
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::TYPE_KW) {
        idx += 1;
    }
    let name = toks.get(idx).map(ident_text)?;
    Some(ExternTypeDecl {
        name,
        exported,
        doc: extract_leading_doc(node),
        range: node.text_range(),
    })
}

fn lower_extern(
    node: &SyntaxNode,
    dialect: &Dialect,
    errors: &mut Vec<Diagnostic>,
) -> Option<ExternDecl> {
    let toks = non_trivia_tokens(node);
    let mut idx = 0;
    let mut exported = false;
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::EXPORT_KW) {
        exported = true;
        idx += 1;
    }
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::EXTERN_KW) {
        idx += 1;
    }

    let mut strict = false;
    let mut volatility = Volatility::Immutable;
    while let Some(tok) = toks.get(idx) {
        match tok.kind() {
            SyntaxKind::STRICT_KW => strict = true,
            SyntaxKind::IMMUTABLE_KW => volatility = Volatility::Immutable,
            SyntaxKind::STABLE_KW => volatility = Volatility::Stable,
            SyntaxKind::VOLATILE_KW => volatility = Volatility::Volatile,
            _ => break,
        }
        idx += 1;
    }

    let kind = match toks.get(idx).map(|t| t.kind()) {
        Some(SyntaxKind::EXPR_KW) => ExternKind::Expr,
        Some(SyntaxKind::AGG_KW) => ExternKind::Agg,
        Some(SyntaxKind::WINDOW_KW) => ExternKind::Window,
        Some(SyntaxKind::FN_KW) => ExternKind::Fn,
        _ => return None,
    };
    idx += 1;

    let name = toks.get(idx).map(ident_text)?;

    // Type parameters
    let mut type_params = Vec::new();
    if let Some(tp_list) = node
        .children()
        .find(|c| c.kind() == SyntaxKind::TYPE_PARAM_LIST)
    {
        for tp_node in tp_list.children() {
            if tp_node.kind() != SyntaxKind::TYPE_PARAM {
                continue;
            }
            let tp_toks = non_trivia_tokens(&tp_node);
            let Some(tp_name_tok) = tp_toks.first() else {
                continue;
            };
            // Preserve type variable name casing (e.g. `T`, `C`)
            let tp_name = tp_name_tok.text().to_string();
            let constraint = if tp_toks.len() >= 3 && tp_toks[1].kind() == SyntaxKind::COLON {
                match tp_toks[2].text().to_ascii_lowercase().as_str() {
                    "nonarray" => TypeParamConstraint::NonArray,
                    "compatible" => TypeParamConstraint::Compatible,
                    other => {
                        errors.push(Diagnostic::error(
                            format!(
                                "Unknown type parameter constraint '{other}' (supported: nonarray, compatible)"
                            ),
                            tp_toks[2].text_range(),
                        ));
                        TypeParamConstraint::Any
                    }
                }
            } else {
                TypeParamConstraint::Any
            };
            type_params.push(TypeParam {
                name: tp_name,
                constraint,
            });
        }
    }

    // Parameters
    let mut params = Vec::new();
    if let Some(param_list) = node.children().find(|c| c.kind() == SyntaxKind::PARAM_LIST) {
        let param_nodes: Vec<SyntaxNode> = param_list
            .children()
            .filter(|c| c.kind() == SyntaxKind::PARAM_DEF)
            .collect();
        let last_idx = param_nodes.len().saturating_sub(1);
        for (pi, pnode) in param_nodes.iter().enumerate() {
            let ptoks = non_trivia_tokens(pnode);
            let variadic = ptoks.iter().any(|t| t.kind() == SyntaxKind::DOT_DOT_DOT);
            if variadic && pi != last_idx {
                errors.push(Diagnostic::error(
                    "Variadic parameter '...' must be the last parameter",
                    pnode.text_range(),
                ));
            }
            let Some(raw_name) = ptoks
                .iter()
                .find(|t| t.kind() == SyntaxKind::PARAM)
                .map(|t| t.text())
            else {
                continue;
            };
            let param_name = raw_name.trim_start_matches('$').to_string();
            let raw_ty = pnode
                .children()
                .find(|c| c.kind() == SyntaxKind::TYPE_REF)
                .map(|c| c.text().to_string().trim().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let ty = TypeExpr::parse(&raw_ty, &type_params, dialect);
            params.push(ExternParam {
                name: param_name,
                ty,
                variadic,
                range: pnode.text_range(),
            });
        }
    }

    // Return type
    let ret_node = node
        .children()
        .find(|c| c.kind() == SyntaxKind::EXTERN_RETURN)?;
    let returns = if let Some(tbl_node) = ret_node
        .children()
        .find(|c| c.kind() == SyntaxKind::TABLE_TYPE_REF)
    {
        if kind != ExternKind::Fn {
            errors.push(Diagnostic::error(
                format!(
                    "'returns table {{ ... }}' is only valid on 'extern fn', not 'extern {}'",
                    kind.as_str()
                ),
                ret_node.text_range(),
            ));
        }
        let mut cols = Vec::new();
        for col_node in tbl_node.children() {
            if col_node.kind() != SyntaxKind::TABLE_TYPE_COL {
                continue;
            }
            let ctoks = non_trivia_tokens(&col_node);
            let Some(col_name) = ctoks.first().map(ident_text) else {
                continue;
            };
            let raw_ty = col_node
                .children()
                .find(|c| c.kind() == SyntaxKind::TYPE_REF)
                .map(|c| c.text().to_string().trim().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let ty = TypeExpr::parse(&raw_ty, &type_params, dialect);
            let nullable = ctoks.iter().any(|t| t.kind() == SyntaxKind::QUESTION);
            cols.push(ExternTableCol {
                name: col_name,
                ty,
                nullable,
                range: col_node.text_range(),
            });
        }
        ExternReturn::Table(cols)
    } else {
        let rtoks = non_trivia_tokens(&ret_node);
        let nullability = if rtoks.iter().any(|t| t.kind() == SyntaxKind::BANG) {
            ReturnNullability::NonNull
        } else if rtoks.iter().any(|t| t.kind() == SyntaxKind::QUESTION) {
            ReturnNullability::Nullable
        } else {
            ReturnNullability::Default
        };
        let raw_ty = ret_node
            .children()
            .find(|c| c.kind() == SyntaxKind::TYPE_REF)
            .map(|c| c.text().to_string().trim().to_string())
            .unwrap_or_else(|| "unknown".to_string());
        let ty = TypeExpr::parse(&raw_ty, &type_params, dialect);
        if kind == ExternKind::Fn {
            errors.push(Diagnostic::error(
                format!("'extern fn {name}' must return 'table {{ ... }}'"),
                ret_node.text_range(),
            ));
        }
        ExternReturn::Scalar { ty, nullability }
    };

    Some(ExternDecl {
        name,
        kind,
        exported,
        strict,
        volatility,
        type_params,
        params,
        returns,
        doc: extract_leading_doc(node),
        range: node.text_range(),
    })
}

fn lower_def(node: &SyntaxNode, errors: &mut Vec<Diagnostic>) -> Option<Definition> {
    let toks = non_trivia_tokens(node);
    let mut idx = 0;
    let mut exported = false;
    if toks.get(idx).is_some_and(|t| t.kind() == SyntaxKind::EXPORT_KW) {
        exported = true;
        idx += 1;
    }
    let kind = match toks.get(idx).map(|t| t.kind()) {
        Some(SyntaxKind::FN_KW) => DefKind::Fn,
        Some(SyntaxKind::EXPR_KW) => DefKind::Expr,
        Some(SyntaxKind::QUERY_KW) => DefKind::Query,
        Some(SyntaxKind::MUT_KW) => DefKind::Mut,
        _ => return None,
    };
    idx += 1;
    let mut single_row = false;
    if matches!(kind, DefKind::Query | DefKind::Mut)
        && toks
            .get(idx)
            .is_some_and(|t| t.text().eq_ignore_ascii_case("one"))
        && toks.get(idx + 1).is_some_and(|t| t.kind().is_soft_ident())
    {
        single_row = true;
        idx += 1;
    }
    let name = toks.get(idx).map(ident_text)?;

    let mut params = Vec::new();
    let mut body = None;
    let mut expr_body = None;

    for child in node.children() {
        match child.kind() {
            SyntaxKind::PARAM_LIST => {
                for pnode in child.children() {
                    if pnode.kind() == SyntaxKind::PARAM_DEF {
                        if let Some(p) = lower_param(&pnode) {
                            params.push(p);
                        }
                    }
                }
            }
            SyntaxKind::SELECT_STMT
            | SyntaxKind::SET_OP_STMT
            | SyntaxKind::UPDATE_STMT
            | SyntaxKind::DELETE_STMT
            | SyntaxKind::INSERT_STMT => {
                body = lower_stmt(&child);
            }
            _ if kind == DefKind::Expr && expr_body.is_none() => {
                expr_body = lower_expr(&child);
            }
            _ => {}
        }
    }

    // Table parameters are only valid on `fn` definitions (entry points compile to Postgres bind params)
    if kind != DefKind::Fn {
        for p in &params {
            if p.is_table() {
                errors.push(Diagnostic::error(
                    format!(
                        "Table parameter '${}' is only valid on 'fn' definitions (not '{}')",
                        p.name,
                        kind.as_str()
                    ),
                    p.range,
                ));
            }
        }
    }

    // Enforce read-only vs DML rules
    if let Some(ref stmt) = body {
        match (kind, stmt) {
            (DefKind::Fn | DefKind::Query, Stmt::Update(_) | Stmt::Delete(_) | Stmt::Insert(_)) => {
                errors.push(Diagnostic::error(
                    format!("{} '{}' must be a read-only SELECT query", kind.as_str(), name),
                    node.text_range(),
                ));
            }
            (DefKind::Fn, Stmt::Select(sel)) => {
                if let Some(ref with_c) = sel.with {
                    for cte in &with_c.ctes {
                        if matches!(
                            cte.body,
                            CteBody::Stmt(ref s)
                                if matches!(**s, Stmt::Update(_) | Stmt::Delete(_) | Stmt::Insert(_))
                        ) {
                            errors.push(Diagnostic::error(
                                format!("fn '{}' cannot contain data-modifying CTE '{}'", name, cte.name),
                                cte.range,
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    // Reject explicit `AS NOT MATERIALIZED` on data-modifying CTEs
    if let Some(ref stmt) = body {
        validate_dml_ctes(stmt, errors);
    }

    Some(Definition {
        kind,
        exported,
        single_row,
        name,
        params,
        body,
        expr_body,
        doc: extract_leading_doc(node),
        range: node.text_range(),
    })
}

fn validate_dml_ctes(stmt: &Stmt, errors: &mut Vec<Diagnostic>) {
    if let Stmt::SetOp(so) = stmt {
        validate_dml_ctes(&so.left, errors);
        validate_dml_ctes(&so.right, errors);
        return;
    }
    let with_opt = match stmt {
        Stmt::Select(s) => s.with.as_ref(),
        Stmt::Update(u) => u.with.as_ref(),
        Stmt::Delete(d) => d.with.as_ref(),
        Stmt::Insert(i) => i.with.as_ref(),
        Stmt::SetOp(_) => unreachable!(),
    };
    if let Some(w) = with_opt {
        for cte in &w.ctes {
            if let CteBody::Stmt(ref inner) = cte.body {
                if matches!(**inner, Stmt::Update(_) | Stmt::Delete(_) | Stmt::Insert(_))
                    && cte.materialized == Some(false)
                {
                    errors.push(Diagnostic::error(
                        format!(
                            "Data-modifying CTE '{}' cannot be marked NOT MATERIALIZED (Postgres always materializes data-modifying CTEs)",
                            cte.name
                        ),
                        cte.range,
                    ));
                }
                validate_dml_ctes(inner, errors);
            }
        }
    }
}

fn extract_leading_doc(node: &SyntaxNode) -> Option<String> {
    let mut comment_chunks: Vec<String> = Vec::new();
    let mut prev = node.prev_sibling_or_token();

    while let Some(el) = prev {
        match el {
            NodeOrToken::Token(ref tok) if tok.kind() == SyntaxKind::WHITESPACE => {
                // A blank line (2+ newlines) separates detached comments from the definition
                let newlines = tok.text().bytes().filter(|&b| b == b'\n').count();
                if newlines >= 2 {
                    break;
                }
            }
            NodeOrToken::Token(ref tok) if tok.kind() == SyntaxKind::COMMENT => {
                let text = tok.text();
                if let Some(rest) = text.strip_prefix("--") {
                    let line = rest.strip_prefix(' ').unwrap_or(rest).trim_end();
                    comment_chunks.push(line.to_string());
                } else if let Some(rest) = text.strip_prefix("/*").and_then(|s| s.strip_suffix("*/")) {
                    let cleaned: Vec<String> = rest
                        .lines()
                        .map(|l| {
                            let t = l.trim();
                            let t = t.strip_prefix('*').unwrap_or(t);
                            t.strip_prefix(' ').unwrap_or(t).trim_end().to_string()
                        })
                        .collect();
                    let joined = cleaned.join("\n").trim().to_string();
                    if !joined.is_empty() {
                        comment_chunks.push(joined);
                    }
                }
            }
            _ => break,
        }
        prev = el.prev_sibling_or_token();
    }

    if comment_chunks.is_empty() {
        return None;
    }
    comment_chunks.reverse();
    let doc = comment_chunks.join("\n").trim().to_string();
    if doc.is_empty() { None } else { Some(doc) }
}

fn lower_param(node: &SyntaxNode) -> Option<Param> {
    let toks = non_trivia_tokens(node);
    let raw_name = toks.iter().find(|t| t.kind() == SyntaxKind::PARAM)?.text();
    let name = raw_name.trim_start_matches('$').to_string();

    if let Some(tbl_node) = node.children().find(|c| c.kind() == SyntaxKind::TABLE_TYPE_REF) {
        let tbl_toks = non_trivia_tokens(&tbl_node);
        let has_brace = tbl_toks.iter().any(|t| t.kind() == SyntaxKind::L_BRACE);
        let has_dot_dot = tbl_toks.iter().any(|t| t.kind() == SyntaxKind::DOT_DOT);
        let open = !has_brace || has_dot_dot;

        let mut required_columns = Vec::new();
        for col_node in tbl_node.children() {
            if col_node.kind() != SyntaxKind::TABLE_TYPE_COL {
                continue;
            }
            let ctoks = non_trivia_tokens(&col_node);
            let col_name = match ctoks.first() {
                Some(t) => ident_text(t),
                None => continue,
            };
            let col_type = col_node
                .children()
                .find(|c| c.kind() == SyntaxKind::TYPE_REF)
                .map(|c| c.text().to_string().trim().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let nullable = ctoks.iter().any(|t| t.kind() == SyntaxKind::QUESTION);
            required_columns.push(TableParamCol {
                name: col_name,
                type_sql: col_type,
                nullable,
                range: col_node.text_range(),
            });
        }

        return Some(Param {
            name,
            type_sql: "table".to_string(),
            nullable: false,
            table_spec: Some(TableParamSpec {
                required_columns,
                open,
            }),
            range: node.text_range(),
        });
    }

    let nullable = toks.iter().any(|t| t.kind() == SyntaxKind::QUESTION);
    let type_sql = node
        .children()
        .find(|c| c.kind() == SyntaxKind::TYPE_REF)
        .map(|c| c.text().to_string().trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    Some(Param {
        name,
        type_sql,
        nullable,
        table_spec: None,
        range: node.text_range(),
    })
}

pub fn lower_stmt(node: &SyntaxNode) -> Option<Stmt> {
    match node.kind() {
        SyntaxKind::SELECT_STMT => Some(Stmt::Select(lower_select(node))),
        SyntaxKind::SET_OP_STMT => Some(Stmt::SetOp(lower_set_op(node)?)),
        SyntaxKind::UPDATE_STMT => Some(Stmt::Update(lower_update(node)?)),
        SyntaxKind::DELETE_STMT => Some(Stmt::Delete(lower_delete(node)?)),
        SyntaxKind::INSERT_STMT => Some(Stmt::Insert(lower_insert(node)?)),
        _ => None,
    }
}

fn lower_set_op(node: &SyntaxNode) -> Option<SetOpStmt> {
    let toks = non_trivia_tokens(node);
    let op = if toks.iter().any(|t| t.kind() == SyntaxKind::INTERSECT_KW) {
        SetOpKind::Intersect
    } else if toks.iter().any(|t| t.kind() == SyntaxKind::EXCEPT_KW) {
        SetOpKind::Except
    } else {
        SetOpKind::Union
    };
    let all = toks.iter().any(|t| t.kind() == SyntaxKind::ALL_KW);

    let mut stmts = Vec::new();
    let mut order_by = Vec::new();
    let mut limit = None;
    let mut offset = None;
    let mut lock_clause = None;

    for child in node.children() {
        match child.kind() {
            SyntaxKind::SELECT_STMT | SyntaxKind::SET_OP_STMT => {
                if let Some(s) = lower_stmt(&child) {
                    stmts.push(s);
                }
            }
            SyntaxKind::ORDER_BY_CLAUSE => {
                for item in child.children() {
                    if item.kind() == SyntaxKind::ORDER_ITEM {
                        if let Some(oi) = lower_order_item(&item) {
                            order_by.push(oi);
                        }
                    }
                }
            }
            SyntaxKind::LIMIT_CLAUSE => {
                limit = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::OFFSET_CLAUSE => {
                offset = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::LOCK_CLAUSE => {
                let mut words = Vec::new();
                let mut after_of = false;
                for raw in child.text().to_string().split_whitespace() {
                    let lower = raw.to_ascii_lowercase();
                    if matches!(
                        lower.as_str(),
                        "for" | "update" | "no" | "key" | "share" | "of" | "nowait" | "skip" | "locked"
                    ) {
                        after_of = lower == "of";
                        words.push(raw.to_ascii_uppercase());
                    } else if after_of {
                        words.push(raw.to_string());
                    } else {
                        words.push(raw.to_string());
                    }
                }
                let text = words.join(" ");
                if !text.is_empty() {
                    lock_clause = Some(text);
                }
            }
            _ => {}
        }
    }

    if stmts.len() < 2 {
        return None;
    }
    let right = stmts.pop().unwrap();
    let left = stmts.pop().unwrap();
    Some(SetOpStmt {
        op,
        all,
        left: Box::new(left),
        right: Box::new(right),
        order_by,
        limit,
        offset,
        lock_clause,
        range: node.text_range(),
    })
}

fn lower_with(node: &SyntaxNode) -> WithClause {
    let toks = non_trivia_tokens(node);
    let recursive = toks.iter().any(|t| t.kind() == SyntaxKind::RECURSIVE_KW);
    let mut ctes = Vec::new();
    for child in node.children() {
        if child.kind() == SyntaxKind::CTE {
            if let Some(cte) = lower_cte(&child) {
                ctes.push(cte);
            }
        }
    }
    WithClause {
        recursive,
        ctes,
        range: node.text_range(),
    }
}

fn lower_cte(node: &SyntaxNode) -> Option<Cte> {
    let toks = non_trivia_tokens(node);
    let name = toks.first().map(ident_text)?;
    let has_not = toks.iter().any(|t| t.kind() == SyntaxKind::NOT_KW);
    let has_mat = toks.iter().any(|t| t.kind() == SyntaxKind::MATERIALIZED_KW);
    let materialized = if has_mat { Some(!has_not) } else { None };

    let body = node.children().find_map(|c| match c.kind() {
        SyntaxKind::CALL_EXPR => lower_call(&c).map(CteBody::Call),
        SyntaxKind::SELECT_STMT
        | SyntaxKind::UPDATE_STMT
        | SyntaxKind::DELETE_STMT
        | SyntaxKind::INSERT_STMT => lower_stmt(&c).map(|s| CteBody::Stmt(Box::new(s))),
        _ => None,
    })?;

    Some(Cte {
        name,
        materialized,
        body,
        range: node.text_range(),
    })
}

fn lower_select(node: &SyntaxNode) -> SelectStmt {
    let mut with = None;
    let mut distinct = false;
    let mut distinct_on = Vec::new();
    let mut projection = Vec::new();
    let mut from = Vec::new();
    let mut joins = Vec::new();
    let mut selection = None;
    let mut group_by = Vec::new();
    let mut having = None;
    let mut order_by = Vec::new();
    let mut limit = None;
    let mut offset = None;
    let mut lock_clause = None;

    for child in node.children() {
        match child.kind() {
            SyntaxKind::WITH_CLAUSE => with = Some(lower_with(&child)),
            SyntaxKind::SELECT_CLAUSE => {
                distinct = non_trivia_tokens(&child)
                    .iter()
                    .any(|t| t.kind() == SyntaxKind::DISTINCT_KW);
                for item in child.children() {
                    if item.kind() == SyntaxKind::DISTINCT_ON_CLAUSE {
                        for e in item.children().filter_map(|c| lower_expr(&c)) {
                            distinct_on.push(e);
                        }
                    } else if item.kind() == SyntaxKind::SELECT_ITEM {
                        if let Some(si) = lower_select_item(&item) {
                            projection.push(si);
                        }
                    }
                }
            }
            SyntaxKind::FROM_CLAUSE => {
                for src in child.children() {
                    if let Some(tf) = lower_table_factor(&src) {
                        from.push(tf);
                    }
                }
            }
            SyntaxKind::JOIN_CLAUSE => {
                if let Some(j) = lower_join(&child) {
                    joins.push(j);
                }
            }
            SyntaxKind::WHERE_CLAUSE => {
                selection = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::GROUP_BY_CLAUSE => {
                for expr_node in child.children() {
                    if let Some(e) = lower_expr(&expr_node) {
                        group_by.push(e);
                    }
                }
            }
            SyntaxKind::HAVING_CLAUSE => {
                having = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::ORDER_BY_CLAUSE => {
                for item in child.children() {
                    if item.kind() == SyntaxKind::ORDER_ITEM {
                        if let Some(oi) = lower_order_item(&item) {
                            order_by.push(oi);
                        }
                    }
                }
            }
            SyntaxKind::LIMIT_CLAUSE => {
                limit = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::OFFSET_CLAUSE => {
                offset = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::LOCK_CLAUSE => {
                let mut words = Vec::new();
                let mut after_of = false;
                for raw in child.text().to_string().split_whitespace() {
                    let lower = raw.to_ascii_lowercase();
                    if matches!(
                        lower.as_str(),
                        "for" | "update" | "no" | "key" | "share" | "of" | "nowait" | "skip" | "locked"
                    ) {
                        after_of = lower == "of";
                        words.push(raw.to_ascii_uppercase());
                    } else if after_of {
                        words.push(raw.to_string());
                    } else {
                        words.push(raw.to_string());
                    }
                }
                let text = words.join(" ");
                if !text.is_empty() {
                    lock_clause = Some(text);
                }
            }
            _ => {}
        }
    }

    if projection.is_empty() && !from.is_empty() {
        // From-first without explicit SELECT implies SELECT *
        projection.push(SelectItem::Star {
            range: node.text_range(),
        });
    }

    SelectStmt {
        with,
        distinct,
        distinct_on,
        projection,
        from,
        joins,
        selection,
        group_by,
        having,
        order_by,
        limit,
        offset,
        lock_clause,
        range: node.text_range(),
    }
}

fn lower_select_item(node: &SyntaxNode) -> Option<SelectItem> {
    for child in node.children() {
        if child.kind() == SyntaxKind::STAR_EXPR {
            return Some(SelectItem::Star {
                range: node.text_range(),
            });
        }
        if child.kind() == SyntaxKind::QUALIFIED_STAR_EXPR {
            let idents: Vec<String> = non_trivia_tokens(&child)
                .into_iter()
                .filter(|t| t.kind() != SyntaxKind::DOT && t.kind() != SyntaxKind::STAR)
                .map(|t| ident_text(&t))
                .collect();
            let table = match idents.as_slice() {
                [t] => t.clone(),
                [s, t] => format!("{s}.{t}"),
                _ => return None,
            };
            return Some(SelectItem::QualifiedStar {
                table,
                range: node.text_range(),
            });
        }
    }

    let expr = node.children().find_map(|c| lower_expr(&c))?;
    let toks = non_trivia_tokens(node);
    let alias = toks
        .iter()
        .rev()
        .find(|t| t.kind().is_soft_ident())
        .map(ident_text);

    Some(SelectItem::Expr {
        expr,
        alias,
        range: node.text_range(),
    })
}

fn lower_table_alias(node: &SyntaxNode) -> Option<TableAlias> {
    let toks = non_trivia_tokens(node);
    let mut idents = toks
        .into_iter()
        .filter(|t| t.kind() != SyntaxKind::AS_KW && t.kind().is_soft_ident())
        .map(|t| ident_text(&t));
    let name = idents.next()?;
    let columns: Vec<String> = idents.collect();
    Some(TableAlias { name, columns })
}

fn lower_table_factor(node: &SyntaxNode) -> Option<TableFactor> {
    let alias = node
        .children()
        .find(|c| c.kind() == SyntaxKind::TABLE_ALIAS)
        .and_then(|c| lower_table_alias(&c));

    match node.kind() {
        SyntaxKind::TABLE_REF => {
            let (name, _) = table_ref_name_and_range(node)?;
            Some(TableFactor::Table {
                name,
                alias,
                range: node.text_range(),
            })
        }
        SyntaxKind::FN_CALL_TABLE => {
            let call = node
                .children()
                .find(|c| c.kind() == SyntaxKind::CALL_EXPR)
                .and_then(|c| lower_call(&c))?;
            Some(TableFactor::FnCall {
                call,
                alias,
                range: node.text_range(),
            })
        }
        SyntaxKind::SUBQUERY_TABLE => {
            let stmt = node.children().find_map(|c| lower_stmt(&c))?;
            Some(TableFactor::Subquery {
                stmt: Box::new(stmt),
                alias,
                range: node.text_range(),
            })
        }
        SyntaxKind::PARAM_TABLE => {
            let raw_name = non_trivia_tokens(node)
                .into_iter()
                .find(|t| t.kind() == SyntaxKind::PARAM)?
                .text()
                .to_string();
            let name = raw_name.trim_start_matches('$').to_string();
            Some(TableFactor::Param {
                name,
                alias,
                range: node.text_range(),
            })
        }
        _ => None,
    }
}

fn lower_join(node: &SyntaxNode) -> Option<JoinClause> {
    let toks = non_trivia_tokens(node);
    let kind = if toks.iter().any(|t| t.kind() == SyntaxKind::LEFT_KW) {
        JoinKind::Left
    } else if toks.iter().any(|t| t.kind() == SyntaxKind::RIGHT_KW) {
        JoinKind::Right
    } else if toks.iter().any(|t| t.kind() == SyntaxKind::FULL_KW) {
        JoinKind::Full
    } else if toks.iter().any(|t| t.kind() == SyntaxKind::CROSS_KW) {
        JoinKind::Cross
    } else {
        JoinKind::Inner
    };

    let mut table = None;
    let mut on = None;
    for child in node.children() {
        if table.is_none() {
            if let Some(tf) = lower_table_factor(&child) {
                table = Some(tf);
                continue;
            }
        }
        if on.is_none() {
            if let Some(e) = lower_expr(&child) {
                on = Some(e);
            }
        }
    }

    Some(JoinClause {
        kind,
        table: table?,
        on,
        range: node.text_range(),
    })
}

fn lower_order_item(node: &SyntaxNode) -> Option<OrderItem> {
    let expr = node.children().find_map(|c| lower_expr(&c))?;
    let toks = non_trivia_tokens(node);
    let desc = if toks.iter().any(|t| t.kind() == SyntaxKind::DESC_KW) {
        Some(true)
    } else if toks.iter().any(|t| t.kind() == SyntaxKind::ASC_KW) {
        Some(false)
    } else {
        None
    };
    let nulls_first = if toks.iter().any(|t| t.kind() == SyntaxKind::FIRST_KW) {
        Some(true)
    } else if toks.iter().any(|t| t.kind() == SyntaxKind::LAST_KW) {
        Some(false)
    } else {
        None
    };
    Some(OrderItem {
        expr,
        desc,
        nulls_first,
    })
}

fn lower_update(node: &SyntaxNode) -> Option<UpdateStmt> {
    let mut with = None;
    let mut target = None;
    let mut assignments = Vec::new();
    let mut from = Vec::new();
    let mut joins = Vec::new();
    let mut selection = None;
    let mut returning = Vec::new();

    for child in node.children() {
        match child.kind() {
            SyntaxKind::WITH_CLAUSE => with = Some(lower_with(&child)),
            SyntaxKind::TABLE_REF | SyntaxKind::FN_CALL_TABLE | SyntaxKind::SUBQUERY_TABLE => {
                if target.is_none() {
                    target = lower_table_factor(&child);
                }
            }
            SyntaxKind::SET_ITEM => {
                let col = non_trivia_tokens(&child).first().map(ident_text);
                let val = child.children().find_map(|c| lower_expr(&c));
                if let (Some(c), Some(v)) = (col, val) {
                    assignments.push((c, v));
                }
            }
            SyntaxKind::FROM_CLAUSE => {
                for src in child.children() {
                    if let Some(tf) = lower_table_factor(&src) {
                        from.push(tf);
                    }
                }
            }
            SyntaxKind::JOIN_CLAUSE => {
                if let Some(j) = lower_join(&child) {
                    joins.push(j);
                }
            }
            SyntaxKind::WHERE_CLAUSE => {
                selection = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::RETURNING_CLAUSE => {
                for item in child.children() {
                    if item.kind() == SyntaxKind::SELECT_ITEM {
                        if let Some(si) = lower_select_item(&item) {
                            returning.push(si);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Some(UpdateStmt {
        with,
        target: target?,
        assignments,
        from,
        joins,
        selection,
        returning,
        range: node.text_range(),
    })
}

fn lower_delete(node: &SyntaxNode) -> Option<DeleteStmt> {
    let mut with = None;
    let mut target = None;
    let mut using = Vec::new();
    let mut selection = None;
    let mut returning = Vec::new();

    for child in node.children() {
        match child.kind() {
            SyntaxKind::WITH_CLAUSE => with = Some(lower_with(&child)),
            SyntaxKind::TABLE_REF | SyntaxKind::FN_CALL_TABLE | SyntaxKind::SUBQUERY_TABLE => {
                if target.is_none() {
                    target = lower_table_factor(&child);
                } else if let Some(tf) = lower_table_factor(&child) {
                    using.push(tf);
                }
            }
            SyntaxKind::WHERE_CLAUSE => {
                selection = child.children().find_map(|c| lower_expr(&c));
            }
            SyntaxKind::RETURNING_CLAUSE => {
                for item in child.children() {
                    if item.kind() == SyntaxKind::SELECT_ITEM {
                        if let Some(si) = lower_select_item(&item) {
                            returning.push(si);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Some(DeleteStmt {
        with,
        target: target?,
        using,
        selection,
        returning,
        range: node.text_range(),
    })
}

fn lower_on_conflict(node: &SyntaxNode) -> OnConflictClause {
    let mut target = None;
    let mut action = ConflictAction::DoNothing;

    for child in node.children() {
        match child.kind() {
            SyntaxKind::CONFLICT_TARGET => {
                let toks = non_trivia_tokens(&child);
                if toks.first().is_some_and(|t| t.kind() == SyntaxKind::ON_KW) {
                    if let Some(name_tok) = toks.iter().skip(2).find(|t| t.kind().is_soft_ident()) {
                        target = Some(ConflictTarget::Constraint(ident_text(name_tok)));
                    }
                } else {
                    let cols: Vec<String> = toks
                        .iter()
                        .filter(|t| t.kind().is_soft_ident())
                        .map(ident_text)
                        .collect();
                    let where_clause = child
                        .children()
                        .find(|c| c.kind() == SyntaxKind::WHERE_CLAUSE)
                        .and_then(|wc| wc.children().find_map(|c| lower_expr(&c)));
                    target = Some(ConflictTarget::Columns {
                        columns: cols,
                        where_clause,
                    });
                }
            }
            SyntaxKind::DO_UPDATE_CLAUSE => {
                let mut assignments = Vec::new();
                let mut selection = None;
                for sub in child.children() {
                    match sub.kind() {
                        SyntaxKind::SET_ITEM => {
                            let toks = non_trivia_tokens(&sub);
                            if let Some(col_tok) = toks.first() {
                                let col = ident_text(col_tok);
                                if let Some(expr) = sub.children().find_map(|c| lower_expr(&c)) {
                                    assignments.push((col, expr));
                                }
                            }
                        }
                        SyntaxKind::WHERE_CLAUSE => {
                            selection = sub.children().find_map(|c| lower_expr(&c));
                        }
                        _ => {}
                    }
                }
                action = ConflictAction::DoUpdate {
                    assignments,
                    selection,
                };
            }
            _ => {}
        }
    }

    OnConflictClause {
        target,
        action,
        range: node.text_range(),
    }
}

fn lower_insert(node: &SyntaxNode) -> Option<InsertStmt> {
    let mut with = None;
    let mut target = None;
    let mut columns = Vec::new();
    let mut values = Vec::new();
    let mut query = None;
    let mut on_conflict = None;
    let mut returning = Vec::new();

    for child in node.children() {
        match child.kind() {
            SyntaxKind::WITH_CLAUSE => with = Some(lower_with(&child)),
            SyntaxKind::TABLE_REF => {
                if target.is_none() {
                    target = lower_table_factor(&child);
                }
            }
            SyntaxKind::INSERT_COLUMNS => {
                for tok in non_trivia_tokens(&child) {
                    if tok.kind().is_soft_ident() {
                        columns.push(ident_text(&tok));
                    }
                }
            }
            SyntaxKind::VALUES_ROW => {
                let row: Vec<Expr> = child.children().filter_map(|c| lower_expr(&c)).collect();
                values.push(row);
            }
            SyntaxKind::SELECT_STMT | SyntaxKind::SET_OP_STMT => {
                query = lower_stmt(&child).map(Box::new);
            }
            SyntaxKind::ON_CONFLICT_CLAUSE => {
                on_conflict = Some(lower_on_conflict(&child));
            }
            SyntaxKind::RETURNING_CLAUSE => {
                for item in child.children() {
                    if item.kind() == SyntaxKind::SELECT_ITEM {
                        if let Some(si) = lower_select_item(&item) {
                            returning.push(si);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    Some(InsertStmt {
        with,
        target: target?,
        columns,
        values,
        query,
        on_conflict,
        returning,
        range: node.text_range(),
    })
}

fn lower_call(node: &SyntaxNode) -> Option<CallExpr> {
    let toks = non_trivia_tokens(node);
    let name_tok = toks.first()?;
    let name = ident_text(name_tok);
    let raw_name = if name_tok.kind() == SyntaxKind::QUOTED_IDENT {
        sql_ident(&name)
    } else {
        name_tok.text().to_string()
    };
    let distinct = toks.iter().any(|t| t.kind() == SyntaxKind::DISTINCT_KW);
    let mut args = Vec::new();
    let mut order_by = Vec::new();
    for child in node.children() {
        if child.kind() == SyntaxKind::ORDER_BY_CLAUSE {
            for item in child.children() {
                if item.kind() == SyntaxKind::ORDER_ITEM {
                    if let Some(oi) = lower_order_item(&item) {
                        order_by.push(oi);
                    }
                }
            }
        } else if let Some(e) = lower_expr(&child) {
            args.push(e);
        }
    }
    Some(CallExpr {
        name,
        raw_name,
        distinct,
        args,
        order_by,
        range: node.text_range(),
    })
}

pub fn lower_expr(node: &SyntaxNode) -> Option<Expr> {
    let range = node.text_range();
    match node.kind() {
        SyntaxKind::LITERAL_EXPR => {
            let tok = non_trivia_tokens(node).into_iter().next()?;
            let value = match tok.kind() {
                SyntaxKind::NUMBER => Literal::Number(tok.text().to_string()),
                SyntaxKind::STRING => Literal::String(unquote_string(tok.text())),
                SyntaxKind::TRUE_KW => Literal::Bool(true),
                SyntaxKind::FALSE_KW => Literal::Bool(false),
                SyntaxKind::NULL_KW => Literal::Null,
                _ => return None,
            };
            Some(Expr::Literal { value, range })
        }
        SyntaxKind::TYPED_LITERAL_EXPR => {
            let toks = non_trivia_tokens(node);
            let type_sql = toks.first()?.text().to_string();
            let value = unquote_string(toks.get(1)?.text());
            Some(Expr::TypedLiteral {
                type_sql,
                value,
                range,
            })
        }
        SyntaxKind::INTERVAL_EXPR => {
            let toks = non_trivia_tokens(node);
            let value = toks
                .iter()
                .find(|t| t.kind() == SyntaxKind::STRING)
                .map(|t| unquote_string(t.text()))?;
            Some(Expr::Interval { value, range })
        }
        SyntaxKind::PARAM_EXPR => {
            let tok = non_trivia_tokens(node).into_iter().next()?;
            let raw = tok.text().trim_start_matches('$');
            if let Ok(index) = raw.parse::<usize>() {
                Some(Expr::BindParam { index, range })
            } else {
                Some(Expr::Param {
                    name: raw.to_string(),
                    range,
                })
            }
        }
        SyntaxKind::COLUMN_REF => {
            let idents: Vec<String> = non_trivia_tokens(node)
                .into_iter()
                .filter(|t| t.kind() != SyntaxKind::DOT)
                .map(|t| ident_text(&t))
                .collect();
            match idents.as_slice() {
                [name] => Some(Expr::Column {
                    table: None,
                    name: name.clone(),
                    range,
                }),
                [table, name] => Some(Expr::Column {
                    table: Some(table.clone()),
                    name: name.clone(),
                    range,
                }),
                [schema, table, name] => Some(Expr::Column {
                    table: Some(format!("{schema}.{table}")),
                    name: name.clone(),
                    range,
                }),
                _ => None,
            }
        }
        SyntaxKind::STAR_EXPR => Some(Expr::Star { range }),
        SyntaxKind::PAREN_EXPR => {
            let inner = node.children().find_map(|c| lower_expr(&c))?;
            Some(Expr::Paren {
                inner: Box::new(inner),
                range,
            })
        }
        SyntaxKind::UNARY_EXPR => {
            let op = non_trivia_tokens(node).first()?.text().to_ascii_uppercase();
            let expr = node.children().find_map(|c| lower_expr(&c))?;
            Some(Expr::Unary {
                op,
                expr: Box::new(expr),
                range,
            })
        }
        SyntaxKind::BINARY_EXPR => {
            let mut exprs = node.children().filter_map(|c| lower_expr(&c));
            let left = exprs.next()?;
            let right = exprs.next()?;
            let op = non_trivia_tokens(node)
                .into_iter()
                .map(|t| t.text().to_ascii_uppercase())
                .collect::<Vec<_>>()
                .join(" ");
            Some(Expr::Binary {
                left: Box::new(left),
                op,
                right: Box::new(right),
                range,
            })
        }
        SyntaxKind::IS_NULL_EXPR => {
            let expr = node.children().find_map(|c| lower_expr(&c))?;
            let toks = non_trivia_tokens(node);
            let negated = toks.iter().any(|t| t.kind() == SyntaxKind::NOT_KW);
            let target = toks
                .last()
                .map(|t| t.text().to_ascii_uppercase())
                .unwrap_or_else(|| "NULL".to_string());
            Some(Expr::IsNull {
                expr: Box::new(expr),
                negated,
                target,
                range,
            })
        }
        SyntaxKind::IN_EXPR => {
            let mut exprs = node.children().filter_map(|c| lower_expr(&c));
            let expr = exprs.next()?;
            let list: Vec<Expr> = exprs.collect();
            let negated = non_trivia_tokens(node)
                .iter()
                .any(|t| t.kind() == SyntaxKind::NOT_KW);
            Some(Expr::InList {
                expr: Box::new(expr),
                negated,
                list,
                range,
            })
        }
        SyntaxKind::BETWEEN_EXPR => {
            let mut exprs = node.children().filter_map(|c| lower_expr(&c));
            let expr = exprs.next()?;
            let low = exprs.next()?;
            let high = exprs.next()?;
            let negated = non_trivia_tokens(node)
                .iter()
                .any(|t| t.kind() == SyntaxKind::NOT_KW);
            Some(Expr::Between {
                expr: Box::new(expr),
                negated,
                low: Box::new(low),
                high: Box::new(high),
                range,
            })
        }
        SyntaxKind::EXISTS_EXPR => {
            let stmt = node.children().find_map(|c| lower_stmt(&c))?;
            Some(Expr::Exists {
                stmt: Box::new(stmt),
                range,
            })
        }
        SyntaxKind::EXTRACT_EXPR => {
            let toks = non_trivia_tokens(node);
            // EXTRACT ( <field> FROM <expr> )
            let field = toks
                .iter()
                .skip(2)
                .find(|t| t.kind().is_soft_ident())
                .map(ident_text)?;
            let expr = node.children().find_map(|c| lower_expr(&c))?;
            Some(Expr::Extract {
                field,
                expr: Box::new(expr),
                range,
            })
        }
        SyntaxKind::CAST_EXPR => {
            let expr = node.children().find_map(|c| lower_expr(&c))?;
            let type_sql = node
                .children()
                .find(|c| c.kind() == SyntaxKind::TYPE_REF)
                .map(|c| c.text().to_string().trim().to_string())
                .unwrap_or_else(|| "unknown".to_string());
            Some(Expr::Cast {
                expr: Box::new(expr),
                type_sql,
                range,
            })
        }
        SyntaxKind::CALL_EXPR => lower_call(node).map(Expr::Call),
        SyntaxKind::FILTER_EXPR => {
            let mut exprs = node.children().filter_map(|c| lower_expr(&c));
            let agg = exprs.next()?;
            let where_expr = exprs.next()?;
            Some(Expr::Filter {
                agg: Box::new(agg),
                where_expr: Box::new(where_expr),
                range,
            })
        }
        SyntaxKind::OVER_EXPR => {
            let mut base_expr = None;
            let mut partition_by = Vec::new();
            let mut order_by = Vec::new();
            let mut frame = None;
            for child in node.children() {
                match child.kind() {
                    SyntaxKind::PARTITION_BY_CLAUSE => {
                        for e in child.children().filter_map(|c| lower_expr(&c)) {
                            partition_by.push(e);
                        }
                    }
                    SyntaxKind::ORDER_BY_CLAUSE => {
                        for item in child.children() {
                            if item.kind() == SyntaxKind::ORDER_ITEM {
                                if let Some(oi) = lower_order_item(&item) {
                                    order_by.push(oi);
                                }
                            }
                        }
                    }
                    SyntaxKind::WINDOW_FRAME => {
                        frame = Some(child.text().to_string().trim().to_string());
                    }
                    _ => {
                        if base_expr.is_none() {
                            base_expr = lower_expr(&child);
                        }
                    }
                }
            }
            Some(Expr::Over {
                expr: Box::new(base_expr?),
                partition_by,
                order_by,
                frame,
                range,
            })
        }
        SyntaxKind::CASE_EXPR => {
            let mut operand = None;
            let mut whens = Vec::new();
            let mut else_expr = None;
            let mut seen_when = false;
            for child in node.children() {
                if child.kind() == SyntaxKind::WHEN_CLAUSE {
                    seen_when = true;
                    let mut parts = child.children().filter_map(|c| lower_expr(&c));
                    if let (Some(cond), Some(then_e)) = (parts.next(), parts.next()) {
                        whens.push((cond, then_e));
                    }
                } else if let Some(e) = lower_expr(&child) {
                    if !seen_when {
                        operand = Some(Box::new(e));
                    } else {
                        else_expr = Some(Box::new(e));
                    }
                }
            }
            Some(Expr::Case {
                operand,
                whens,
                else_expr,
                range,
            })
        }
        SyntaxKind::SUBQUERY_EXPR => {
            let stmt = node.children().find_map(|c| lower_stmt(&c))?;
            Some(Expr::Subquery {
                stmt: Box::new(stmt),
                range,
            })
        }
        _ => None,
    }
}
