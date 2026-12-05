use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rowan::{NodeOrToken, TextRange};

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
    let mut errors = Vec::new();

    for child in parsed.syntax.children() {
        if child.kind() != SyntaxKind::CREATE_TABLE_STMT {
            continue;
        }
        let toks = non_trivia_tokens(&child);
        // CREATE TABLE <name> ...
        let (table_name, name_range) = match toks.get(2) {
            Some(t) => (t.text().trim_matches('"').to_string(), t.text_range()),
            None => continue,
        };

        // Check table-level PRIMARY KEY (col1, col2)
        let mut table_pk_cols: Vec<String> = Vec::new();
        for c in child.children() {
            if c.kind() == SyntaxKind::TABLE_CONSTRAINT {
                let ctoks = non_trivia_tokens(&c);
                if ctoks.iter().any(|t| t.kind() == SyntaxKind::PRIMARY_KW) {
                    let mut in_parens = false;
                    for t in ctoks {
                        match t.kind() {
                            SyntaxKind::L_PAREN => in_parens = true,
                            SyntaxKind::R_PAREN => in_parens = false,
                            _ if in_parens && t.kind().is_soft_ident() => {
                                table_pk_cols.push(t.text().trim_matches('"').to_string());
                            }
                            _ => {}
                        }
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
                Some(t) => t.text().trim_matches('"').to_string(),
                None => continue,
            };
            let type_sql = c
                .children()
                .find(|n| n.kind() == SyntaxKind::TYPE_REF)
                .map(|n| n.text().to_string().trim().to_string())
                .unwrap_or_else(|| "unknown".to_string());

            let is_pk = table_pk_cols.contains(&col_name)
                || ctoks.iter().any(|t| t.kind() == SyntaxKind::PRIMARY_KW);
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
                    range: child.text_range(),
                    name_range,
                },
            );
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    Ok(Schema { path: None, tables })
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
