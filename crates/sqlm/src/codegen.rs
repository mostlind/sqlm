use std::collections::{BTreeSet, HashMap, HashSet};

use rowan::TextRange;

use crate::compiler::CompiledEntryPoint;
use crate::diagnostic::Diagnostic;
use crate::types::{RowType, normalize_pg_type};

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
}

impl CodegenOptions {
    pub fn new(lang: TargetLang) -> Self {
        Self {
            lang,
            type_overrides: HashMap::new(),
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
        TargetLang::PythonAsyncpg => generate_python_asyncpg(&sorted, &opts.type_overrides),
        TargetLang::TypeScriptPg => generate_typescript_pg(&sorted, &opts.type_overrides),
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
    let mut parts = name.split('_').filter(|s| !s.is_empty());
    let Some(first) = parts.next() else {
        return String::new();
    };
    let mut out = first.to_ascii_lowercase();
    for part in parts {
        let mut chars = part.chars();
        if let Some(c) = chars.next() {
            out.push(c.to_ascii_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

// =============================================================================
// Python (asyncpg) codegen
// =============================================================================

fn python_type(
    pg_type: &str,
    nullable: bool,
    overrides: &HashMap<String, String>,
    imports: &mut BTreeSet<&'static str>,
) -> String {
    let norm = normalize_pg_type(pg_type);
    let base = if let Some(custom) = overrides.get(&norm) {
        custom.clone()
    } else {
        match norm.as_str() {
            "bigint" | "integer" | "smallint" => "int".to_string(),
            "numeric" => {
                imports.insert("from decimal import Decimal");
                "Decimal".to_string()
            }
            "real" | "double precision" => "float".to_string(),
            "text" => "str".to_string(),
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
            "json" | "jsonb" | _ => "Any".to_string(),
        }
    };
    if nullable {
        format!("{base} | None")
    } else {
        base
    }
}

fn escape_py_triple_quoted(sql: &str) -> String {
    sql.replace('\\', "\\\\").replace("\"\"\"", "\\\"\\\"\\\"")
}

fn generate_python_asyncpg(
    entries: &[&CompiledEntryPoint],
    overrides: &HashMap<String, String>,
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
                let ty = python_type(&col.pg_type, col.nullable, overrides, &mut extra_imports);
                body.push_str(&format!("    {}: {ty}\n", col.name));
            }
            body.push_str("\n\n");
        }

        let mut param_sigs = vec!["conn: AsyncConnection".to_string()];
        let mut param_names = Vec::new();
        for p in &sig.params {
            let ty = python_type(&p.type_sql, p.nullable, overrides, &mut extra_imports);
            param_sigs.push(format!("{}: {ty}", p.name));
            param_names.push(p.name.clone());
        }

        let ret_ty = match &sig.returns {
            Some(_) => format!("list[{row_class}]"),
            None => "None".to_string(),
        };

        body.push_str(&format!(
            "async def {}({}) -> {ret_ty}:\n",
            entry.name,
            param_sigs.join(", ")
        ));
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
            body.push_str(&format!("    rows = await conn.fetch({call_args})\n"));
            body.push_str("    return [\n");
            body.push_str(&format!("        {row_class}(\n"));
            for col in columns {
                body.push_str(&format!("            {}=row[\"{}\"],\n", col.name, col.name));
            }
            body.push_str("        )\n");
            body.push_str("        for row in rows\n");
            body.push_str("    ]\n\n\n");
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
    out.push_str("    async def execute(self, query: str, *args: Any) -> str: ...\n\n\n");
    out.push_str(body.trim_end());
    out.push('\n');
    out
}

// =============================================================================
// TypeScript (node-postgres / pg) codegen
// =============================================================================

fn ts_type(pg_type: &str, nullable: bool, overrides: &HashMap<String, String>) -> String {
    let norm = normalize_pg_type(pg_type);
    let base = if let Some(custom) = overrides.get(&norm) {
        custom.clone()
    } else {
        match norm.as_str() {
            "bigint" => "string".to_string(),
            "integer" | "smallint" | "real" | "double precision" => "number".to_string(),
            "numeric" => "string".to_string(),
            "text" | "uuid" | "time" | "timetz" | "interval" => "string".to_string(),
            "boolean" => "boolean".to_string(),
            "date" | "timestamptz" | "timestamp" => "Date".to_string(),
            "bytea" => "Uint8Array".to_string(),
            "json" | "jsonb" | _ => "unknown".to_string(),
        }
    };
    if nullable {
        format!("{base} | null")
    } else {
        base
    }
}

fn escape_ts_template(sql: &str) -> String {
    sql.replace('\\', "\\\\")
        .replace('`', "\\`")
        .replace("${", "\\${")
}

fn generate_typescript_pg(
    entries: &[&CompiledEntryPoint],
    overrides: &HashMap<String, String>,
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
                let ty = ts_type(&col.pg_type, col.nullable, overrides);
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
                    let ty = ts_type(&p.type_sql, p.nullable, overrides);
                    format!("{field}: {ty}")
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("db: Queryable, args: {{ {fields} }}")
        };

        let ret_ty = match &sig.returns {
            Some(_) => format!("Promise<{row_iface}[]>"),
            None => "Promise<void>".to_string(),
        };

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
            out.push_str("  return res.rows.map((row) => ({\n");
            for col in columns {
                let field = to_camel_case(&col.name);
                let ty = ts_type(&col.pg_type, col.nullable, overrides);
                out.push_str(&format!("    {field}: row[\"{}\"] as {ty},\n", col.name));
            }
            out.push_str("  }));\n");
        } else {
            out.push_str(&format!("  await db.query(sql{values_arg});\n"));
        }

        out.push_str("}\n\n");
    }

    out
}
