from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

from sqlglot import exp
from sqlglot.errors import OptimizeError
from sqlglot.optimizer.qualify import qualify

from sqlmod.ast_nodes import Definition, Param
from sqlmod.errors import CompileError, ResolveError, TypeCheckError
from sqlmod.resolver import POSTGRES_SRFS, ResolvedFn, ResolvedProject

if TYPE_CHECKING:
    from sqlmod.types import Signature

VOLATILE_FUNCTIONS: frozenset[str] = frozenset(
    {
        "rand",
        "random",
        "setseed",
        "nextval",
        "currval",
        "lastval",
        "setval",
        "clock_timestamp",
        "timeofday",
        "gen_random_uuid",
        "txid_current",
        "pg_current_xact_id",
    }
)

_LITERAL_COERCE_TYPES: frozenset[str] = frozenset(
    {
        "date",
        "time",
        "timetz",
        "timestamp",
        "timestamptz",
        "timestamp with time zone",
        "timestamp without time zone",
        "interval",
        "uuid",
        "json",
        "jsonb",
        "numeric",
        "decimal",
        "bigint",
        "int8",
        "integer",
        "int4",
        "smallint",
        "int2",
        "boolean",
        "bool",
        "bytea",
        "inet",
        "cidr",
    }
)


@dataclass(frozen=True)
class CompiledEntryPoint:
    module_path: Path
    definition: Definition
    ast: exp.Expr
    sql: str
    signature: Signature | None = None


def _call_name(fn_expr: exp.Expr) -> str | None:
    if isinstance(fn_expr, exp.Anonymous):
        return fn_expr.name
    if isinstance(fn_expr, exp.Func):
        return fn_expr.sql_name().lower()
    return None


def _call_args(fn_expr: exp.Expr) -> list[exp.Expr]:
    if isinstance(fn_expr, exp.Anonymous):
        return list(fn_expr.expressions)
    if isinstance(fn_expr, exp.Func):
        args: list[exp.Expr] = []
        if fn_expr.this is not None:
            args.append(fn_expr.this)
        if fn_expr.expressions:
            args.extend(fn_expr.expressions)
        return args
    return []


def _is_volatile(expr: exp.Expr) -> bool:
    for node in expr.walk():
        if isinstance(node, exp.Anonymous):
            if node.name.lower() in VOLATILE_FUNCTIONS:
                return True
        elif isinstance(node, exp.Func):
            if node.sql_name().lower() in VOLATILE_FUNCTIONS:
                return True
    return False


def _has_column_ref(expr: exp.Expr) -> bool:
    return any(isinstance(node, exp.Column) for node in expr.walk())


def _normalize_ctes(root: exp.Expr) -> None:
    """Explicitly mark any WITH CTE without a keyword as NOT MATERIALIZED."""
    for cte in root.find_all(exp.CTE):
        if cte.args.get("materialized") is None:
            cte.set("materialized", False)


def _contains_materialized_cte(root: exp.Expr) -> bool:
    for cte in root.find_all(exp.CTE):
        if cte.args.get("materialized") is True:
            return True
    return False


def _coerce_arg(arg: exp.Expr, param: Param) -> exp.Expr:
    """Coerce literal arguments to the parameter's declared Postgres type."""
    arg_copy = arg.copy()
    norm_type = param.type_sql.strip().lower()
    if isinstance(arg_copy, exp.Literal) and arg_copy.is_string:
        if norm_type in _LITERAL_COERCE_TYPES:
            return exp.Cast(
                this=arg_copy,
                to=exp.DataType.build(param.type_sql, dialect="postgres"),
            )
    return arg_copy


def _substitute_params(
    body: exp.Expr,
    params: tuple[Param, ...],
    replacements: dict[str, exp.Expr],
    owner_name: str,
) -> exp.Expr:
    declared = {p.name for p in params}
    result = body.copy()

    def _transform(node: exp.Expr) -> exp.Expr:
        if isinstance(node, exp.Parameter) and isinstance(node.this, exp.Var):
            pname = node.this.name
            if pname not in declared:
                raise ResolveError(
                    f"Undeclared parameter '${pname}' in '{owner_name}'"
                )
            return replacements[pname].copy()
        return node

    return result.transform(_transform)


def _bind_entry_params(defn: Definition, body: exp.Expr) -> exp.Expr:
    """Replace declared $params in a top-level query/mut with explicitly cast $1..$n."""
    replacements: dict[str, exp.Expr] = {}
    for idx, param in enumerate(defn.params, start=1):
        replacements[param.name] = exp.Cast(
            this=exp.Parameter(this=exp.Literal.number(idx)),
            to=exp.DataType.build(param.type_sql, dialect="postgres"),
        )
    return _substitute_params(body, defn.params, replacements, defn.name)


def _collect_used_names(root: exp.Expr, project: ResolvedProject) -> set[str]:
    names: set[str] = set(project.schema.tables.keys())
    for cte in root.find_all(exp.CTE):
        if cte.alias:
            names.add(cte.alias)
    for tbl in root.find_all(exp.Table):
        if tbl.alias:
            names.add(tbl.alias)
        if isinstance(tbl.this, exp.Identifier):
            names.add(tbl.this.name)
    for subq in root.find_all(exp.Subquery):
        if subq.alias:
            names.add(subq.alias)
    return names


def _fresh_cte_name(base: str, used: set[str]) -> str:
    idx = 1
    while True:
        candidate = f"{base}_{idx}"
        if candidate not in used:
            used.add(candidate)
            return candidate
        idx += 1


def _scope_references_qualifier(table_node: exp.Table, qualifier: str) -> bool:
    """Check if the immediately enclosing SELECT/UPDATE/DELETE references `qualifier.col`."""
    parent = table_node.parent
    while parent is not None and not isinstance(
        parent, (exp.Select, exp.Update, exp.Delete)
    ):
        parent = parent.parent
    if parent is None:
        return False
    for col in parent.find_all(exp.Column):
        if col.table == qualifier:
            return True
    return False


class Compiler:
    def __init__(self, project: ResolvedProject) -> None:
        self.project = project

    def _resolve_call(
        self, fn_expr: exp.Expr, module_path: Path
    ) -> ResolvedFn | None:
        name = _call_name(fn_expr)
        if name is None:
            return None
        resolved = self.project.get_fn(module_path, name)
        if resolved is not None:
            return resolved
        if name.lower() in POSTGRES_SRFS:
            return None
        raise ResolveError(f"Unknown function '{name}' in {module_path.name}")

    def _validate_call_args(
        self, fn_expr: exp.Expr, resolved: ResolvedFn
    ) -> list[exp.Expr]:
        args = _call_args(fn_expr)
        expected = len(resolved.definition.params)
        if len(args) != expected:
            raise CompileError(
                f"Function '{resolved.definition.name}' expects {expected} argument(s), got {len(args)}"
            )
        for arg in args:
            if _has_column_ref(arg):
                raise CompileError(
                    f"Outer-scope column references in arguments to '{resolved.definition.name}' are not supported in v1"
                )
        return args

    def _expand_fn_body(
        self, resolved: ResolvedFn, args: list[exp.Expr]
    ) -> exp.Expr:
        """Substitute arguments into a fn's body and recursively expand its inner calls."""
        fn_def = resolved.definition
        replacements = {
            param.name: _coerce_arg(arg, param)
            for param, arg in zip(fn_def.params, args)
        }
        substituted = _substitute_params(
            fn_def.body, fn_def.params, replacements, fn_def.name
        )
        _normalize_ctes(substituted)
        return self._expand_statement(substituted, resolved.module_path, is_root=False)

    def _deduplicate_and_expand_pass(
        self,
        root: exp.Expr,
        module_path: Path,
        used_names: set[str],
    ) -> tuple[exp.Expr, list[exp.CTE]]:
        """Run one pass of deduplication (Step 3) + expansion (Step 4) + lift rule (Step 5)."""
        # 1. Collect all table-position fn calls in this AST (excluding bare CTE bodies)
        call_sites: list[tuple[exp.Table, ResolvedFn, list[exp.Expr]]] = []
        for tbl in root.find_all(exp.Table):
            if isinstance(tbl.this, (exp.Anonymous, exp.Func)):
                resolved = self._resolve_call(tbl.this, module_path)
                if resolved is not None:
                    args = self._validate_call_args(tbl.this, resolved)
                    call_sites.append((tbl, resolved, args))

        # Group eligible calls by canonical (target_module, fn_name, normalized_args)
        groups: dict[
            tuple[Path, str, tuple[str, ...]],
            list[tuple[exp.Table, ResolvedFn, list[exp.Expr]]],
        ] = {}
        for tbl, resolved, args in call_sites:
            if any(_is_volatile(arg) for arg in args):
                continue
            norm_args = tuple(
                _coerce_arg(arg, param).sql(dialect="postgres")
                for arg, param in zip(args, resolved.definition.params)
            )
            key = (resolved.module_path, resolved.definition.name, norm_args)
            groups.setdefault(key, []).append((tbl, resolved, args))

        # Lift groups with >= 2 occurrences into CTEs
        lifted_ctes: list[exp.CTE] = []
        lifted_tables: dict[int, tuple[str, str]] = {}  # id(tbl) -> (cte_name, fn_name)

        for (_, fn_name, _), occurrences in groups.items():
            if len(occurrences) < 2:
                continue
            _, resolved, args = occurrences[0]
            cte_name = _fresh_cte_name(fn_name, used_names)
            expanded_body = self._expand_fn_body(resolved, args)
            # Lift rule (Step 5): if the lifted body contains a materialized CTE,
            # emit the lifted CTE as materialized too.
            is_materialized = _contains_materialized_cte(expanded_body)
            lifted_ctes.append(
                exp.CTE(
                    this=expanded_body,
                    alias=exp.TableAlias(this=exp.to_identifier(cte_name)),
                    materialized=is_materialized,
                )
            )
            for tbl, _, _ in occurrences:
                lifted_tables[id(tbl)] = (cte_name, fn_name)

        # 2. Expand bare calls in WITH CTEs (`with s as materialized spend_by_user(...)`)
        for cte in list(root.find_all(exp.CTE)):
            if isinstance(cte.this, (exp.Anonymous, exp.Func)):
                resolved = self._resolve_call(cte.this, module_path)
                if resolved is not None:
                    args = self._validate_call_args(cte.this, resolved)
                    expanded_body = self._expand_fn_body(resolved, args)
                    cte.set("this", expanded_body)

        # 3. Replace table-position calls: lifted -> CTE ref; unlifted -> aliased subquery
        for tbl, resolved, args in call_sites:
            existing_alias = tbl.args.get("alias")
            if id(tbl) in lifted_tables:
                cte_name, fn_name = lifted_tables[id(tbl)]
                if existing_alias is not None:
                    alias = existing_alias.copy()
                elif _scope_references_qualifier(tbl, fn_name):
                    alias = exp.TableAlias(this=exp.to_identifier(fn_name))
                else:
                    alias = None
                replacement: exp.Expr = exp.Table(
                    this=exp.to_identifier(cte_name),
                    alias=alias,
                )
            else:
                expanded_body = self._expand_fn_body(resolved, args)
                alias = (
                    existing_alias.copy()
                    if existing_alias is not None
                    else exp.TableAlias(
                        this=exp.to_identifier(resolved.definition.name)
                    )
                )
                replacement = exp.Subquery(this=expanded_body, alias=alias)
            tbl.replace(replacement)

        return root, lifted_ctes

    def _expand_statement(
        self, root: exp.Expr, module_path: Path, *, is_root: bool
    ) -> exp.Expr:
        used_names = _collect_used_names(root, self.project)
        root, lifted_ctes = self._deduplicate_and_expand_pass(
            root, module_path, used_names
        )

        if lifted_ctes:
            existing_with = root.args.get("with_")
            if existing_with is not None:
                existing_with.set(
                    "expressions", lifted_ctes + list(existing_with.expressions)
                )
            else:
                root.set("with_", exp.With(expressions=lifted_ctes))

        return root

    def _validate_against_schema(self, ast: exp.Expr, defn: Definition) -> None:
        sg_schema = self.project.schema.to_sqlglot_schema()
        if isinstance(ast, exp.Select):
            try:
                qualify(
                    ast.copy(),
                    schema=sg_schema,
                    dialect="postgres",
                    validate_qualify_columns=True,
                )
            except OptimizeError as exc:
                raise TypeCheckError(
                    f"In {defn.kind} '{defn.name}': {exc}", defn.span
                ) from exc
        elif isinstance(ast, (exp.Update, exp.Delete, exp.Insert)):
            # Validate target table exists in schema
            target_tbl = ast.this
            if isinstance(target_tbl, exp.Schema):
                target_tbl = target_tbl.this
            if isinstance(target_tbl, exp.Table):
                tname = target_tbl.name
                if tname not in self.project.schema.tables:
                    raise TypeCheckError(
                        f"In mut '{defn.name}': Unknown table '{tname}'", defn.span
                    )
            # Validate any SELECT subqueries / CTEs inside the DML statement
            for sub in ast.find_all(exp.Select):
                # Only validate top-level subqueries (not nested inside already-validated ones)
                if sub.find_ancestor(exp.Select) is not None:
                    continue
                try:
                    qualify(
                        sub.copy(),
                        schema=sg_schema,
                        dialect="postgres",
                        validate_qualify_columns=True,
                    )
                except OptimizeError as exc:
                    raise TypeCheckError(
                        f"In mut '{defn.name}': {exc}", defn.span
                    ) from exc

    def compile_definition(
        self, module_path: Path, name: str
    ) -> CompiledEntryPoint:
        from sqlmod.types import TypeChecker

        resolved_path = module_path.resolve()
        mod = self.project.modules[resolved_path]
        defn = mod.by_name[name]
        if defn.kind not in ("query", "mut"):
            raise CompileError(
                f"Cannot compile '{name}' directly: only 'query' and 'mut' are entry points",
                defn.span,
            )

        # Step 2: Type-check & infer signature (including argument types & nullability)
        signature = TypeChecker(self.project).infer_definition(resolved_path, name)

        # Steps 3-6: Bind entry params, deduplicate, expand, lift rule, emit
        ast = _bind_entry_params(defn, defn.body)
        _normalize_ctes(ast)
        ast = self._expand_statement(ast, resolved_path, is_root=True)
        self._validate_against_schema(ast, defn)
        sql = ast.sql(dialect="postgres", pretty=True)
        return CompiledEntryPoint(
            module_path=resolved_path,
            definition=defn,
            ast=ast,
            sql=sql,
            signature=signature,
        )

    def compile_all(self) -> list[CompiledEntryPoint]:
        results: list[CompiledEntryPoint] = []
        for mod_path, mod in self.project.modules.items():
            for defn in mod.definitions:
                if defn.kind in ("query", "mut"):
                    results.append(self.compile_definition(mod_path, defn.name))
        return results
