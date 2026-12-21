pub mod analysis;
pub mod ast;
pub mod codegen;
pub mod compiler;
pub mod config;
pub mod db;
pub mod diagnostic;
pub mod dialect;
pub mod init;
pub mod lexer;
pub mod lsp;
pub mod packages;
pub mod parser;
pub mod pg_catalog_data;
pub mod pg_snapshots;
pub mod resolver;
pub mod schema;
pub mod syntax;
pub mod term;
pub mod types;

pub use analysis::{
    Analysis, CompletionEntry, CompletionKind, GotoTarget, HoverInfo, SignatureHelpInfo,
    TextEditInfo, find_schema_sql,
};
pub use codegen::{CodegenOptions, TargetLang, generate};
pub use compiler::{CompiledEntryPoint, Compiler};
pub use config::{
    CURRENT_EDITION, DependencySpec, GenTargetConfig, PackageMeta, ProjectConfig,
    SUPPORTED_EDITIONS, find_config, load_config, parse_config, parse_dotenv_var,
    read_dotenv_var, resolve_database_url,
};
pub use db::{PullOptions, PullResult, pull_schema, pull_schema_async};
pub use diagnostic::{Diagnostic, Severity};
pub use dialect::{
    BaseTypeInfo, CallArgInfo, CallPosition, Dialect, ExternDecl, ExternKind, ExternParam,
    ExternReturn, ExternTableCol, ExternTypeDecl, RecordedExternCall, ResolvedExternCall,
    ReturnNullability, TypeCategory, TypeExpr, TypeParam, TypeParamConstraint, Volatility,
};
pub use init::{InitOptions, detect_defaults, render_sqlm_toml};
pub use packages::{
    FetchPolicy, LOCKFILE_VERSION, LockPackage, Lockfile, SyncResult, compute_content_hash,
    load_lockfile, packages_cache_dir, parse_lockfile, render_lockfile, sync_project,
    sync_project_with_cache, write_lockfile,
};
pub use parser::{ParseResult, parse_schema_sql, parse_sqlm};
pub use pg_snapshots::{
    BUNDLED_PG_SNAPSHOTS, BundledPgSnapshot, ParsedPgSnapshot, bundled_pg_versions,
    default_bundled_pg, parse_major_version, select_bundled_pg,
};
pub use resolver::{
    ImportSpecifier, PackageId, PackageInfo, ResolvedExternSet, ResolvedFn, ResolvedProject,
    TableLookup, fold_table_name, parse_import_specifier, resolve_project,
    resolve_project_with_config, resolve_project_with_options, resolve_project_with_overrides,
};
pub use schema::{ColumnSchema, Schema, TableSchema, load_schema, parse_schema};
pub use types::{ColumnType, RowType, Signature, TypeChecker, ValueType, normalize_pg_type};
