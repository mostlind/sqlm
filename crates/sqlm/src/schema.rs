use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rowan::{NodeOrToken, TextRange};

use crate::ast::ident_text;
use crate::diagnostic::Diagnostic;
use crate::parser::parse_schema_sql;
use crate::syntax::{SyntaxKind, SyntaxNode, SyntaxToken};

#[derive(Debug, Clone)]
pub struct ColumnSchema {
    pub name: String,
    pub type_sql: String,
    pub nullable: bool,
    pub primary_key: bool,
}

#[derive(Debug, Clone)]
pub struct TableSchema {
    pub name: String,
    pub columns: Vec<ColumnSchema>,
    /// Primary key and UNIQUE constraint column sets (each non-empty).
    pub unique_keys: Vec<Vec<String>>,
    pub range: TextRange,
    pub name_range: TextRange,
}

impl TableSchema {
    pub fn get_column(&self, name: &str) -> Option<&ColumnSchema> {
        self.columns.iter().find(|c| c.name == name)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Schema {
    pub path: Option<PathBuf>,
    pub tables: BTreeMap<String, TableSchema>,
    /// Postgres `CREATE DOMAIN <name> AS <base_type>` mappings (case-folded).
    pub domains: BTreeMap<String, String>,
}

impl Schema {
    /// Look up a table by exact name, falling back across the default `public` schema
    /// (`public.users` <-> `users`). Non-`public` schemas always require qualification.
    pub fn get_table(&self, name: &str) -> Option<&TableSchema> {
        if let Some(tbl) = self.tables.get(name) {
            return Some(tbl);
        }
        if let Some(bare) = name.strip_prefix("public.") {
            return self.tables.get(bare);
        }
        if !name.contains('.') {
            return self.tables.get(&format!("public.{name}"));
        }
        None
    }

    pub fn contains_table(&self, name: &str) -> bool {
        self.get_table(name).is_some()
    }

    /// Resolve a domain name (if declared via `CREATE DOMAIN`) to its underlying base type,
    /// preserving any trailing array dimensions (e.g. `email[]` -> `text[]`).
    pub fn resolve_domain(&self, raw_type: &str) -> String {
        let (base, dims) = crate::dialect::split_array_suffix(raw_type);
        let mut cur = base.trim().to_string();
        for _ in 0..8 {
            let key = cur.to_ascii_lowercase();
            if let Some(next) = self.domains.get(&key) {
                cur = next.clone();
                continue;
            }
            if let Some(bare) = key.strip_prefix("public.") {
                if let Some(next) = self.domains.get(bare) {
                    cur = next.clone();
                    continue;
                }
            } else if !key.contains('.') {
                if let Some(next) = self.domains.get(&format!("public.{key}")) {
                    cur = next.clone();
                    continue;
                }
            }
            break;
        }
        if dims == 0 {
            cur
        } else {
            format!("{cur}{}", "[]".repeat(dims))
        }
    }
}

fn non_trivia_tokens(node: &SyntaxNode) -> Vec<SyntaxToken> {
    node.children_with_tokens()
        .filter_map(|el| match el {
            NodeOrToken::Token(t) if !t.kind().is_trivia() => Some(t),
            _ => None,
        })
        .collect()
}

pub fn parse_schema(ddl: &str) -> Result<Schema, Vec<Diagnostic>> {
    let parsed = parse_schema_sql(ddl);
    if !parsed.errors.is_empty() {
        return Err(parsed.errors);
    }

    let mut tables = BTreeMap::new();
    let mut domains = BTreeMap::new();
    let mut errors = Vec::new();

    for child in parsed.syntax.children() {
        if child.kind() == SyntaxKind::CREATE_DOMAIN_STMT {
            let toks = non_trivia_tokens(&child);
            let domain_name = match (toks.get(2), toks.get(3), toks.get(4)) {
                (Some(s), Some(dot), Some(t)) if dot.kind() == SyntaxKind::DOT => {
                    format!("{}.{}", ident_text(s), ident_text(t))
                }
                (Some(t), _, _) => ident_text(t),
                _ => continue,
            };
            if let Some(ty) = child
                .children()
                .find(|n| n.kind() == SyntaxKind::TYPE_REF)
                .map(|n| n.text().to_string().trim().to_string())
            {
                domains.insert(domain_name, ty);
            }
            continue;
        }
        if child.kind() != SyntaxKind::CREATE_TABLE_STMT {
            continue;
        }
        let toks = non_trivia_tokens(&child);
        // CREATE TABLE [IF NOT EXISTS] [<schema>.]<name> ...
        let mut name_idx = 2usize;
        if toks
            .get(name_idx)
            .is_some_and(|t| t.text().eq_ignore_ascii_case("if"))
        {
            name_idx += 1;
            if toks
                .get(name_idx)
                .is_some_and(|t| t.kind() == SyntaxKind::NOT_KW)
            {
                name_idx += 1;
            }
            if toks
                .get(name_idx)
                .is_some_and(|t| t.kind() == SyntaxKind::EXISTS_KW)
            {
                name_idx += 1;
            }
        }
        let (table_name, name_range) = match (
            toks.get(name_idx),
            toks.get(name_idx + 1),
            toks.get(name_idx + 2),
        ) {
            (Some(s), Some(dot), Some(t)) if dot.kind() == SyntaxKind::DOT => (
                format!("{}.{}", ident_text(s), ident_text(t)),
                TextRange::new(s.text_range().start(), t.text_range().end()),
            ),
            (Some(t), _, _) => (ident_text(t), t.text_range()),
            _ => continue,
        };

        // Check table-level PRIMARY KEY (col1, col2) and UNIQUE (col1, col2)
        let mut table_pk_cols: Vec<String> = Vec::new();
        let mut unique_keys: Vec<Vec<String>> = Vec::new();
        for c in child.children() {
            if c.kind() == SyntaxKind::TABLE_CONSTRAINT {
                let ctoks = non_trivia_tokens(&c);
                let is_pk_constraint = ctoks.iter().any(|t| t.kind() == SyntaxKind::PRIMARY_KW);
                let is_unique_constraint = ctoks.iter().any(|t| t.kind() == SyntaxKind::UNIQUE_KW);
                if is_pk_constraint || is_unique_constraint {
                    let mut in_parens = false;
                    let mut key_cols = Vec::new();
                    for t in ctoks {
                        match t.kind() {
                            SyntaxKind::L_PAREN => in_parens = true,
                            SyntaxKind::R_PAREN => in_parens = false,
                            _ if in_parens && t.kind().is_soft_ident() => {
                                key_cols.push(ident_text(&t));
                            }
                            _ => {}
                        }
                    }
                    if is_pk_constraint {
                        table_pk_cols.extend(key_cols.iter().cloned());
                    }
                    if !key_cols.is_empty() && !unique_keys.contains(&key_cols) {
                        unique_keys.push(key_cols);
                    }
                }
            }
        }

        let mut columns = Vec::new();
        for c in child.children() {
            if c.kind() != SyntaxKind::COLUMN_DEF {
                continue;
            }
            let ctoks = non_trivia_tokens(&c);
            let col_name = match ctoks.first() {
                Some(t) => ident_text(t),
                None => continue,
            };
            let type_sql = c
                .children()
                .find(|n| n.kind() == SyntaxKind::TYPE_REF)
                .map(|n| n.text().to_string().trim().to_string())
                .unwrap_or_else(|| "unknown".to_string());

            let col_is_pk = ctoks.iter().any(|t| t.kind() == SyntaxKind::PRIMARY_KW);
            let col_is_unique = ctoks.iter().any(|t| t.kind() == SyntaxKind::UNIQUE_KW);
            let is_pk = table_pk_cols.contains(&col_name) || col_is_pk;
            if col_is_pk || col_is_unique {
                let single = vec![col_name.clone()];
                if !unique_keys.contains(&single) {
                    unique_keys.push(single);
                }
            }
            let has_not_null = ctoks
                .windows(2)
                .any(|w| w[0].kind() == SyntaxKind::NOT_KW && w[1].kind() == SyntaxKind::NULL_KW);
            let nullable = !(is_pk || has_not_null);

            columns.push(ColumnSchema {
                name: col_name,
                type_sql,
                nullable,
                primary_key: is_pk,
            });
        }

        if tables.contains_key(&table_name) {
            errors.push(Diagnostic::error(
                format!("Duplicate table '{table_name}' in schema.sql"),
                child.text_range(),
            ));
        } else {
            tables.insert(
                table_name.clone(),
                TableSchema {
                    name: table_name,
                    columns,
                    unique_keys,
                    range: child.text_range(),
                    name_range,
                },
            );
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(Schema {
        path: None,
        tables,
        domains,
    })
}

pub fn load_schema(path: &Path) -> Result<Schema, Vec<Diagnostic>> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let ddl = std::fs::read_to_string(&canonical).map_err(|e| {
        vec![Diagnostic::error(
            format!("Failed to read schema '{}': {e}", path.display()),
            rowan::TextRange::default(),
        )]
    })?;
    let mut schema = parse_schema(&ddl)?;
    schema.path = Some(canonical);
    Ok(schema)
}
