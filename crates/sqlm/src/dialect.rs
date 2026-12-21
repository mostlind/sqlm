use std::collections::{BTreeSet, HashMap, HashSet};

use rowan::TextRange;

use crate::types::{ColumnType, RowType, ValueType};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeCategory {
    Numeric,
    String,
    DateTime,
    Timespan,
    Boolean,
    Json,
    Binary,
    Uuid,
    Array,
    User,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseTypeInfo {
    pub name: String,
    pub category: TypeCategory,
    pub is_preferred: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Volatility {
    Immutable,
    Stable,
    Volatile,
}

impl Volatility {
    pub fn as_str(self) -> &'static str {
        match self {
            Volatility::Immutable => "immutable",
            Volatility::Stable => "stable",
            Volatility::Volatile => "volatile",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExternKind {
    Expr,
    Agg,
    Window,
    Fn,
}

impl ExternKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ExternKind::Expr => "expr",
            ExternKind::Agg => "agg",
            ExternKind::Window => "window",
            ExternKind::Fn => "fn",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TypeParamConstraint {
    Any,
    NonArray,
    Compatible,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParam {
    pub name: String,
    pub constraint: TypeParamConstraint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeExpr {
    Concrete(String),
    Var(String),
    Array(Box<TypeExpr>),
    Any,
}

impl TypeExpr {
    pub fn parse(raw: &str, type_params: &[TypeParam], dialect: &Dialect) -> Self {
        let trimmed = raw.trim();
        let (elem_raw, dims) = split_array_suffix(trimmed);
        let base = if elem_raw.eq_ignore_ascii_case("any") {
            TypeExpr::Any
        } else if let Some(tp) = type_params
            .iter()
            .find(|tp| tp.name.eq_ignore_ascii_case(elem_raw))
        {
            TypeExpr::Var(tp.name.clone())
        } else {
            TypeExpr::Concrete(dialect.normalize_type(elem_raw))
        };
        let mut expr = base;
        for _ in 0..dims {
            expr = TypeExpr::Array(Box::new(expr));
        }
        expr
    }

    pub fn substitute(&self, env: &HashMap<String, String>) -> String {
        match self {
            TypeExpr::Concrete(s) => s.clone(),
            TypeExpr::Var(name) => env
                .get(name)
                .cloned()
                .unwrap_or_else(|| "unknown".to_string()),
            TypeExpr::Array(inner) => {
                let elem = inner.substitute(env);
                if elem == "unknown" {
                    "unknown".to_string()
                } else {
                    format!("{elem}[]")
                }
            }
            TypeExpr::Any => "unknown".to_string(),
        }
    }

    pub fn format(&self) -> String {
        match self {
            TypeExpr::Concrete(s) => s.clone(),
            TypeExpr::Var(v) => v.clone(),
            TypeExpr::Array(inner) => format!("{}[]", inner.format()),
            TypeExpr::Any => "any".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternParam {
    pub name: String,
    pub ty: TypeExpr,
    pub variadic: bool,
    pub range: TextRange,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReturnNullability {
    /// Inherit from `strict` / `agg` rules.
    Default,
    /// Explicitly marked `!` (never null).
    NonNull,
    /// Explicitly marked `?` (may be null even on non-null input).
    Nullable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternTableCol {
    pub name: String,
    pub ty: TypeExpr,
    pub nullable: bool,
    pub range: TextRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternReturn {
    Scalar {
        ty: TypeExpr,
        nullability: ReturnNullability,
    },
    Table(Vec<ExternTableCol>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternDecl {
    pub name: String,
    pub kind: ExternKind,
    pub exported: bool,
    pub strict: bool,
    pub volatility: Volatility,
    pub type_params: Vec<TypeParam>,
    pub params: Vec<ExternParam>,
    pub returns: ExternReturn,
    pub doc: Option<String>,
    pub range: TextRange,
}

impl ExternDecl {
    pub fn format_signature(&self) -> String {
        let mut prefix = String::new();
        if self.strict {
            prefix.push_str("strict ");
        }
        prefix.push_str(self.volatility.as_str());
        prefix.push(' ');
        prefix.push_str(self.kind.as_str());

        let tparams = if self.type_params.is_empty() {
            String::new()
        } else {
            let inner: Vec<String> = self
                .type_params
                .iter()
                .map(|tp| match tp.constraint {
                    TypeParamConstraint::Any => tp.name.clone(),
                    TypeParamConstraint::NonArray => format!("{}: nonarray", tp.name),
                    TypeParamConstraint::Compatible => format!("{}: compatible", tp.name),
                })
                .collect();
            format!("<{}>", inner.join(", "))
        };

        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| {
                let dots = if p.variadic { "..." } else { "" };
                format!("{dots}${} {}", p.name, p.ty.format())
            })
            .collect();

        let ret = match &self.returns {
            ExternReturn::Scalar { ty, nullability } => {
                let suffix = match nullability {
                    ReturnNullability::Default => "",
                    ReturnNullability::NonNull => "!",
                    ReturnNullability::Nullable => "?",
                };
                format!("{}{suffix}", ty.format())
            }
            ExternReturn::Table(cols) => {
                let cs: Vec<String> = cols
                    .iter()
                    .map(|c| {
                        let s = if c.nullable { "?" } else { "!" };
                        format!("{} {}{s}", c.name, c.ty.format())
                    })
                    .collect();
                format!("table {{ {} }}", cs.join(", "))
            }
        };

        format!("{prefix} {}{}({}) -> {ret}", self.name, tparams, params.join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternTypeDecl {
    pub name: String,
    pub exported: bool,
    pub doc: Option<String>,
    pub range: TextRange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArgInfo {
    pub pg_type: String,
    pub nullable: bool,
    pub is_string_literal: bool,
    pub is_null_literal: bool,
    pub is_star: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPosition {
    Scalar { has_group_by: bool, has_filter: bool },
    Window { has_filter: bool, has_frame: bool },
    Table,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedExternCall {
    pub extern_name: String,
    pub kind: ExternKind,
    pub strict: bool,
    pub volatility: Volatility,
    pub return_value: Option<ValueType>,
    pub return_row: Option<RowType>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedExternCall {
    pub package_name: String,
    pub extern_name: String,
    pub position: CallPosition,
    pub args: Vec<CallArgInfo>,
    pub resolved: ResolvedExternCall,
}

#[derive(Debug, Clone)]
pub struct Dialect {
    pub name: String,
    type_aliases: HashMap<String, String>,
    base_types: HashMap<String, BaseTypeInfo>,
    implicit_casts: HashSet<(String, String)>,
    string_literal_coercible: HashSet<String>,
    numeric_ranks: HashMap<String, u8>,
    volatile_functions: HashSet<String>,
    srf_functions: HashSet<String>,
}

pub fn split_array_suffix(raw: &str) -> (&str, usize) {
    let mut s = raw.trim();
    let mut dims = 0usize;
    while let Some(before_close) = s.strip_suffix(']') {
        let Some(before_open) = before_close.trim_end().strip_suffix('[') else {
            break;
        };
        s = before_open.trim_end();
        dims += 1;
    }
    (s, dims)
}

pub fn wrap_array_type(base: &str, dims: usize) -> String {
    if dims == 0 {
        base.to_string()
    } else {
        let mut out = String::with_capacity(base.len() + dims * 2);
        out.push_str(base);
        for _ in 0..dims {
            out.push_str("[]");
        }
        out
    }
}

impl Dialect {
    pub fn builtin_pg() -> Self {
        let type_aliases: HashMap<String, String> = [
            ("int8", "bigint"),
            ("bigint", "bigint"),
            ("int4", "integer"),
            ("int", "integer"),
            ("integer", "integer"),
            ("int2", "smallint"),
            ("smallint", "smallint"),
            ("decimal", "numeric"),
            ("numeric", "numeric"),
            ("float8", "double precision"),
            ("double precision", "double precision"),
            ("double", "double precision"),
            ("float", "double precision"),
            ("float4", "real"),
            ("real", "real"),
            ("text", "text"),
            ("varchar", "text"),
            ("character varying", "text"),
            ("char", "text"),
            ("character", "text"),
            ("bpchar", "text"),
            ("name", "text"),
            ("bool", "boolean"),
            ("boolean", "boolean"),
            ("date", "date"),
            ("timestamptz", "timestamptz"),
            ("timestamp with time zone", "timestamptz"),
            ("timestamp", "timestamp"),
            ("timestamp without time zone", "timestamp"),
            ("time", "time"),
            ("time without time zone", "time"),
            ("timetz", "timetz"),
            ("time with time zone", "timetz"),
            ("interval", "interval"),
            ("uuid", "uuid"),
            ("json", "json"),
            ("jsonb", "jsonb"),
            ("bytea", "bytea"),
            ("oid", "oid"),
            ("inet", "inet"),
            ("cidr", "cidr"),
            ("macaddr", "macaddr"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();

        // Postgres typcategory & typispreferred metadata
        let base_types: HashMap<String, BaseTypeInfo> = [
            ("smallint", TypeCategory::Numeric, false),
            ("integer", TypeCategory::Numeric, false),
            ("bigint", TypeCategory::Numeric, false),
            ("numeric", TypeCategory::Numeric, false),
            ("real", TypeCategory::Numeric, false),
            ("double precision", TypeCategory::Numeric, true),
            ("oid", TypeCategory::Numeric, true),
            ("text", TypeCategory::String, true),
            ("boolean", TypeCategory::Boolean, true),
            ("date", TypeCategory::DateTime, false),
            ("timestamp", TypeCategory::DateTime, false),
            ("timestamptz", TypeCategory::DateTime, true),
            ("time", TypeCategory::DateTime, false),
            ("timetz", TypeCategory::DateTime, false),
            ("interval", TypeCategory::Timespan, true),
            ("json", TypeCategory::Json, false),
            ("jsonb", TypeCategory::Json, false),
            ("bytea", TypeCategory::Binary, false),
            ("uuid", TypeCategory::Uuid, false),
            ("inet", TypeCategory::User, true),
            ("cidr", TypeCategory::User, false),
            ("macaddr", TypeCategory::User, false),
        ]
        .into_iter()
        .map(|(name, category, is_preferred)| {
            (
                name.to_string(),
                BaseTypeInfo {
                    name: name.to_string(),
                    category,
                    is_preferred,
                },
            )
        })
        .collect();

        // Implicit casts matching Postgres pg_cast (castcontext = 'i')
        let implicit_casts: HashSet<(String, String)> = [
            ("smallint", "integer"),
            ("smallint", "bigint"),
            ("smallint", "numeric"),
            ("smallint", "real"),
            ("smallint", "double precision"),
            ("integer", "bigint"),
            ("integer", "numeric"),
            ("integer", "real"),
            ("integer", "double precision"),
            ("bigint", "numeric"),
            ("bigint", "real"),
            ("bigint", "double precision"),
            ("numeric", "real"),
            ("numeric", "double precision"),
            ("real", "double precision"),
            ("date", "timestamp"),
            ("date", "timestamptz"),
            ("timestamp", "timestamptz"),
            ("time", "timetz"),
            ("cidr", "inet"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();

        let string_literal_coercible: HashSet<String> = [
            "text",
            "date",
            "time",
            "timetz",
            "timestamp",
            "timestamptz",
            "interval",
            "uuid",
            "json",
            "jsonb",
            "numeric",
            "bigint",
            "integer",
            "smallint",
            "real",
            "double precision",
            "boolean",
            "bytea",
            "inet",
            "cidr",
            "macaddr",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let numeric_ranks: HashMap<String, u8> = [
            ("smallint", 1),
            ("integer", 2),
            ("bigint", 3),
            ("numeric", 4),
            ("real", 5),
            ("double precision", 6),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();

        let volatile_functions: HashSet<String> = [
            "random",
            "setseed",
            "nextval",
            "currval",
            "lastval",
            "setval",
            "clock_timestamp",
            "timeofday",
            "gen_random_uuid",
            "txid_current",
            "pg_current_xact_id",
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        let srf_functions: HashSet<String> = [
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
        ]
        .into_iter()
        .map(str::to_string)
        .collect();

        Self {
            name: "postgres".to_string(),
            type_aliases,
            base_types,
            implicit_casts,
            string_literal_coercible,
            numeric_ranks,
            volatile_functions,
            srf_functions,
        }
    }

    pub fn normalize_type(&self, raw: &str) -> String {
        let cleaned = raw
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();

        let (without_arrays, array_dims) = split_array_suffix(&cleaned);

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

        let mapped = self
            .type_aliases
            .get(&base)
            .map(String::as_str)
            .unwrap_or(&base);

        wrap_array_type(mapped, array_dims)
    }

    pub fn is_base_type(&self, norm: &str) -> bool {
        let (elem, _) = split_array_suffix(norm);
        self.base_types.contains_key(elem)
    }

    pub fn numeric_rank(&self, ty: &str) -> Option<u8> {
        let norm = self.normalize_type(ty);
        self.numeric_ranks.get(&norm).copied()
    }

    pub fn type_category(&self, ty: &str) -> TypeCategory {
        let norm = self.normalize_type(ty);
        if norm == "unknown" {
            return TypeCategory::Unknown;
        }
        let (_, dims) = split_array_suffix(&norm);
        if dims > 0 {
            return TypeCategory::Array;
        }
        self.base_types
            .get(&norm)
            .map(|b| b.category)
            .unwrap_or(TypeCategory::User)
    }

    pub fn is_preferred(&self, ty: &str) -> bool {
        let norm = self.normalize_type(ty);
        self.base_types
            .get(&norm)
            .is_some_and(|b| b.is_preferred)
    }

    pub fn is_string_literal_coercible(&self, ty: &str) -> bool {
        let norm = self.normalize_type(ty);
        if self.string_literal_coercible.contains(&norm) {
            return true;
        }
        // Any opaque extension type (like `vector` or `geometry`) accepts string literals
        // via Postgres's type input function when cast or passed as unknown literal.
        !self.is_base_type(&norm) && norm != "unknown"
    }

    pub fn can_implicitly_cast(&self, from: &str, to: &str) -> bool {
        let a = self.normalize_type(from);
        let b = self.normalize_type(to);
        if a == b {
            return true;
        }
        self.implicit_casts.contains(&(a, b))
    }

    pub fn types_compatible(&self, actual: &str, expected: &str, is_string_literal: bool) -> bool {
        let a = self.normalize_type(actual);
        let e = self.normalize_type(expected);
        if a == e || a == "unknown" || e == "unknown" {
            return true;
        }
        if is_string_literal && self.is_string_literal_coercible(&e) {
            return true;
        }
        self.can_implicitly_cast(&a, &e)
    }

    pub fn promote_numeric(&self, a: &str, b: &str) -> String {
        let na = self.normalize_type(a);
        let nb = self.normalize_type(b);
        if na == nb {
            return na;
        }
        if let (Some(ra), Some(rb)) = (self.numeric_rank(&na), self.numeric_rank(&nb)) {
            return if ra >= rb { na } else { nb };
        }
        if na == "unknown" {
            return nb;
        }
        if nb == "unknown" {
            return na;
        }
        if self.can_implicitly_cast(&na, &nb) {
            return nb;
        }
        if self.can_implicitly_cast(&nb, &na) {
            return na;
        }
        na
    }

    pub fn common_type(&self, types: &[String]) -> String {
        let concrete: Vec<String> = types
            .iter()
            .map(|t| self.normalize_type(t))
            .filter(|t| t != "unknown")
            .collect();
        if concrete.is_empty() {
            return "unknown".to_string();
        }
        let mut acc = concrete[0].clone();
        for t in &concrete[1..] {
            acc = self.promote_numeric(&acc, t);
        }
        acc
    }

    pub fn is_volatile_builtin(&self, name: &str) -> bool {
        self.volatile_functions
            .contains(&name.to_ascii_lowercase())
    }

    pub fn is_srf_builtin(&self, name: &str) -> bool {
        self.srf_functions.contains(&name.to_ascii_lowercase())
    }

    // =========================================================================
    // Codegen type mappings (moved from codegen.rs)
    // =========================================================================

    pub fn python_type(
        &self,
        pg_type: &str,
        nullable: bool,
        extern_types: &HashSet<String>,
        overrides: &HashMap<String, String>,
        imports: &mut BTreeSet<&'static str>,
    ) -> String {
        let norm = self.normalize_type(pg_type);
        let base = if let Some(custom) = overrides.get(&norm) {
            custom.clone()
        } else {
            let (elem, dims) = split_array_suffix(&norm);
            if dims > 0 {
                let inner = self.python_type(elem, false, extern_types, overrides, imports);
                let mut wrapped = inner;
                for _ in 0..dims {
                    wrapped = format!("list[{wrapped}]");
                }
                wrapped
            } else {
                match norm.as_str() {
                    "bigint" | "integer" | "smallint" | "oid" => "int".to_string(),
                    "numeric" => {
                        imports.insert("from decimal import Decimal");
                        "Decimal".to_string()
                    }
                    "real" | "double precision" => "float".to_string(),
                    "text" | "inet" | "cidr" | "macaddr" => "str".to_string(),
                    "boolean" => "bool".to_string(),
                    "date" => {
                        imports.insert("from datetime import date");
                        "date".to_string()
                    }
                    "timestamptz" | "timestamp" => {
                        imports.insert("from datetime import datetime");
                        "datetime".to_string()
                    }
                    "time" | "timetz" => {
                        imports.insert("from datetime import time");
                        "time".to_string()
                    }
                    "interval" => {
                        imports.insert("from datetime import timedelta");
                        "timedelta".to_string()
                    }
                    "uuid" => {
                        imports.insert("from uuid import UUID");
                        "UUID".to_string()
                    }
                    "bytea" => "bytes".to_string(),
                    "json" | "jsonb" => "Any".to_string(),
                    other if extern_types.contains(other) => "str".to_string(),
                    _ => "Any".to_string(),
                }
            }
        };
        if nullable {
            format!("{base} | None")
        } else {
            base
        }
    }

    pub fn ts_type(
        &self,
        pg_type: &str,
        nullable: bool,
        extern_types: &HashSet<String>,
        overrides: &HashMap<String, String>,
    ) -> String {
        let norm = self.normalize_type(pg_type);
        let base = if let Some(custom) = overrides.get(&norm) {
            custom.clone()
        } else {
            let (elem, dims) = split_array_suffix(&norm);
            if dims > 0 {
                let inner = self.ts_type(elem, false, extern_types, overrides);
                let mut wrapped = inner;
                for _ in 0..dims {
                    wrapped = format!("{wrapped}[]");
                }
                wrapped
            } else {
                match norm.as_str() {
                    "bigint" => "string".to_string(),
                    "integer" | "smallint" | "real" | "double precision" | "oid" => {
                        "number".to_string()
                    }
                    "numeric" => "string".to_string(),
                    "text" | "uuid" | "time" | "timetz" | "interval" | "inet" | "cidr"
                    | "macaddr" => "string".to_string(),
                    "boolean" => "boolean".to_string(),
                    "date" | "timestamptz" | "timestamp" => "Date".to_string(),
                    "bytea" => "Uint8Array".to_string(),
                    "json" | "jsonb" => "unknown".to_string(),
                    other if extern_types.contains(other) => "string".to_string(),
                    _ => "unknown".to_string(),
                }
            }
        };
        if nullable {
            format!("{base} | null")
        } else {
            base
        }
    }

    // =========================================================================
    // Overload resolution & polymorphism
    // =========================================================================

    pub fn resolve_overload(
        &self,
        call_name: &str,
        overloads: &[ExternDecl],
        args: &[CallArgInfo],
        pos: CallPosition,
    ) -> Result<ResolvedExternCall, String> {
        // 1. Filter by position / kind
        let pos_candidates: Vec<&ExternDecl> = overloads
            .iter()
            .filter(|d| match (pos, d.kind) {
                (CallPosition::Scalar { .. }, ExternKind::Expr | ExternKind::Agg) => true,
                (CallPosition::Window { .. }, ExternKind::Window | ExternKind::Agg) => true,
                (CallPosition::Table, ExternKind::Fn) => true,
                _ => false,
            })
            .collect();

        if pos_candidates.is_empty() {
            let kinds: Vec<&str> = overloads.iter().map(|d| d.kind.as_str()).collect();
            let msg = match pos {
                CallPosition::Scalar { .. } if overloads.iter().any(|d| d.kind == ExternKind::Window) => {
                    format!("Window function '{call_name}' requires an OVER (...) clause")
                }
                CallPosition::Scalar { .. } if overloads.iter().any(|d| d.kind == ExternKind::Fn) => {
                    format!("Set-returning function '{call_name}' can only be called in FROM/JOIN/WITH")
                }
                CallPosition::Window { .. } => {
                    format!("'{call_name}' is not a window or aggregate function and cannot be used with OVER (...)")
                }
                CallPosition::Table => {
                    format!(
                        "'{call_name}' ({}) is not a set-returning extern fn and cannot be used in FROM/JOIN/WITH",
                        kinds.join("/")
                    )
                }
                _ => format!("'{call_name}' cannot be called in this position"),
            };
            return Err(msg);
        }

        // Special-case `count(*)` -> treat single `*` argument as 0 arguments for matching `count()`.
        let effective_args: &[CallArgInfo] =
            if args.len() == 1 && args[0].is_star {
                &[]
            } else {
                args
            };

        // 2. Try unifying each candidate
        #[derive(Debug)]
        struct Match<'a> {
            decl: &'a ExternDecl,
            env: HashMap<String, String>,
            implicit_casts: usize,
            literal_coercions: usize,
            preferred_hits: usize,
            same_category_hits: usize,
            concrete_specificity: usize,
        }

        let mut matches: Vec<Match<'_>> = Vec::new();
        for decl in &pos_candidates {
            if let Some((env, casts, lits, pref, same_cat, spec)) =
                self.try_match_overload(decl, effective_args)
            {
                matches.push(Match {
                    decl,
                    env,
                    implicit_casts: casts,
                    literal_coercions: lits,
                    preferred_hits: pref,
                    same_category_hits: same_cat,
                    concrete_specificity: spec,
                });
            }
        }

        if matches.is_empty() {
            let arg_desc: Vec<String> = args
                .iter()
                .map(|a| {
                    if a.is_star {
                        "*".to_string()
                    } else if a.is_null_literal {
                        "null".to_string()
                    } else if a.is_string_literal {
                        "unknown (string literal)".to_string()
                    } else {
                        a.pg_type.clone()
                    }
                })
                .collect();
            let cands: Vec<String> = pos_candidates
                .iter()
                .take(4)
                .map(|c| format!("  - {}", c.format_signature()))
                .collect();
            return Err(format!(
                "No matching overload for '{call_name}({})'. Candidates:\n{}",
                arg_desc.join(", "),
                cands.join("\n")
            ));
        }

        // 3. Rank matches (lower tuple is better):
        //    (implicit_casts, literal_coercions, !concrete_specificity, !same_category, !preferred)
        let score = |m: &Match<'_>| {
            (
                m.implicit_casts,
                m.literal_coercions,
                usize::MAX - m.concrete_specificity,
                usize::MAX - m.same_category_hits,
                usize::MAX - m.preferred_hits,
            )
        };

        let best_score = matches.iter().map(score).min().unwrap();
        let tied: Vec<&Match<'_>> = matches.iter().filter(|m| score(m) == best_score).collect();

        if tied.len() > 1 {
            let sigs: Vec<String> = tied
                .iter()
                .map(|m| format!("  - {}", m.decl.format_signature()))
                .collect();
            return Err(format!(
                "Ambiguous call to '{call_name}': multiple overloads match equally well:\n{}\nHint: add an explicit ::type cast to disambiguate.",
                sigs.join("\n")
            ));
        }

        let winner = tied[0];
        let decl = winner.decl;
        let any_arg_nullable = effective_args.iter().any(|a| a.nullable);

        let (return_value, return_row) = match &decl.returns {
            ExternReturn::Scalar { ty, nullability } => {
                let resolved_ty = ty.substitute(&winner.env);
                let nullable = compute_scalar_nullability(
                    decl.kind,
                    decl.strict,
                    *nullability,
                    any_arg_nullable,
                    pos,
                );
                (
                    Some(ValueType {
                        pg_type: resolved_ty,
                        nullable,
                    }),
                    None,
                )
            }
            ExternReturn::Table(cols) => {
                let row_cols = cols
                    .iter()
                    .map(|c| ColumnType {
                        name: c.name.clone(),
                        pg_type: c.ty.substitute(&winner.env),
                        nullable: c.nullable,
                    })
                    .collect();
                (None, Some(RowType::new(row_cols)))
            }
        };

        Ok(ResolvedExternCall {
            extern_name: decl.name.clone(),
            kind: decl.kind,
            strict: decl.strict,
            volatility: decl.volatility,
            return_value,
            return_row,
        })
    }

    fn try_match_overload(
        &self,
        decl: &ExternDecl,
        args: &[CallArgInfo],
    ) -> Option<(HashMap<String, String>, usize, usize, usize, usize, usize)> {
        let has_variadic = decl.params.last().is_some_and(|p| p.variadic);
        let fixed_count = if has_variadic {
            decl.params.len() - 1
        } else {
            decl.params.len()
        };

        if has_variadic {
            if args.len() < fixed_count {
                return None;
            }
        } else if args.len() != fixed_count {
            return None;
        }

        // Map each arg to its corresponding param
        let mut pairs: Vec<(&CallArgInfo, &ExternParam)> = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            let param = if i < fixed_count {
                &decl.params[i]
            } else {
                decl.params.last()?
            };
            pairs.push((arg, param));
        }

        let mut env: HashMap<String, String> = HashMap::new();
        let mut compatible_groups: HashMap<String, Vec<String>> = HashMap::new();
        let mut implicit_casts = 0usize;
        let mut literal_coercions = 0usize;
        let mut preferred_hits = 0usize;
        let mut same_category_hits = 0usize;
        let mut concrete_specificity = 0usize;

        for (arg, param) in &pairs {
            match &param.ty {
                TypeExpr::Any => {
                    // Matches anything unchecked
                }
                TypeExpr::Concrete(expected) => {
                    concrete_specificity += 1;
                    let norm_arg = self.normalize_type(&arg.pg_type);
                    let norm_exp = self.normalize_type(expected);
                    if arg.is_null_literal || norm_arg == "unknown" {
                        literal_coercions += 1;
                        if self.is_preferred(&norm_exp) {
                            preferred_hits += 1;
                        }
                    } else if norm_arg == norm_exp {
                        // Exact match
                        same_category_hits += 1;
                        if self.is_preferred(&norm_exp) {
                            preferred_hits += 1;
                        }
                    } else if arg.is_string_literal && self.is_string_literal_coercible(&norm_exp)
                    {
                        literal_coercions += 1;
                        if self.type_category(&norm_exp) == TypeCategory::String {
                            same_category_hits += 1;
                        }
                        if self.is_preferred(&norm_exp) {
                            preferred_hits += 1;
                        }
                    } else if self.can_implicitly_cast(&norm_arg, &norm_exp) {
                        implicit_casts += 1;
                        if self.type_category(&norm_arg) == self.type_category(&norm_exp) {
                            same_category_hits += 1;
                        }
                        if self.is_preferred(&norm_exp) {
                            preferred_hits += 1;
                        }
                    } else {
                        return None;
                    }
                }
                TypeExpr::Var(_) | TypeExpr::Array(_) => {
                    if !self.unify_polymorphic(
                        &param.ty,
                        arg,
                        &decl.type_params,
                        &mut env,
                        &mut compatible_groups,
                        &mut implicit_casts,
                        &mut literal_coercions,
                    ) {
                        return None;
                    }
                }
            }
        }

        // Resolve C: compatible groups to their common supertype
        for (var_name, types) in compatible_groups {
            let common = self.find_compatible_common_type(&types)?;
            for t in &types {
                if t != &common && t != "unknown" {
                    implicit_casts += 1;
                }
            }
            env.insert(var_name, common);
        }

        Some((
            env,
            implicit_casts,
            literal_coercions,
            preferred_hits,
            same_category_hits,
            concrete_specificity,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn unify_polymorphic(
        &self,
        param_ty: &TypeExpr,
        arg: &CallArgInfo,
        type_params: &[TypeParam],
        env: &mut HashMap<String, String>,
        compatible_groups: &mut HashMap<String, Vec<String>>,
        implicit_casts: &mut usize,
        literal_coercions: &mut usize,
    ) -> bool {
        // Count expected array nesting depth on param_ty
        let mut expected_dims = 0usize;
        let mut inner = param_ty;
        while let TypeExpr::Array(sub) = inner {
            expected_dims += 1;
            inner = sub;
        }

        let norm_arg = self.normalize_type(&arg.pg_type);
        if arg.is_null_literal || norm_arg == "unknown" {
            *literal_coercions += 1;
            return true;
        }

        let (arg_base, arg_dims) = split_array_suffix(&norm_arg);
        if arg_dims < expected_dims {
            return false;
        }
        let bound_ty = wrap_array_type(arg_base, arg_dims - expected_dims);

        match inner {
            TypeExpr::Concrete(expected_elem) => {
                let norm_exp = self.normalize_type(expected_elem);
                if bound_ty == norm_exp {
                    true
                } else if arg.is_string_literal && self.is_string_literal_coercible(&norm_exp) {
                    *literal_coercions += 1;
                    true
                } else if self.can_implicitly_cast(&bound_ty, &norm_exp) {
                    *implicit_casts += 1;
                    true
                } else {
                    false
                }
            }
            TypeExpr::Var(var_name) => {
                let constraint = type_params
                    .iter()
                    .find(|tp| tp.name == *var_name)
                    .map(|tp| tp.constraint)
                    .unwrap_or(TypeParamConstraint::Any);

                match constraint {
                    TypeParamConstraint::NonArray => {
                        let (_, rem_dims) = split_array_suffix(&bound_ty);
                        if rem_dims > 0 {
                            return false;
                        }
                        self.bind_exact_var(var_name, &bound_ty, env, implicit_casts)
                    }
                    TypeParamConstraint::Any => {
                        self.bind_exact_var(var_name, &bound_ty, env, implicit_casts)
                    }
                    TypeParamConstraint::Compatible => {
                        compatible_groups
                            .entry(var_name.clone())
                            .or_default()
                            .push(bound_ty);
                        true
                    }
                }
            }
            TypeExpr::Any => true,
            TypeExpr::Array(_) => unreachable!(),
        }
    }

    fn bind_exact_var(
        &self,
        var_name: &str,
        bound_ty: &str,
        env: &mut HashMap<String, String>,
        implicit_casts: &mut usize,
    ) -> bool {
        if let Some(prev) = env.get(var_name) {
            if prev == bound_ty {
                true
            } else if self.can_implicitly_cast(bound_ty, prev) {
                *implicit_casts += 1;
                true
            } else if self.can_implicitly_cast(prev, bound_ty) {
                *implicit_casts += 1;
                env.insert(var_name.to_string(), bound_ty.to_string());
                true
            } else {
                false
            }
        } else {
            env.insert(var_name.to_string(), bound_ty.to_string());
            true
        }
    }

    fn find_compatible_common_type(&self, types: &[String]) -> Option<String> {
        let concrete: Vec<&String> = types.iter().filter(|t| t.as_str() != "unknown").collect();
        if concrete.is_empty() {
            return Some("unknown".to_string());
        }
        // Pick the first candidate type that all other types can implicitly cast to,
        // preferring higher-ranked / preferred types when multiple match.
        let mut candidates: Vec<String> = concrete.iter().map(|s| (*s).clone()).collect();
        candidates.sort();
        candidates.dedup();

        let viable: Vec<String> = candidates
            .into_iter()
            .filter(|cand| concrete.iter().all(|t| self.can_implicitly_cast(t, cand)))
            .collect();

        if viable.is_empty() {
            return None;
        }
        if viable.len() == 1 {
            return Some(viable[0].clone());
        }
        if let Some(pref) = viable.iter().find(|t| self.is_preferred(t)) {
            return Some(pref.clone());
        }
        Some(viable[0].clone())
    }

    /// Re-resolve every recorded `extern` call site from packages against the root's
    /// target dialect declarations, verifying identical return type, nullability/strictness,
    /// and volatility.
    pub fn verify_recorded_calls(
        &self,
        recorded: &[RecordedExternCall],
        target_overloads: &HashMap<String, Vec<ExternDecl>>,
        target_label: &str,
    ) -> Vec<String> {
        let mut errors = Vec::new();
        for rec in recorded {
            let Some(overloads) = target_overloads.get(&rec.extern_name) else {
                errors.push(format!(
                    "Built-in missing from target: package '{}' calls '{}' which does not exist in {}",
                    rec.package_name, rec.extern_name, target_label
                ));
                continue;
            };
            match self.resolve_overload(&rec.extern_name, overloads, &rec.args, rec.position) {
                Err(msg) => {
                    errors.push(format!(
                        "Built-in incompatible with target: package '{}' call to '{}' failed against {}: {}",
                        rec.package_name, rec.extern_name, target_label, msg
                    ));
                }
                Ok(target_res) => {
                    if target_res.return_value != rec.resolved.return_value
                        || target_res.return_row != rec.resolved.return_row
                    {
                        errors.push(format!(
                            "Built-in return type mismatch: package '{}' resolved '{}' with a different return type/nullability than {}",
                            rec.package_name, rec.extern_name, target_label
                        ));
                    } else if target_res.strict != rec.resolved.strict {
                        errors.push(format!(
                            "Built-in strictness mismatch: package '{}' resolved '{}' with strict={} but {} has strict={}",
                            rec.package_name,
                            rec.extern_name,
                            rec.resolved.strict,
                            target_label,
                            target_res.strict
                        ));
                    } else if target_res.volatility != rec.resolved.volatility {
                        errors.push(format!(
                            "Built-in volatility mismatch: package '{}' resolved '{}' as {} but {} marks it {}",
                            rec.package_name,
                            rec.extern_name,
                            rec.resolved.volatility.as_str(),
                            target_label,
                            target_res.volatility.as_str()
                        ));
                    }
                }
            }
        }
        errors
    }

    // =========================================================================
    // Legacy 33 hardcoded Postgres built-ins (removed in Phase 8 once pg ships)
    // =========================================================================

    pub fn infer_legacy_scalar_builtin(
        &self,
        name: &str,
        args: &[CallArgInfo],
        has_group_by: bool,
        has_filter: bool,
    ) -> Option<ValueType> {
        let lower = name.to_ascii_lowercase();
        let any_nullable = args.iter().any(|a| a.nullable);
        match lower.as_str() {
            "count" => Some(ValueType {
                pg_type: "bigint".to_string(),
                nullable: false,
            }),
            "sum" | "avg" | "min" | "max" => {
                let inner = args.first().map(|a| (a.pg_type.as_str(), a.nullable));
                let (inner_ty, inner_null) = inner.unwrap_or(("unknown", true));
                let nullable = inner_null || !has_group_by || has_filter;
                let pg_type = match lower.as_str() {
                    "sum" => match inner_ty {
                        "smallint" | "integer" => "bigint".to_string(),
                        "bigint" => "numeric".to_string(),
                        other => other.to_string(),
                    },
                    "avg" => match inner_ty {
                        "smallint" | "integer" | "bigint" | "numeric" => "numeric".to_string(),
                        _ => "double precision".to_string(),
                    },
                    _ => inner_ty.to_string(),
                };
                Some(ValueType { pg_type, nullable })
            }
            "coalesce" => {
                let nullable = if args.is_empty() {
                    true
                } else {
                    args.iter().all(|a| a.nullable)
                };
                let types: Vec<String> = args.iter().map(|a| a.pg_type.clone()).collect();
                Some(ValueType {
                    pg_type: self.common_type(&types),
                    nullable,
                })
            }
            "nullif" => {
                let first_ty = args
                    .first()
                    .map(|a| a.pg_type.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                Some(ValueType {
                    pg_type: first_ty,
                    nullable: true,
                })
            }
            "greatest" | "least" => {
                let nullable = if args.is_empty() {
                    true
                } else {
                    args.iter().all(|a| a.nullable)
                };
                let types: Vec<String> = args.iter().map(|a| a.pg_type.clone()).collect();
                Some(ValueType {
                    pg_type: self.common_type(&types),
                    nullable,
                })
            }
            "now" | "clock_timestamp" | "statement_timestamp" | "transaction_timestamp" => {
                Some(ValueType {
                    pg_type: "timestamptz".to_string(),
                    nullable: false,
                })
            }
            "date_trunc" => {
                let res_type = match args.get(1).map(|a| a.pg_type.as_str()) {
                    Some("timestamp") => "timestamp".to_string(),
                    Some("interval") => "interval".to_string(),
                    _ => "timestamptz".to_string(),
                };
                Some(ValueType {
                    pg_type: res_type,
                    nullable: any_nullable,
                })
            }
            "random" => Some(ValueType {
                pg_type: "double precision".to_string(),
                nullable: false,
            }),
            "lower" | "upper" | "trim" | "btrim" | "ltrim" | "rtrim" | "concat" | "substring" => {
                Some(ValueType {
                    pg_type: "text".to_string(),
                    nullable: any_nullable,
                })
            }
            "length" | "char_length" => Some(ValueType {
                pg_type: "integer".to_string(),
                nullable: any_nullable,
            }),
            _ => None,
        }
    }

    pub fn infer_legacy_window_builtin(
        &self,
        name: &str,
        args: &[CallArgInfo],
        has_filter: bool,
        has_frame: bool,
    ) -> Option<ValueType> {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "row_number" | "rank" | "dense_rank" => Some(ValueType {
                pg_type: "bigint".to_string(),
                nullable: false,
            }),
            "ntile" => Some(ValueType {
                pg_type: "integer".to_string(),
                nullable: false,
            }),
            "percent_rank" | "cume_dist" => Some(ValueType {
                pg_type: "double precision".to_string(),
                nullable: false,
            }),
            "lag" | "lead" => {
                let (first_ty, first_null) = args
                    .first()
                    .map(|a| (a.pg_type.clone(), a.nullable))
                    .unwrap_or_else(|| ("unknown".to_string(), true));
                let nullable = match args.get(2) {
                    Some(default_arg) => first_null || default_arg.nullable,
                    None => true,
                };
                Some(ValueType {
                    pg_type: first_ty,
                    nullable,
                })
            }
            "first_value" | "last_value" => {
                let (first_ty, first_null) = args
                    .first()
                    .map(|a| (a.pg_type.clone(), a.nullable))
                    .unwrap_or_else(|| ("unknown".to_string(), true));
                Some(ValueType {
                    pg_type: first_ty,
                    nullable: first_null || has_frame,
                })
            }
            "nth_value" => {
                let first_ty = args
                    .first()
                    .map(|a| a.pg_type.clone())
                    .unwrap_or_else(|| "unknown".to_string());
                Some(ValueType {
                    pg_type: first_ty,
                    nullable: true,
                })
            }
            "count" => Some(ValueType {
                pg_type: "bigint".to_string(),
                nullable: false,
            }),
            "sum" | "avg" | "min" | "max" => {
                let (inner_ty, inner_null) = args
                    .first()
                    .map(|a| (a.pg_type.as_str(), a.nullable))
                    .unwrap_or(("unknown", true));
                let nullable = inner_null || has_filter || has_frame;
                let pg_type = match lower.as_str() {
                    "sum" => match inner_ty {
                        "smallint" | "integer" => "bigint".to_string(),
                        "bigint" => "numeric".to_string(),
                        other => other.to_string(),
                    },
                    "avg" => match inner_ty {
                        "smallint" | "integer" | "bigint" | "numeric" => "numeric".to_string(),
                        _ => "double precision".to_string(),
                    },
                    _ => inner_ty.to_string(),
                };
                Some(ValueType { pg_type, nullable })
            }
            _ => None,
        }
    }
}

fn compute_scalar_nullability(
    kind: ExternKind,
    strict: bool,
    ret_null: ReturnNullability,
    any_arg_nullable: bool,
    pos: CallPosition,
) -> bool {
    match kind {
        ExternKind::Agg => match ret_null {
            ReturnNullability::NonNull => false,
            ReturnNullability::Nullable => true,
            ReturnNullability::Default => match pos {
                CallPosition::Scalar {
                    has_group_by,
                    has_filter,
                } => any_arg_nullable || !has_group_by || has_filter,
                CallPosition::Window {
                    has_filter,
                    has_frame,
                } => any_arg_nullable || has_filter || has_frame,
                CallPosition::Table => true,
            },
        },
        ExternKind::Expr | ExternKind::Window => match ret_null {
            ReturnNullability::Nullable => true,
            ReturnNullability::NonNull => {
                if strict {
                    any_arg_nullable
                } else {
                    false
                }
            }
            ReturnNullability::Default => {
                if strict {
                    any_arg_nullable
                } else {
                    true
                }
            }
        },
        ExternKind::Fn => false,
    }
}
