from __future__ import annotations

from pathlib import Path

import pytest

from sqlmod import (
    TypeCheckError,
    TypeChecker,
    load_schema,
    resolve_project,
)

FIXTURES = Path(__file__).parent / "fixtures"
SCHEMA_PATH = FIXTURES / "schema.sql"


def _infer(rel_path: str, name: str):
    schema = load_schema(SCHEMA_PATH)
    entry = FIXTURES / rel_path
    project = resolve_project([entry], schema)
    checker = TypeChecker(project)
    return checker.infer_definition(entry, name)


def _infer_inline(tmp_path: Path, code: str, name: str):
    schema = load_schema(SCHEMA_PATH)
    f = tmp_path / "test.sqlm"
    f.write_text(code, encoding="utf-8")
    project = resolve_project([f], schema)
    checker = TypeChecker(project)
    return checker.infer_definition(f, name)


def test_worked_example_signatures():
    sig_users = _infer("lib/users.sqlm", "active_users")
    assert (
        sig_users.format()
        == "active_users($since timestamptz) → {id bigint!, email text!, plan text!}"
    )

    sig_spend = _infer("lib/orders.sqlm", "spend_by_user")
    assert (
        sig_spend.format()
        == "spend_by_user($start date, $stop date) → {user_id bigint!, spend numeric!, order_count bigint!}"
    )

    sig_top = _infer("reports/top_pro_customers.sqlm", "top_pro_customers")
    assert (
        sig_top.format()
        == "top_pro_customers() → {email text!, spend numeric!, order_count bigint!}"
    )

    sig_mut = _infer("ops/upgrade_top_spenders.sqlm", "upgrade_top_spenders")
    assert (
        sig_mut.format()
        == "upgrade_top_spenders($start date, $stop date, $min_spend numeric) → {id bigint!, email text!}"
    )


def test_example2_left_join_and_coalesce_nullability():
    sig = _infer("reports/month_over_month.sqlm", "month_over_month")
    assert (
        sig.format()
        == "month_over_month() → {user_id bigint!, spend numeric!, prev_spend numeric!, delta numeric!}"
    )


def test_left_join_makes_right_side_nullable(tmp_path: Path):
    rel_orders = (FIXTURES / "lib/orders.sqlm").resolve()
    sig = _infer_inline(
        tmp_path,
        f"""
        from '{rel_orders}' import spend_by_user;

        query mom_raw() as (
          from spend_by_user('2026-11-01', '2026-12-01') cur
          left join spend_by_user('2026-10-01', '2026-11-01') prev
            on prev.user_id = cur.user_id
          select cur.user_id,
                 prev.spend as prev_spend_raw,
                 coalesce(prev.spend, 0) as prev_spend
        );
        """,
        "mom_raw",
    )
    assert sig.returns is not None
    assert sig.returns.get("prev_spend_raw").format() == "prev_spend_raw numeric?"
    assert sig.returns.get("prev_spend").format() == "prev_spend numeric!"


def test_right_and_full_join_nullability(tmp_path: Path):
    sig_right = _infer_inline(
        tmp_path,
        """
        query rj() as (
          from users u
          right join orders o on o.user_id = u.id
          select u.email, o.total
        );
        """,
        "rj",
    )
    assert sig_right.format() == "rj() → {email text?, total numeric!}"

    sig_full = _infer_inline(
        tmp_path,
        """
        query fj() as (
          from users u
          full outer join orders o on o.user_id = u.id
          select u.email, o.total
        );
        """,
        "fj",
    )
    assert sig_full.format() == "fj() → {email text?, total numeric?}"


def test_aggregates_grouped_vs_ungrouped_vs_filter(tmp_path: Path):
    # Ungrouped: sum/avg/min/max are nullable; count is non-null
    sig_ungrouped = _infer_inline(
        tmp_path,
        """
        query totals() as (
          from orders
          select sum(total) as s, avg(total) as a, min(total) as mn, max(total) as mx, count(*) as c
        );
        """,
        "totals",
    )
    assert (
        sig_ungrouped.format()
        == "totals() → {s numeric?, a numeric?, mn numeric?, mx numeric?, c bigint!}"
    )

    # Grouped without FILTER: sum/min/max of non-null column are non-null
    # Grouped WITH FILTER: sum is nullable, count is still non-null
    sig_grouped = _infer_inline(
        tmp_path,
        """
        query by_user() as (
          from orders
          group by user_id
          select user_id,
                 sum(total) as all_spend,
                 sum(total) filter (where status = 'paid') as paid_spend,
                 count(*) filter (where status = 'paid') as paid_count
        );
        """,
        "by_user",
    )
    assert (
        sig_grouped.format()
        == "by_user() → {user_id bigint!, all_spend numeric!, paid_spend numeric?, paid_count bigint!}"
    )


def test_case_nullability(tmp_path: Path):
    sig = _infer_inline(
        tmp_path,
        """
        query tiers() as (
          from users
          select case when plan = 'pro' then 1 end as no_else,
                 case when plan = 'pro' then 1 else 0 end as with_else,
                 case when plan = 'pro' then deleted_at else last_seen_at end as nullable_branch
        );
        """,
        "tiers",
    )
    assert (
        sig.format()
        == "tiers() → {no_else integer?, with_else integer!, nullable_branch timestamptz?}"
    )


def test_mut_without_returning_is_void(tmp_path: Path):
    sig = _infer_inline(
        tmp_path,
        """
        mut soft_delete($id bigint) as (
          update users
          set deleted_at = now()
          where id = $id
        );
        """,
        "soft_delete",
    )
    assert sig.returns is None
    assert sig.format() == "soft_delete($id bigint) → void"


def test_select_star_expansion(tmp_path: Path):
    sig = _infer_inline(
        tmp_path,
        """
        query all_users() as (
          from users
          select *
        );
        """,
        "all_users",
    )
    assert (
        sig.format()
        == "all_users() → {id bigint!, email text!, plan text!, last_seen_at timestamptz!, deleted_at timestamptz?}"
    )


def test_duplicate_output_column_name_errors(tmp_path: Path):
    with pytest.raises(TypeCheckError, match="Duplicate output column name 'id'"):
        _infer_inline(
            tmp_path,
            """
            query dup() as (
              from users u
              join orders o on o.user_id = u.id
              select u.id, o.id
            );
            """,
            "dup",
        )


def test_nullable_arg_to_non_null_param_errors(tmp_path: Path):
    rel_users = (FIXTURES / "lib/users.sqlm").resolve()
    with pytest.raises(
        TypeCheckError, match="Nullable argument passed to non-null parameter"
    ):
        _infer_inline(
            tmp_path,
            f"""
            from '{rel_users}' import active_users;

            query bad_null($since timestamptz?) as (
              from active_users($since)
              select id, email
            );
            """,
            "bad_null",
        )


def test_wrong_arg_type_errors(tmp_path: Path):
    rel_orders = (FIXTURES / "lib/orders.sqlm").resolve()
    with pytest.raises(TypeCheckError, match="expected 'date'"):
        _infer_inline(
            tmp_path,
            f"""
            from '{rel_orders}' import paid_orders;

            query bad_type() as (
              from paid_orders(123, '2026-12-01')
              select id
            );
            """,
            "bad_type",
        )


def test_ambiguous_column_errors(tmp_path: Path):
    with pytest.raises(TypeCheckError, match="Ambiguous column 'id'"):
        _infer_inline(
            tmp_path,
            """
            query amb() as (
              from users u
              join orders o on o.user_id = u.id
              select id
            );
            """,
            "amb",
        )


def test_nullable_param_accepted_when_declared_nullable(tmp_path: Path):
    sig = _infer_inline(
        tmp_path,
        """
        fn maybe_active($since timestamptz?) as (
          from users
          where $since is null or last_seen_at >= $since
          select id, email
        );

        query run($since timestamptz?) as (
          from maybe_active($since)
          select id, email
        );
        """,
        "run",
    )
    assert sig.format() == "run($since timestamptz?) → {id bigint!, email text!}"
