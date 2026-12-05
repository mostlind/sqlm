from __future__ import annotations

from pathlib import Path

import pytest
import sqlglot
from sqlglot import exp

from sqlmod import (
    CompileError,
    Compiler,
    ParseError,
    ResolveError,
    TypeCheckError,
    load_schema,
    parse_module,
    resolve_project,
)

FIXTURES = Path(__file__).parent / "fixtures"
SCHEMA_PATH = FIXTURES / "schema.sql"


def _compile_fixture(rel_path: str, name: str):
    schema = load_schema(SCHEMA_PATH)
    entry = FIXTURES / rel_path
    project = resolve_project([entry], schema)
    compiler = Compiler(project)
    return compiler.compile_definition(entry, name)


def _norm_sql(sql: str) -> str:
    return sqlglot.parse_one(sql, read="postgres").sql(dialect="postgres")


def test_example1_nested_inlining():
    res = _compile_fixture("reports/top_pro_customers.sqlm", "top_pro_customers")
    expected = """
    SELECT u.email, s.spend, s.order_count
    FROM (
      SELECT o.user_id,
             SUM(o.total) AS spend,
             COUNT(*) AS order_count
      FROM (
        SELECT id, user_id, total
        FROM orders
        WHERE status = 'paid'
          AND placed_at >= CAST('2026-11-01' AS DATE)
          AND placed_at < CAST('2026-12-01' AS DATE)
      ) AS o
      GROUP BY o.user_id
    ) AS s
    JOIN (
      SELECT id, email, plan
      FROM users
      WHERE deleted_at IS NULL
        AND last_seen_at >= CURRENT_TIMESTAMP - INTERVAL '30 DAYS'
    ) AS u ON u.id = s.user_id
    WHERE u.plan = 'pro'
    ORDER BY s.spend DESC
    LIMIT 20
    """
    # Compare parsed ASTs (note: sqlglot normalizes now() -> CURRENT_TIMESTAMP or NOW())
    assert res.ast.args.get("with_") is None
    assert _norm_sql(res.sql) == _norm_sql(expected)


def test_example2_different_args_no_cte():
    res = _compile_fixture("reports/month_over_month.sqlm", "month_over_month")
    assert res.ast.args.get("with_") is None
    subqueries = [
        s for s in res.ast.find_all(exp.Subquery) if s.alias in ("cur", "prev")
    ]
    assert len(subqueries) == 2
    assert "2026-11-01" in res.sql
    assert "2026-10-01" in res.sql


def test_example3_duplicate_call_lifted_to_not_materialized_cte():
    res = _compile_fixture("reports/spend_share_auto.sqlm", "spend_share_auto")
    with_clause = res.ast.args.get("with_")
    assert with_clause is not None
    assert len(with_clause.expressions) == 1
    cte = with_clause.expressions[0]
    assert cte.alias == "spend_by_user_1"
    assert cte.args.get("materialized") is False
    assert "AS NOT MATERIALIZED" in res.sql.upper()
    # Both call sites should reference spend_by_user_1
    refs = [t.name for t in res.ast.find_all(exp.Table) if t.name == "spend_by_user_1"]
    assert len(refs) == 2


def test_example4_explicit_materialization_inside_fn():
    res = _compile_fixture("reports/spend_share_report.sqlm", "spend_share_report")
    # Outer query has no CTE; inner spend_share subquery has `with s as materialized (...)`
    assert res.ast.args.get("with_") is None
    ctes = list(res.ast.find_all(exp.CTE))
    assert len(ctes) == 1
    assert ctes[0].alias == "s"
    assert ctes[0].args.get("materialized") is True
    assert "AS MATERIALIZED" in res.sql.upper()


def test_example4_lift_rule_when_spend_share_called_twice(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    # Create a query that calls spend_share twice with identical arguments
    qfile = tmp_path / "double_share.sqlm"
    rel_reports = (FIXTURES / "lib/reports.sqlm").resolve()
    qfile.write_text(
        f"""
        from '{rel_reports}' import spend_share;

        query double_share() as (
          from spend_share('2026-11-01', '2026-12-01') a
          join spend_share('2026-11-01', '2026-12-01') b
            on b.user_id = a.user_id
          select a.user_id, a.share, b.share as share_b
        );
        """,
        encoding="utf-8",
    )
    project = resolve_project([qfile], schema)
    res = Compiler(project).compile_definition(qfile, "double_share")
    with_clause = res.ast.args.get("with_")
    assert with_clause is not None
    lifted = with_clause.expressions[0]
    assert lifted.alias == "spend_share_1"
    # Lift rule: because spend_share contains a materialized binding,
    # the lifted CTE MUST be emitted as MATERIALIZED too.
    assert lifted.args.get("materialized") is True


def test_example5_mut_calling_fn_with_explicit_bind_casts():
    res = _compile_fixture("ops/upgrade_top_spenders.sqlm", "upgrade_top_spenders")
    assert isinstance(res.ast, exp.Update)
    # Parameters become explicitly cast bind parameters ($1::date, $2::date, $3::numeric/decimal)
    sql_upper = res.sql.upper()
    assert "CAST($1 AS DATE)" in sql_upper
    assert "CAST($2 AS DATE)" in sql_upper
    assert "CAST($3 AS DECIMAL)" in sql_upper or "CAST($3 AS NUMERIC)" in sql_upper
    assert "RETURNING" in sql_upper
    # spend_by_user was inlined into the FROM clause
    assert "spend_by_user" not in res.sql.lower()


def test_misspelled_column_errors(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    bad = tmp_path / "bad.sqlm"
    bad.write_text(
        """
        query bad_col() as (
          from users
          select id, emial
        );
        """,
        encoding="utf-8",
    )
    project = resolve_project([bad], schema)
    with pytest.raises(TypeCheckError, match="emial"):
        Compiler(project).compile_definition(bad, "bad_col")


def test_import_cycle_errors(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    a = tmp_path / "a.sqlm"
    b = tmp_path / "b.sqlm"
    a.write_text(
        "from './b.sqlm' import fb;\nexport fn fa() as (from users select id);\n",
        encoding="utf-8",
    )
    b.write_text(
        "from './a.sqlm' import fa;\nexport fn fb() as (from users select id);\n",
        encoding="utf-8",
    )
    with pytest.raises(ResolveError, match="Import cycle"):
        resolve_project([a], schema)


def test_fn_colliding_with_schema_table_errors(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    f = tmp_path / "clash.sqlm"
    f.write_text(
        "fn users() as (from orders select id);\n",
        encoding="utf-8",
    )
    with pytest.raises(ResolveError, match="collides with schema table"):
        resolve_project([f], schema)


def test_volatile_arg_not_deduplicated(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    f = tmp_path / "vol.sqlm"
    f.write_text(
        """
        fn pick($x double precision) as (
          from orders
          where total >= $x
          select id, total
        );

        query two_random() as (
          from pick(random()) a
          join pick(random()) b on b.id = a.id
          select a.id, a.total
        );
        """,
        encoding="utf-8",
    )
    project = resolve_project([f], schema)
    res = Compiler(project).compile_definition(f, "two_random")
    assert res.ast.args.get("with_") is None


def test_outer_scope_column_arg_rejected(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    rel_users = (FIXTURES / "lib/users.sqlm").resolve()
    f = tmp_path / "lateral.sqlm"
    f.write_text(
        f"""
        from '{rel_users}' import active_users;

        query bad_lateral() as (
          from orders o
          join active_users(o.placed_at) u on u.id = o.user_id
          select o.id, u.email
        );
        """,
        encoding="utf-8",
    )
    project = resolve_project([f], schema)
    with pytest.raises(CompileError, match="Outer-scope column references"):
        Compiler(project).compile_definition(f, "bad_lateral")


def test_postgres_srf_passes_through(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    f = tmp_path / "srf.sqlm"
    f.write_text(
        """
        query series() as (
          select g.n
          from generate_series(1, 5) as g(n)
        );
        """,
        encoding="utf-8",
    )
    project = resolve_project([f], schema)
    res = Compiler(project).compile_definition(f, "series")
    assert "GENERATE_SERIES(1, 5)" in res.sql.upper()


def test_with_default_emits_not_materialized(tmp_path: Path):
    schema = load_schema(SCHEMA_PATH)
    f = tmp_path / "cte_default.sqlm"
    f.write_text(
        """
        query q() as (
          with u as (select id, email from users)
          select id, email from u
        );
        """,
        encoding="utf-8",
    )
    project = resolve_project([f], schema)
    res = Compiler(project).compile_definition(f, "q")
    assert "AS NOT MATERIALIZED" in res.sql.upper()


def test_nullable_param_parsing():
    mod = parse_module(
        """
        query find_users($since timestamptz?, $plan text) as (
          from users
          where plan = $plan
            and ($since is null or last_seen_at >= $since)
          select id, email
        );
        """,
        Path("test.sqlm"),
    )
    defn = mod.by_name["find_users"]
    assert defn.params[0].name == "since"
    assert defn.params[0].type_sql == "timestamptz"
    assert defn.params[0].nullable is True
    assert defn.params[1].name == "plan"
    assert defn.params[1].nullable is False


def test_fn_cannot_be_dml():
    with pytest.raises(ParseError, match="read-only SELECT"):
        parse_module(
            "fn bad() as (delete from users where id = 1);",
            Path("bad.sqlm"),
        )
