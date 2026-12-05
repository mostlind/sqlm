from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path

import sqlglot
from sqlglot import exp

from sqlmod.errors import ParseError


@dataclass(frozen=True)
class ColumnSchema:
    name: str
    type_sql: str
    nullable: bool
    primary_key: bool = False


@dataclass(frozen=True)
class TableSchema:
    name: str
    columns: dict[str, ColumnSchema]


@dataclass(frozen=True)
class Schema:
    tables: dict[str, TableSchema]

    def to_sqlglot_schema(self) -> dict[str, dict[str, str]]:
        return {
            tname: {cname: col.type_sql for cname, col in table.columns.items()}
            for tname, table in self.tables.items()
        }


def parse_schema(ddl: str) -> Schema:
    tables: dict[str, TableSchema] = {}
    statements = sqlglot.parse(ddl, read="postgres")
    for stmt in statements:
        if stmt is None:
            continue
        if not isinstance(stmt, exp.Create) or stmt.args.get("kind") != "TABLE":
            continue
        schema_expr = stmt.this
        if not isinstance(schema_expr, exp.Schema) or not isinstance(
            schema_expr.this, exp.Table
        ):
            continue
        table_name = schema_expr.this.name
        table_pk_cols: set[str] = set()
        for item in schema_expr.expressions:
            if isinstance(item, exp.PrimaryKey):
                for pk_col in item.expressions:
                    table_pk_cols.add(pk_col.name)

        columns: dict[str, ColumnSchema] = {}
        for item in schema_expr.expressions:
            if not isinstance(item, exp.ColumnDef):
                continue
            col_name = item.name
            col_type = item.kind.sql(dialect="postgres") if item.kind else "unknown"
            is_pk = col_name in table_pk_cols
            is_not_null = False
            for constraint in item.constraints:
                kind = constraint.kind
                if isinstance(kind, exp.PrimaryKeyColumnConstraint):
                    is_pk = True
                    is_not_null = True
                elif isinstance(kind, exp.NotNullColumnConstraint):
                    if not kind.args.get("allow_null"):
                        is_not_null = True
            nullable = not (is_pk or is_not_null)
            columns[col_name] = ColumnSchema(
                name=col_name,
                type_sql=col_type,
                nullable=nullable,
                primary_key=is_pk,
            )

        if table_name in tables:
            raise ParseError(f"Duplicate table '{table_name}' in schema.sql")
        tables[table_name] = TableSchema(name=table_name, columns=columns)

    return Schema(tables=tables)


def load_schema(path: Path) -> Schema:
    return parse_schema(path.read_text(encoding="utf-8"))
