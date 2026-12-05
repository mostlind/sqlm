from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import Literal

from sqlglot import exp

from sqlmod.ast_nodes import Definition, Param
from sqlmod.compiler import _call_args, _call_name
from sqlmod.errors import ResolveError, TypeCheckError
from sqlmod.resolver import POSTGRES_SRFS, ResolvedProject

_TYPE_ALIASES: dict[str, str] = {
    "int8": "bigint",
    "bigint": "bigint",
    "int4": "integer",
    "int": "integer",
    "integer": "integer",
    "int2": "smallint",
    "smallint": "smallint",
    "decimal": "numeric",
    "numeric": "numeric",
    "float8": "double precision",
    "double precision": "double precision",
    "double": "double precision",
    "float4": "real",
    "real": "real",
    "float": "double precision",
    "text": "text",
    "varchar": "text",
    "character varying": "text",
    "char": "text",
    "character": "text",
    "bool": "boolean",
    "boolean": "boolean",
    "date": "date",
    "timestamptz": "timestamptz",
    "timestamp with time zone": "timestamptz",
    "timestamp": "timestamp",
    "timestamp without time zone": "timestamp",
    "time": "time",
    "timetz": "timetz",
    "time with time zone": "timetz",
    "interval": "interval",
    "uuid": "uuid",
    "json": "json",
    "jsonb": "jsonb",
    "bytea": "bytea",
}

_NUMERIC_RANK: dict[str, int] = {
    "smallint": 1,
    "integer": 2,
    "bigint": 3,
    "numeric": 4,
    "real": 5,
    "double precision": 6,
}

_STRING_LITERAL_COERCIBLE: frozenset[str] = frozenset(
    {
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
        "boolean",
        "bytea",
    }
)


def normalize_pg_type(raw: str) -> str:
    cleaned = " ".join(raw.strip().lower().split())
    # Strip precision/scale like numeric(10, 2) or varchar(255)
    if "(" in cleaned and cleaned.endswith(")"):
        base = cleaned.split("(", 1)[0].strip()
        if base in _TYPE_ALIASES:
            return _TYPE_ALIASES[base]
    return _TYPE_ALIASES.get(cleaned, cleaned)


@dataclass(frozen=True)
class ValueType:
    pg_type: str
    nullable: bool

    def format(self) -> str:
        suffix = "?" if self.nullable else "!"
        return f"{self.pg_type}{suffix}"


@dataclass(frozen=True)
class ColumnType:
    name: str
    pg_type: str
    nullable: bool

    @property
    def value_type(self) -> ValueType:
        return ValueType(pg_type=self.pg_type, nullable=self.nullable)

    def format(self) -> str:
        suffix = "?" if self.nullable else "!"
        return f"{self.name} {self.pg_type}{suffix}"


@dataclass(frozen=True)
class RowType:
    columns: tuple[ColumnType, ...]

    def get(self, name: str) -> ColumnType | None:
        for col in self.columns:
            if col.name == name:
                return col
        return None

    def as_nullable(self) -> RowType:
        return RowType(
            columns=tuple(
                ColumnType(c.name, c.pg_type, nullable=True) for c in self.columns
            )
        )

    def format(self) -> str:
        inner = ", ".join(c.format() for c in self.columns)
        return "{" + inner + "}"


@dataclass(frozen=True)
class Signature:
    kind: Literal["fn", "query", "mut"]
    name: str
    params: tuple[Param, ...]
    returns: RowType | None  # None means void (mut without RETURNING)

    def format(self) -> str:
        params_str = ", ".join(
            f"${p.name} {normalize_pg_type(p.type_sql)}{'?' if p.nullable else ''}"
            for p in self.params
        )
        ret_str = self.returns.format() if self.returns is not None else "void"
        return f"{self.name}({params_str}) → {ret_str}"


def _types_compatible(actual: str, expected: str, *, is_string_literal: bool) -> bool:
    a = normalize_pg_type(actual)
    e = normalize_pg_type(expected)
    if a == e or a == "unknown" or e == "unknown":
        return True
    if is_string_literal and e in _STRING_LITERAL_COERCIBLE:
        return True
    # Numeric widening
    if a in _NUMERIC_RANK and e in _NUMERIC_RANK:
        return _NUMERIC_RANK[a] <= _NUMERIC_RANK[e]
    # date -> timestamp / timestamptz
    if a == "date" and e in ("timestamp", "timestamptz"):
        return True
    if a == "timestamp" and e == "timestamptz":
        return True
    return False


def _promote_numeric(a: str, b: str) -> str:
    na, nb = normalize_pg_type(a), normalize_pg_type(b)
    if na == nb:
        return na
    if na in _NUMERIC_RANK and nb in _NUMERIC_RANK:
        return na if _NUMERIC_RANK[na] >= _NUMERIC_RANK[nb] else nb
    if na == "unknown":
        return nb
    if nb == "unknown":
        return na
    return na


def _common_type(types: list[str]) -> str:
    concrete = [
        normalize_pg_type(t) for t in types if normalize_pg_type(t) != "unknown"
    ]
    if not concrete:
        return "unknown"
    acc = concrete[0]
    for t in concrete[1:]:
        acc = _promote_numeric(acc, t)
    return acc


def _join_side(join: exp.Join) -> str:
    """Classify join as INNER, LEFT, RIGHT, FULL, or CROSS."""
    side = (join.side or "").upper()
    kind = (join.kind or "").upper()
    if side == "LEFT":
        return "LEFT"
    if side == "RIGHT":
        return "RIGHT"
    if side == "FULL":
        return "FULL"
    if kind == "CROSS":
        return "CROSS"
    return "INNER"


class _Scope:
    """In-scope relations (alias -> RowType) and CTEs for a single query block."""

    def __init__(
        self,
        params: dict[str, ValueType],
        ctes: dict[str, RowType] | None = None,
        relations: list[tuple[str, RowType]] | None = None,
        parent: _Scope | None = None,
    ) -> None:
        self.params = params
        self.ctes: dict[str, RowType] = dict(ctes or {})
        self.relations: list[tuple[str, RowType]] = list(relations or [])
        self.parent = parent

    def get_cte(self, name: str) -> RowType | None:
        if name in self.ctes:
            return self.ctes[name]
        return self.parent.get_cte(name) if self.parent else None

    def get_relation(self, alias: str) -> RowType | None:
        for rel_alias, row in self.relations:
            if rel_alias == alias:
                return row
        return self.parent.get_relation(alias) if self.parent else None

    def resolve_column(self, col: exp.Column) -> ValueType:
        col_name = col.name
        tbl_name = col.table

        if tbl_name:
            row = self.get_relation(tbl_name)
            if row is None:
                raise TypeCheckError(f"Unknown table or alias '{tbl_name}'")
            found = row.get(col_name)
            if found is None:
                raise TypeCheckError(f"Unknown column '{col_name}' on '{tbl_name}'")
            return found.value_type

        matches: list[tuple[str, ColumnType]] = []
        for rel_alias, row in self.relations:
            found = row.get(col_name)
            if found is not None:
                matches.append((rel_alias, found))
        if len(matches) == 1:
            return matches[0][1].value_type
        if len(matches) > 1:
            sources = ", ".join(m[0] for m in matches)
            raise TypeCheckError(
                f"Ambiguous column '{col_name}' (present in: {sources})"
            )
        if self.parent is not None:
            return self.parent.resolve_column(col)
        raise TypeCheckError(f"Unknown column '{col_name}'")


class TypeChecker:
    def __init__(self, project: ResolvedProject) -> None:
        self.project = project
        self._cache: dict[tuple[Path, str], Signature] = {}
        self._in_progress: set[tuple[Path, str]] = set()

    def infer_definition(self, module_path: Path, name: str) -> Signature:
        resolved = module_path.resolve()
        key = (resolved, name)
        if key in self._cache:
            return self._cache[key]
        if key in self._in_progress:
            raise TypeCheckError(f"Recursive function '{name}' is not supported")

        mod = self.project.modules[resolved]
        defn = mod.by_name[name]
        self._in_progress.add(key)
        try:
            sig = self._check_definition(resolved, defn)
        finally:
            self._in_progress.discard(key)

        self._cache[key] = sig
        return sig

    def check_all(self) -> dict[tuple[Path, str], Signature]:
        for mod_path, mod in self.project.modules.items():
            for defn in mod.definitions:
                self.infer_definition(mod_path, defn.name)
        return dict(self._cache)

    def _schema_table_row(self, table_name: str) -> RowType:
        tbl = self.project.schema.tables.get(table_name)
        if tbl is None:
            raise TypeCheckError(f"Unknown table '{table_name}'")
        return RowType(
            columns=tuple(
                ColumnType(
                    name=c.name,
                    pg_type=normalize_pg_type(c.type_sql),
                    nullable=c.nullable,
                )
                for c in tbl.columns.values()
            )
        )

    def _check_definition(self, module_path: Path, defn: Definition) -> Signature:
        param_env = {
            p.name: ValueType(
                pg_type=normalize_pg_type(p.type_sql), nullable=p.nullable
            )
            for p in defn.params
        }
        try:
            if isinstance(defn.body, exp.Select):
                row = self._infer_select(defn.body, module_path, _Scope(param_env))
                return Signature(
                    kind=defn.kind,
                    name=defn.name,
                    params=defn.params,
                    returns=row,
                )
            if isinstance(defn.body, (exp.Update, exp.Delete, exp.Insert)):
                row = self._infer_dml(defn.body, module_path, _Scope(param_env))
                return Signature(
                    kind=defn.kind,
                    name=defn.name,
                    params=defn.params,
                    returns=row,
                )
            raise TypeCheckError(
                f"Unsupported statement kind '{defn.body.key}' in '{defn.name}'",
                defn.span,
            )
        except TypeCheckError as exc:
            if exc.span is None and defn.span is not None:
                raise TypeCheckError(
                    f"In {defn.kind} '{defn.name}': {exc.message}", defn.span
                ) from exc
            raise

    def _infer_fn_call(
        self, fn_expr: exp.Expr, module_path: Path, scope: _Scope
    ) -> tuple[str, RowType]:
        name = _call_name(fn_expr)
        if name is None:
            raise TypeCheckError(f"Invalid function call '{fn_expr.sql()}'")
        resolved = self.project.get_fn(module_path, name)
        if resolved is None:
            if name.lower() in POSTGRES_SRFS:
                # Minimal fallback for Postgres set-returning built-ins
                return name, RowType(
                    columns=(ColumnType(name=name, pg_type="unknown", nullable=False),)
                )
            raise ResolveError(f"Unknown function '{name}' in {module_path.name}")

        sig = self.infer_definition(resolved.module_path, resolved.definition.name)
        args = _call_args(fn_expr)
        if len(args) != len(sig.params):
            raise TypeCheckError(
                f"Function '{sig.name}' expects {len(sig.params)} argument(s), got {len(args)}"
            )

        for arg, param in zip(args, sig.params):
            arg_type = self._infer_expr(arg, module_path, scope, has_group_by=False)
            is_str_lit = isinstance(arg, exp.Literal) and arg.is_string
            if not _types_compatible(
                arg_type.pg_type, param.type_sql, is_string_literal=is_str_lit
            ):
                raise TypeCheckError(
                    f"Argument for '${param.name}' of '{sig.name}' has type "
                    f"'{arg_type.pg_type}', expected '{normalize_pg_type(param.type_sql)}'"
                )
            if arg_type.nullable and not param.nullable:
                raise TypeCheckError(
                    f"Nullable argument passed to non-null parameter '${param.name}' of '{sig.name}'"
                )

        assert sig.returns is not None
        return sig.name, sig.returns

    def _infer_source(
        self, source: exp.Expr, module_path: Path, scope: _Scope
    ) -> tuple[str, RowType]:
        if isinstance(source, exp.Subquery):
            inner = source.this
            if isinstance(inner, exp.Select):
                row = self._infer_select(inner, module_path, scope)
            else:
                raise TypeCheckError(f"Unsupported subquery expression '{inner.key}'")
            alias = source.alias or ""
            return alias, row

        if isinstance(source, exp.Table):
            if isinstance(source.this, (exp.Anonymous, exp.Func)):
                default_alias, row = self._infer_fn_call(
                    source.this, module_path, scope
                )
                alias = source.alias or default_alias
                # Handle column aliases on SRFs like `generate_series(1, 5) as g(n)`
                tbl_alias = source.args.get("alias")
                if isinstance(tbl_alias, exp.TableAlias) and tbl_alias.columns:
                    renamed = tuple(
                        ColumnType(
                            name=col_id.name,
                            pg_type=(
                                row.columns[i].pg_type
                                if i < len(row.columns)
                                else "unknown"
                            ),
                            nullable=(
                                row.columns[i].nullable
                                if i < len(row.columns)
                                else True
                            ),
                        )
                        for i, col_id in enumerate(tbl_alias.columns)
                    )
                    row = RowType(columns=renamed)
                return alias, row

            tname = source.name
            alias = source.alias or tname
            cte_row = scope.get_cte(tname)
            if cte_row is not None:
                return alias, cte_row
            return alias, self._schema_table_row(tname)

        raise TypeCheckError(f"Unsupported FROM source '{source.sql()}'")

    def _process_with(
        self, with_clause: exp.With | None, module_path: Path, scope: _Scope
    ) -> _Scope:
        if with_clause is None:
            return scope
        child = _Scope(params=scope.params, ctes=scope.ctes, relations=(), parent=scope)
        for cte in with_clause.expressions:
            cte_name = cte.alias
            if isinstance(cte.this, (exp.Anonymous, exp.Func)):
                _, row = self._infer_fn_call(cte.this, module_path, child)
            elif isinstance(cte.this, exp.Select):
                row = self._infer_select(cte.this, module_path, child)
            elif isinstance(cte.this, (exp.Insert, exp.Update, exp.Delete)):
                dml_row = self._infer_dml(cte.this, module_path, child)
                if dml_row is None:
                    raise TypeCheckError(
                        f"Data-modifying CTE '{cte_name}' must have a RETURNING clause"
                    )
                row = dml_row
            else:
                raise TypeCheckError(f"Unsupported CTE body for '{cte_name}'")
            child.ctes[cte_name] = row
        return child

    def _infer_select(
        self, select: exp.Select, module_path: Path, parent_scope: _Scope
    ) -> RowType:
        scope = self._process_with(select.args.get("with_"), module_path, parent_scope)
        block_scope = _Scope(
            params=scope.params, ctes=scope.ctes, relations=[], parent=scope
        )

        # Resolve FROM
        from_clause = select.args.get("from_")
        if from_clause is not None and from_clause.this is not None:
            alias, row = self._infer_source(from_clause.this, module_path, block_scope)
            block_scope.relations.append((alias, row))

        # Resolve JOINs and apply outer-join nullability rules
        for join in select.args.get("joins") or []:
            side = _join_side(join)
            j_alias, j_row = self._infer_source(join.this, module_path, block_scope)
            if side == "LEFT":
                j_row = j_row.as_nullable()
            elif side == "RIGHT":
                block_scope.relations = [
                    (a, r.as_nullable()) for a, r in block_scope.relations
                ]
            elif side == "FULL":
                block_scope.relations = [
                    (a, r.as_nullable()) for a, r in block_scope.relations
                ]
                j_row = j_row.as_nullable()
            block_scope.relations.append((j_alias, j_row))

            on_clause = join.args.get("on")
            if on_clause is not None:
                self._infer_expr(
                    on_clause, module_path, block_scope, has_group_by=False
                )

        has_group_by = select.args.get("group") is not None

        # Validate WHERE / GROUP BY / HAVING
        where_clause = select.args.get("where")
        if where_clause is not None:
            self._infer_expr(
                where_clause.this, module_path, block_scope, has_group_by=False
            )
        group_clause = select.args.get("group")
        if group_clause is not None:
            for g in group_clause.expressions:
                self._infer_expr(g, module_path, block_scope, has_group_by=False)
        having_clause = select.args.get("having")
        if having_clause is not None:
            self._infer_expr(
                having_clause.this,
                module_path,
                block_scope,
                has_group_by=has_group_by,
            )

        # Infer SELECT projections (expanding `*` and checking duplicate output names)
        out_cols: list[ColumnType] = []
        seen_names: set[str] = set()

        def _add_col(col_type: ColumnType) -> None:
            if col_type.name in seen_names:
                raise TypeCheckError(f"Duplicate output column name '{col_type.name}'")
            seen_names.add(col_type.name)
            out_cols.append(col_type)

        for proj in select.expressions:
            if isinstance(proj, exp.Star):
                for _, rel_row in block_scope.relations:
                    for c in rel_row.columns:
                        _add_col(c)
            elif isinstance(proj, exp.Column) and isinstance(proj.this, exp.Star):
                rel_row = block_scope.get_relation(proj.table)
                if rel_row is None:
                    raise TypeCheckError(f"Unknown table or alias '{proj.table}'")
                for c in rel_row.columns:
                    _add_col(c)
            else:
                if isinstance(proj, exp.Alias):
                    col_name = proj.alias
                    val_type = self._infer_expr(
                        proj.this,
                        module_path,
                        block_scope,
                        has_group_by=has_group_by,
                    )
                else:
                    val_type = self._infer_expr(
                        proj,
                        module_path,
                        block_scope,
                        has_group_by=has_group_by,
                    )
                    col_name = self._default_output_name(proj)
                _add_col(
                    ColumnType(
                        name=col_name,
                        pg_type=val_type.pg_type,
                        nullable=val_type.nullable,
                    )
                )

        # Validate ORDER BY (select aliases are visible in ORDER BY)
        order_clause = select.args.get("order")
        if order_clause is not None:
            order_scope = _Scope(
                params=block_scope.params,
                ctes=block_scope.ctes,
                relations=list(block_scope.relations),
                parent=block_scope.parent,
            )
            alias_row = RowType(columns=tuple(out_cols))
            for ordered in order_clause.expressions:
                expr = ordered.this
                if isinstance(expr, exp.Column) and not expr.table:
                    if alias_row.get(expr.name) is not None:
                        continue
                self._infer_expr(
                    expr, module_path, order_scope, has_group_by=has_group_by
                )

        return RowType(columns=tuple(out_cols))

    def _infer_dml(
        self,
        stmt: exp.Update | exp.Delete | exp.Insert,
        module_path: Path,
        parent_scope: _Scope,
    ) -> RowType | None:
        scope = self._process_with(stmt.args.get("with_"), module_path, parent_scope)
        block_scope = _Scope(
            params=scope.params, ctes=scope.ctes, relations=[], parent=scope
        )

        # Target table
        target = stmt.this
        if isinstance(target, exp.Schema):
            target = target.this
        if isinstance(target, exp.Table):
            tname = target.name
            talias = target.alias or tname
            block_scope.relations.append((talias, self._schema_table_row(tname)))

        # UPDATE ... FROM ... or DELETE ... USING ...
        from_clause = stmt.args.get("from_")
        if from_clause is not None and from_clause.this is not None:
            f_alias, f_row = self._infer_source(
                from_clause.this, module_path, block_scope
            )
            block_scope.relations.append((f_alias, f_row))
        for tbl_expr in stmt.args.get("tables") or []:
            u_alias, u_row = self._infer_source(tbl_expr, module_path, block_scope)
            block_scope.relations.append((u_alias, u_row))
        for join in stmt.args.get("joins") or []:
            j_alias, j_row = self._infer_source(join.this, module_path, block_scope)
            block_scope.relations.append((j_alias, j_row))

        # Validate SET / WHERE expressions
        if isinstance(stmt, exp.Update):
            for eq in stmt.expressions:
                if isinstance(eq, exp.EQ):
                    self._infer_expr(
                        eq.expression, module_path, block_scope, has_group_by=False
                    )
        where_clause = stmt.args.get("where")
        if where_clause is not None:
            self._infer_expr(
                where_clause.this, module_path, block_scope, has_group_by=False
            )

        # INSERT ... SELECT ...
        if isinstance(stmt, exp.Insert) and isinstance(stmt.expression, exp.Select):
            self._infer_select(stmt.expression, module_path, block_scope)

        # RETURNING clause
        returning = stmt.args.get("returning")
        if returning is None:
            return None

        out_cols: list[ColumnType] = []
        seen_names: set[str] = set()
        for proj in returning.expressions:
            if isinstance(proj, exp.Star):
                for _, rel_row in block_scope.relations:
                    for c in rel_row.columns:
                        if c.name in seen_names:
                            raise TypeCheckError(
                                f"Duplicate output column name '{c.name}'"
                            )
                        seen_names.add(c.name)
                        out_cols.append(c)
            elif isinstance(proj, exp.Alias):
                vt = self._infer_expr(
                    proj.this, module_path, block_scope, has_group_by=False
                )
                if proj.alias in seen_names:
                    raise TypeCheckError(f"Duplicate output column name '{proj.alias}'")
                seen_names.add(proj.alias)
                out_cols.append(ColumnType(proj.alias, vt.pg_type, vt.nullable))
            else:
                vt = self._infer_expr(
                    proj, module_path, block_scope, has_group_by=False
                )
                cname = self._default_output_name(proj)
                if cname in seen_names:
                    raise TypeCheckError(f"Duplicate output column name '{cname}'")
                seen_names.add(cname)
                out_cols.append(ColumnType(cname, vt.pg_type, vt.nullable))

        return RowType(columns=tuple(out_cols))

    def _default_output_name(self, expr: exp.Expr) -> str:
        if isinstance(expr, exp.Column):
            return expr.name
        if isinstance(expr, exp.Func):
            return expr.sql_name().lower()
        return expr.alias_or_name or "?column?"

    def _infer_expr(
        self,
        expr: exp.Expr,
        module_path: Path,
        scope: _Scope,
        *,
        has_group_by: bool,
    ) -> ValueType:
        if isinstance(expr, exp.Paren):
            return self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )

        if isinstance(expr, exp.Alias):
            return self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )

        if isinstance(expr, exp.Null):
            return ValueType(pg_type="unknown", nullable=True)

        if isinstance(expr, exp.Boolean):
            return ValueType(pg_type="boolean", nullable=False)

        if isinstance(expr, exp.Literal):
            if expr.is_string:
                return ValueType(pg_type="text", nullable=False)
            if "." in expr.this:
                return ValueType(pg_type="numeric", nullable=False)
            return ValueType(pg_type="integer", nullable=False)

        if isinstance(expr, exp.Interval):
            return ValueType(pg_type="interval", nullable=False)

        if isinstance(expr, exp.Parameter) and isinstance(expr.this, exp.Var):
            pname = expr.this.name
            if pname not in scope.params:
                raise ResolveError(f"Undeclared parameter '${pname}'")
            return scope.params[pname]

        if isinstance(expr, exp.Column):
            return scope.resolve_column(expr)

        if isinstance(expr, exp.Cast):
            inner = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            target = normalize_pg_type(expr.to.sql(dialect="postgres"))
            return ValueType(pg_type=target, nullable=inner.nullable)

        if isinstance(expr, exp.Neg):
            return self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )

        if isinstance(expr, exp.Not):
            inner = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            return ValueType(pg_type="boolean", nullable=inner.nullable)

        if isinstance(expr, exp.Is):
            self._infer_expr(expr.this, module_path, scope, has_group_by=has_group_by)
            return ValueType(pg_type="boolean", nullable=False)

        if isinstance(expr, (exp.And, exp.Or)):
            lt = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            rt = self._infer_expr(
                expr.expression, module_path, scope, has_group_by=has_group_by
            )
            return ValueType(pg_type="boolean", nullable=lt.nullable or rt.nullable)

        if isinstance(
            expr,
            (exp.EQ, exp.NEQ, exp.LT, exp.LTE, exp.GT, exp.GTE, exp.Like, exp.ILike),
        ):
            lt = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            rt = self._infer_expr(
                expr.expression, module_path, scope, has_group_by=has_group_by
            )
            return ValueType(pg_type="boolean", nullable=lt.nullable or rt.nullable)

        if isinstance(expr, exp.In):
            lt = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            nullable = lt.nullable
            for item in expr.expressions:
                it = self._infer_expr(
                    item, module_path, scope, has_group_by=has_group_by
                )
                nullable = nullable or it.nullable
            return ValueType(pg_type="boolean", nullable=nullable)

        if isinstance(expr, (exp.Add, exp.Sub, exp.Mul, exp.Div, exp.Mod)):
            lt = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            rt = self._infer_expr(
                expr.expression, module_path, scope, has_group_by=has_group_by
            )
            nullable = lt.nullable or rt.nullable
            if (
                lt.pg_type in ("timestamptz", "timestamp", "date")
                and rt.pg_type == "interval"
            ):
                res_type = "timestamptz" if lt.pg_type == "timestamptz" else "timestamp"
            elif lt.pg_type in ("timestamptz", "timestamp") and rt.pg_type in (
                "timestamptz",
                "timestamp",
            ):
                res_type = "interval"
            else:
                res_type = _promote_numeric(lt.pg_type, rt.pg_type)
            return ValueType(pg_type=res_type, nullable=nullable)

        if isinstance(expr, exp.DPipe):  # string concatenation ||
            lt = self._infer_expr(
                expr.this, module_path, scope, has_group_by=has_group_by
            )
            rt = self._infer_expr(
                expr.expression, module_path, scope, has_group_by=has_group_by
            )
            return ValueType(pg_type="text", nullable=lt.nullable or rt.nullable)

        if isinstance(expr, exp.Coalesce):
            arg_exprs = [expr.this, *expr.expressions]
            arg_types = [
                self._infer_expr(a, module_path, scope, has_group_by=has_group_by)
                for a in arg_exprs
                if a is not None
            ]
            # Non-null if ANY argument is non-null
            nullable = all(t.nullable for t in arg_types) if arg_types else True
            pg_type = _common_type([t.pg_type for t in arg_types])
            return ValueType(pg_type=pg_type, nullable=nullable)

        if isinstance(expr, exp.Case):
            if expr.this is not None:
                self._infer_expr(
                    expr.this, module_path, scope, has_group_by=has_group_by
                )
            branch_types: list[ValueType] = []
            for ifs in expr.args.get("ifs") or []:
                self._infer_expr(
                    ifs.this, module_path, scope, has_group_by=has_group_by
                )
                branch_types.append(
                    self._infer_expr(
                        ifs.args["true"],
                        module_path,
                        scope,
                        has_group_by=has_group_by,
                    )
                )
            default_expr = expr.args.get("default")
            if default_expr is not None:
                branch_types.append(
                    self._infer_expr(
                        default_expr,
                        module_path,
                        scope,
                        has_group_by=has_group_by,
                    )
                )
                nullable = any(t.nullable for t in branch_types)
            else:
                # CASE without ELSE is always nullable
                nullable = True
            pg_type = _common_type([t.pg_type for t in branch_types])
            return ValueType(pg_type=pg_type, nullable=nullable)

        # FILTER (WHERE ...) wrapping an aggregate
        if isinstance(expr, exp.Filter):
            agg_expr = expr.this
            where = expr.expression
            if isinstance(where, exp.Where):
                self._infer_expr(where.this, module_path, scope, has_group_by=False)
            elif where is not None:
                self._infer_expr(where, module_path, scope, has_group_by=False)
            return self._infer_aggregate(
                agg_expr,
                module_path,
                scope,
                has_group_by=has_group_by,
                has_filter=True,
            )

        if isinstance(expr, (exp.Count, exp.Sum, exp.Avg, exp.Min, exp.Max)):
            return self._infer_aggregate(
                expr,
                module_path,
                scope,
                has_group_by=has_group_by,
                has_filter=False,
            )

        if isinstance(expr, exp.CurrentTimestamp):
            return ValueType(pg_type="timestamptz", nullable=False)

        if isinstance(expr, exp.CurrentDate):
            return ValueType(pg_type="date", nullable=False)

        if isinstance(expr, exp.Rand):
            return ValueType(pg_type="double precision", nullable=False)

        if isinstance(expr, exp.Subquery) and isinstance(expr.this, exp.Select):
            # Scalar subquery: single column, nullable (0 rows -> NULL)
            row = self._infer_select(expr.this, module_path, scope)
            if len(row.columns) != 1:
                raise TypeCheckError(
                    f"Scalar subquery must return 1 column, got {len(row.columns)}"
                )
            return ValueType(pg_type=row.columns[0].pg_type, nullable=True)

        if isinstance(expr, (exp.Anonymous, exp.Func)):
            fname = _call_name(expr) or ""
            args = _call_args(expr)
            arg_types = [
                self._infer_expr(a, module_path, scope, has_group_by=has_group_by)
                for a in args
            ]
            if fname in (
                "now",
                "clock_timestamp",
                "statement_timestamp",
                "transaction_timestamp",
            ):
                return ValueType(pg_type="timestamptz", nullable=False)
            if fname in (
                "lower",
                "upper",
                "trim",
                "btrim",
                "ltrim",
                "rtrim",
                "concat",
                "substring",
            ):
                return ValueType(
                    pg_type="text", nullable=any(t.nullable for t in arg_types)
                )
            if fname in ("length", "char_length"):
                return ValueType(
                    pg_type="integer", nullable=any(t.nullable for t in arg_types)
                )
            return ValueType(
                pg_type="unknown", nullable=any(t.nullable for t in arg_types)
            )

        return ValueType(pg_type="unknown", nullable=True)

    def _infer_aggregate(
        self,
        expr: exp.Expr,
        module_path: Path,
        scope: _Scope,
        *,
        has_group_by: bool,
        has_filter: bool,
    ) -> ValueType:
        if isinstance(expr, exp.Count):
            if expr.this is not None and not isinstance(expr.this, exp.Star):
                self._infer_expr(expr.this, module_path, scope, has_group_by=False)
            # COUNT(...) is always non-null (even with FILTER or empty input)
            return ValueType(pg_type="bigint", nullable=False)

        inner = self._infer_expr(expr.this, module_path, scope, has_group_by=False)
        # SUM / AVG / MIN / MAX:
        # Non-null only when input is non-null AND query has GROUP BY AND no FILTER (WHERE ...).
        nullable = inner.nullable or (not has_group_by) or has_filter

        if isinstance(expr, exp.Sum):
            if inner.pg_type in ("smallint", "integer"):
                res_type = "bigint"
            elif inner.pg_type == "bigint":
                res_type = "numeric"
            else:
                res_type = inner.pg_type
            return ValueType(pg_type=res_type, nullable=nullable)

        if isinstance(expr, exp.Avg):
            res_type = (
                "numeric"
                if inner.pg_type in ("smallint", "integer", "bigint", "numeric")
                else "double precision"
            )
            return ValueType(pg_type=res_type, nullable=nullable)

        # MIN / MAX preserve operand type
        return ValueType(pg_type=inner.pg_type, nullable=nullable)
