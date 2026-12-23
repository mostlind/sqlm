use std::collections::{BTreeSet, HashMap, HashSet};

use rowan::TextRange;

use crate::compiler::CompiledEntryPoint;
use crate::diagnostic::Diagnostic;
use crate::dialect::Dialect;
use crate::types::{RowCardinality, RowType};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetLang {
    PythonAsyncpg,
    TypeScriptPg,
}

impl TargetLang {
    pub fn parse(lang: &str, driver: Option<&str>) -> Result<Self, String> {
        match (lang.to_ascii_lowercase().as_str(), driver.map(|d| d.to_ascii_lowercase()).as_deref()) {
            ("python" | "py", None | Some("asyncpg")) => Ok(Self::PythonAsyncpg),
            ("typescript" | "ts", None | Some("pg" | "node-postgres")) => Ok(Self::TypeScriptPg),
            (l, Some(d)) => Err(format!("Unsupported language/driver combination: {l} / {d}")),
            (l, None) => Err(format!("Unsupported target language '{l}' (expected 'python' or 'typescript')")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CodegenOptions {
    pub lang: TargetLang,
    pub type_overrides: HashMap<String, String>,
    pub extern_types: HashSet<String>,
}

impl CodegenOptions {
    pub fn new(lang: TargetLang) -> Self {
        Self {
            lang,
            type_overrides: HashMap::new(),
            extern_types: HashSet::new(),
        }
    }
}

pub fn generate(
    entries: &[CompiledEntryPoint],
    opts: &CodegenOptions,
) -> Result<String, Vec<Diagnostic>> {
    // Ensure entry point names are unique across the codegen target
    let mut seen: HashSet<&str> = HashSet::new();
    let mut errors: Vec<Diagnostic> = Vec::new();
    for e in entries {
        if !seen.insert(e.name.as_str()) {
            errors.push(
                Diagnostic::error(
                    format!("Duplicate entry point name '{}' across codegen target", e.name),
                    TextRange::default(),
                )
                .with_path(e.module_path.clone()),
            );
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut sorted: Vec<&CompiledEntryPoint> = entries.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(match opts.lang {
        TargetLang::PythonAsyncpg => {
            generate_python_asyncpg(&sorted, &opts.type_overrides, &opts.extern_types)
        }
        TargetLang::TypeScriptPg => {
            generate_typescript_pg(&sorted, &opts.type_overrides, &opts.extern_types)
        }
    })
}

fn to_pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|s| !s.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

fn to_camel_case(name: &str) -> String {
    let mut parts = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty());
    let Some(first) = parts.next() else {
        return "_col".to_string();
    };
    let mut out = first.to_ascii_lowercase();
    for part in parts {
        let mut chars = part.chars();
        if let Some(c) = chars.next() {
            out.push(c.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.as_bytes().first().is_some_and(|b| b.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

fn sanitize_python_ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }
    const PY_KEYWORDS: &[&str] = &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class",
        "continue", "def", "del", "elif", "else", "except", "finally", "for", "from", "global",
        "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise", "return",
        "try", "while", "with", "yield",
    ];
    if PY_KEYWORDS.contains(&out.as_str()) {
        out.push('_');
    }
    out
}

// =============================================================================
// Python (asyncpg) codegen
// =============================================================================

fn python_type(
    pg_type: &str,
    nullable: bool,
    extern_types: &HashSet<String>,
    overrides: &HashMap<String, String>,
    imports: &mut BTreeSet<&'static str>,
) -> String {
    Dialect::builtin_pg().python_type(pg_type, nullable, extern_types, overrides, imports)
}

fn escape_py_triple_quoted(sql: &str) -> String {
    sql.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"")
}

fn format_py_docstring(doc: &str) -> String {
    let trimmed = doc.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let escaped = escape_py_triple_quoted(trimmed);
    if !escaped.contains('\n') {
        format!("    \"\"\"{escaped}\"\"\"\n")
    } else {
        let mut out = String::new();
        let mut lines = escaped.lines();
        if let Some(first) = lines.next() {
            out.push_str(&format!("    \"\"\"{first}\n"));
        }
        for line in lines {
            if line.is_empty() {
                out.push('\n');
            } else {
                out.push_str(&format!("    {line}\n"));
            }
        }
        out.push_str("    \"\"\"\n");
        out
    }
}

fn format_ts_jsdoc(doc: &str) -> String {
    let trimmed = doc.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let escaped = trimmed.replace("*/", "*\\/");
    if !escaped.contains('\n') {
        format!("/** {escaped} */\n")
    } else {
        let mut out = String::from("/**\n");
        for line in escaped.lines() {
            if line.is_empty() {
                out.push_str(" *\n");
            } else {
                out.push_str(&format!(" * {line}\n"));
            }
        }
        out.push_str(" */\n");
        out
    }
}

fn generate_python_asyncpg(
    entries: &[&CompiledEntryPoint],
    overrides: &HashMap<String, String>,
    extern_types: &HashSet<String>,
) -> String {
    let mut extra_imports: BTreeSet<&'static str> = BTreeSet::new();
    let mut body = String::new();
    let mut needs_dataclass = false;

    for entry in entries {
        let sig = &entry.signature;
        let row_class = format!("{}Row", to_pascal_case(&entry.name));

        if let Some(RowType { columns, .. }) = &sig.returns {
            needs_dataclass = true;
            body.push_str("@dataclass(frozen=True)\n");
            body.push_str(&format!("class {row_class}:\n"));
            for col in columns {
                let ty = python_type(
                    &col.pg_type,
                    col.nullable,
                    extern_types,
                    overrides,
                    &mut extra_imports,
                );
                let field = sanitize_python_ident(&col.name);
                body.push_str(&format!("    {field}: {ty}\n"));
            }
            body.push_str("\n\n");
        }

        let mut param_sigs = vec!["conn: AsyncConnection".to_string()];
        let mut param_names = Vec::new();
        if !sig.params.is_empty() {
            param_sigs.push("*".to_string());
        }
        for p in &sig.params {
            let ty = python_type(
                &p.type_sql,
                p.nullable,
                extern_types,
                overrides,
                &mut extra_imports,
            );
            let default = if p.nullable { " = None" } else { "" };
            param_sigs.push(format!("{}: {ty}{default}", p.name));
            param_names.push(p.name.clone());
        }

        let ret_ty = match (&sig.returns, sig.cardinality) {
            (Some(_), RowCardinality::One) => row_class.clone(),
            (Some(_), RowCardinality::Optional) => format!("{row_class} | None"),
            (Some(_), _) => format!("list[{row_class}]"),
            (None, _) => "None".to_string(),
        };

        body.push_str(&format!(
            "async def {}({}) -> {ret_ty}:\n",
            entry.name,
            param_sigs.join(", ")
        ));
        if let Some(doc) = &entry.doc {
            body.push_str(&format_py_docstring(doc));
        }
        body.push_str(&format!(
            "    sql = \"\"\"{}\"\"\"\n",
            escape_py_triple_quoted(&entry.sql)
        ));

        let call_args = if param_names.is_empty() {
            "sql".to_string()
        } else {
            format!("sql, {}", param_names.join(", "))
        };

        if let Some(RowType { columns, .. }) = &sig.returns {
            match sig.cardinality {
                RowCardinality::One => {
                    body.push_str(&format!("    row = await conn.fetchrow({call_args})\n"));
                    body.push_str("    assert row is not None\n");
                    body.push_str(&format!("    return {row_class}(\n"));
                    for col in columns {
                        let field = sanitize_python_ident(&col.name);
                        body.push_str(&format!("        {field}=row[\"{}\"],\n", col.name));
                    }
                    body.push_str("    )\n\n\n");
                }
                RowCardinality::Optional => {
                    body.push_str(&format!("    row = await conn.fetchrow({call_args})\n"));
                    body.push_str("    if row is None:\n");
                    body.push_str("        return None\n");
                    body.push_str(&format!("    return {row_class}(\n"));
                    for col in columns {
                        let field = sanitize_python_ident(&col.name);
                        body.push_str(&format!("        {field}=row[\"{}\"],\n", col.name));
                    }
                    body.push_str("    )\n\n\n");
                }
                RowCardinality::Many | RowCardinality::Void => {
                    body.push_str(&format!("    rows = await conn.fetch({call_args})\n"));
                    body.push_str("    return [\n");
                    body.push_str(&format!("        {row_class}(\n"));
                    for col in columns {
                        let field = sanitize_python_ident(&col.name);
                        body.push_str(&format!("            {field}=row[\"{}\"],\n", col.name));
                    }
                    body.push_str("        )\n");
                    body.push_str("        for row in rows\n");
                    body.push_str("    ]\n\n\n");
                }
            }
        } else {
            body.push_str(&format!("    await conn.execute({call_args})\n\n\n"));
        }
    }

    let mut out = String::new();
    out.push_str("# Code generated by sqlm. DO NOT EDIT.\n");
    out.push_str("from __future__ import annotations\n\n");
    if needs_dataclass {
        out.push_str("from dataclasses import dataclass\n");
    }
    for imp in &extra_imports {
        out.push_str(imp);
        out.push('\n');
    }
    out.push_str("from typing import Any, Protocol, Sequence\n\n\n");
    out.push_str("class AsyncConnection(Protocol):\n");
    out.push_str("    async def fetch(self, query: str, *args: Any) -> Sequence[Any]: ...\n");
    out.push_str("    async def fetchrow(self, query: str, *args: Any) -> Any: ...\n");
    out.push_str("    async def execute(self, query: str, *args: Any) -> str: ...\n\n\n");
    out.push_str(body.trim_end());
    out.push('\n');
    out
}

// =============================================================================
// TypeScript (node-postgres / pg) codegen
// =============================================================================

fn ts_type(
    pg_type: &str,
    nullable: bool,
    extern_types: &HashSet<String>,
    overrides: &HashMap<String, String>,
) -> String {
    Dialect::builtin_pg().ts_type(pg_type, nullable, extern_types, overrides)
}

fn escape_ts_template(sql: &str) -> String {
    sql.replace('\\', "\\\\")
        .replace('`', "\\`")
        .replace("${", "\\${")
}

fn generate_typescript_pg(
    entries: &[&CompiledEntryPoint],
    overrides: &HashMap<String, String>,
    extern_types: &HashSet<String>,
) -> String {
    let mut out = String::new();
    out.push_str("// Code generated by sqlm. DO NOT EDIT.\n\n");
    out.push_str("export interface QueryResult<R = Record<string, unknown>> {\n");
    out.push_str("  rows: R[];\n");
    out.push_str("}\n\n");
    out.push_str("export interface Queryable {\n");
    out.push_str("  query<R = Record<string, unknown>>(text: string, values?: unknown[]): Promise<QueryResult<R>>;\n");
    out.push_str("}\n\n");

    for entry in entries {
        let sig = &entry.signature;
        let fn_name = to_camel_case(&entry.name);
        let row_iface = format!("{}Row", to_pascal_case(&entry.name));

        if let Some(RowType { columns, .. }) = &sig.returns {
            out.push_str(&format!("export interface {row_iface} {{\n"));
            for col in columns {
                let field = to_camel_case(&col.name);
                let ty = ts_type(&col.pg_type, col.nullable, extern_types, overrides);
                out.push_str(&format!("  {field}: {ty};\n"));
            }
            out.push_str("}\n\n");
        }

        let params_sig = if sig.params.is_empty() {
            "db: Queryable".to_string()
        } else {
            let fields = sig
                .params
                .iter()
                .map(|p| {
                    let field = to_camel_case(&p.name);
                    let ty = ts_type(&p.type_sql, p.nullable, extern_types, overrides);
                    format!("{field}: {ty}")
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("db: Queryable, args: {{ {fields} }}")
        };

        let ret_ty = match (&sig.returns, sig.cardinality) {
            (Some(_), RowCardinality::One) => format!("Promise<{row_iface}>"),
            (Some(_), RowCardinality::Optional) => format!("Promise<{row_iface} | null>"),
            (Some(_), _) => format!("Promise<{row_iface}[]>"),
            (None, _) => "Promise<void>".to_string(),
        };

        if let Some(doc) = &entry.doc {
            out.push_str(&format_ts_jsdoc(doc));
        }
        out.push_str(&format!(
            "export async function {fn_name}({params_sig}): {ret_ty} {{\n"
        ));
        out.push_str(&format!(
            "  const sql = `{}`;\n",
            escape_ts_template(&entry.sql)
        ));

        let values_arg = if sig.params.is_empty() {
            String::new()
        } else {
            let vals = sig
                .params
                .iter()
                .map(|p| format!("args.{}", to_camel_case(&p.name)))
                .collect::<Vec<_>>()
                .join(", ");
            format!(", [{vals}]")
        };

        if let Some(RowType { columns, .. }) = &sig.returns {
            out.push_str(&format!(
                "  const res = await db.query<Record<string, unknown>>(sql{values_arg});\n"
            ));
            match sig.cardinality {
                RowCardinality::One => {
                    out.push_str("  const row = res.rows[0];\n");
                    out.push_str(&format!(
                        "  if (!row) {{\n    throw new Error(\"Expected 1 row from {fn_name}, got 0\");\n  }}\n"
                    ));
                    out.push_str("  return {\n");
                    for col in columns {
                        let field = to_camel_case(&col.name);
                        let ty = ts_type(&col.pg_type, col.nullable, extern_types, overrides);
                        out.push_str(&format!("    {field}: row[\"{}\"] as {ty},\n", col.name));
                    }
                    out.push_str("  };\n");
                }
                RowCardinality::Optional => {
                    out.push_str("  const row = res.rows[0];\n");
                    out.push_str("  if (!row) {\n    return null;\n  }\n");
                    out.push_str("  return {\n");
                    for col in columns {
                        let field = to_camel_case(&col.name);
                        let ty = ts_type(&col.pg_type, col.nullable, extern_types, overrides);
                        out.push_str(&format!("    {field}: row[\"{}\"] as {ty},\n", col.name));
                    }
                    out.push_str("  };\n");
                }
                RowCardinality::Many | RowCardinality::Void => {
                    out.push_str("  return res.rows.map((row) => ({\n");
                    for col in columns {
                        let field = to_camel_case(&col.name);
                        let ty = ts_type(&col.pg_type, col.nullable, extern_types, overrides);
                        out.push_str(&format!("    {field}: row[\"{}\"] as {ty},\n", col.name));
                    }
                    out.push_str("  }));\n");
                }
            }
        } else {
            out.push_str(&format!("  await db.query(sql{values_arg});\n"));
        }

        out.push_str("}\n\n");
    }

    out
}
