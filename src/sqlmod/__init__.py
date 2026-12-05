"""sqlmod: Modular Postgres SQL compiler prototype."""

from sqlmod.ast_nodes import Definition, ImportItem, ImportStmt, Module, Param
from sqlmod.compiler import CompiledEntryPoint, Compiler
from sqlmod.dialect import SqlmodDialect, parse_sql_body
from sqlmod.errors import (
    CompileError,
    ParseError,
    ResolveError,
    Span,
    SqlmodError,
    TypeCheckError,
)
from sqlmod.parser import parse_module, parse_module_file
from sqlmod.resolver import ResolvedFn, ResolvedProject, resolve_project
from sqlmod.schema import ColumnSchema, Schema, TableSchema, load_schema, parse_schema
from sqlmod.types import (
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
    "SqlmodDialect",
    "SqlmodError",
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
