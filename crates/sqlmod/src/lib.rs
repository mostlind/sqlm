pub mod analysis;
pub mod ast;
pub mod codegen;
pub mod compiler;
pub mod config;
pub mod diagnostic;
pub mod lexer;
pub mod lsp;
pub mod parser;
pub mod resolver;
pub mod schema;
pub mod syntax;
pub mod types;

pub use analysis::{
    Analysis, CompletionEntry, CompletionKind, GotoTarget, HoverInfo, SignatureHelpInfo,
    TextEditInfo, find_schema_sql,
};
pub use codegen::{CodegenOptions, TargetLang, generate};
pub use compiler::{CompiledEntryPoint, Compiler};
pub use config::{GenTargetConfig, ProjectConfig, find_config, load_config, parse_config};
pub use diagnostic::{Diagnostic, Severity};
pub use parser::{ParseResult, parse_schema_sql, parse_sqlm};
pub use resolver::{ResolvedProject, resolve_project, resolve_project_with_overrides};
pub use schema::{ColumnSchema, Schema, TableSchema, load_schema, parse_schema};
pub use types::{ColumnType, RowType, Signature, TypeChecker, ValueType, normalize_pg_type};
