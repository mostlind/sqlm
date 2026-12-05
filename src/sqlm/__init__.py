"""sqlm: Modular Postgres SQL compiler prototype."""

from sqlm.ast_nodes import Definition, ImportItem, ImportStmt, Module, Param
from sqlm.compiler import CompiledEntryPoint, Compiler
from sqlm.dialect import SqlmDialect, parse_sql_body
from sqlm.errors import (
    CompileError,
    ParseError,
    ResolveError,
    Span,
    SqlmError,
    TypeCheckError,
)
from sqlm.parser import parse_module, parse_module_file
from sqlm.resolver import ResolvedFn, ResolvedProject, resolve_project
from sqlm.schema import ColumnSchema, Schema, TableSchema, load_schema, parse_schema
from sqlm.types import (
    ColumnType,
    RowType,
    Signature,
    TypeChecker,
    ValueType,
    normalize_pg_type,
)

__all__ = [
    "ColumnSchema",
    "ColumnType",
    "CompileError",
    "CompiledEntryPoint",
    "Compiler",
    "Definition",
    "ImportItem",
    "ImportStmt",
    "Module",
    "Param",
    "ParseError",
    "ResolveError",
    "ResolvedFn",
    "ResolvedProject",
    "RowType",
    "Schema",
    "Signature",
    "Span",
    "SqlmDialect",
    "SqlmError",
    "TableSchema",
    "TypeCheckError",
    "TypeChecker",
    "ValueType",
    "load_schema",
    "normalize_pg_type",
    "parse_module",
    "parse_module_file",
    "parse_schema",
    "parse_sql_body",
    "resolve_project",
]
