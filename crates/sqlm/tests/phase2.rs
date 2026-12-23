use std::path::{Path, PathBuf};

use sqlm::ast::Stmt;
use sqlm::{Compiler, TypeChecker, load_schema, parse_sqlm, resolve_project};

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/fixtures")
}

fn schema_path() -> PathBuf {
    fixtures_dir().join("schema.sql")
}

fn compile_fixture(rel: &str, name: &str) -> sqlm::CompiledEntryPoint {
    let schema = load_schema(&schema_path()).expect("schema should parse");
    let entry = fixtures_dir().join(rel);
    let project = resolve_project(&[entry.clone()], schema).expect("project should resolve");
    Compiler::new(&project)
        .compile_definition(&entry, name)
        .expect("should compile")
}

fn infer_fixture(rel: &str, name: &str) -> sqlm::Signature {
    let schema = load_schema(&schema_path()).expect("schema should parse");
    let entry = fixtures_dir().join(rel);
    let project = resolve_project(&[entry.clone()], schema).expect("project should resolve");
    TypeChecker::new(&project)
        .infer_definition(&entry, name)
        .expect("should infer")
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sqlm_test_{}_{}",
        label,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn test_example1_nested_inlining() {
    let res = compile_fixture("reports/top_pro_customers.sqlm", "top_pro_customers");
    assert!(
        !res.sql.contains("WITH "),
        "should not emit CTE:\n{}",
        res.sql
    );
    assert!(res.sql.contains("DATE '2026-11-01'"), "{}", res.sql);
    assert!(res.sql.contains("DATE '2026-12-01'"), "{}", res.sql);
    assert!(res.sql.contains("INTERVAL '30 days'"), "{}", res.sql);
    assert!(res.sql.contains("ORDER BY s.spend DESC"), "{}", res.sql);
    assert!(res.sql.contains("LIMIT 20"), "{}", res.sql);
    assert_eq!(
        res.signature.format(),
        "top_pro_customers() → {email text!, spend numeric!, order_count bigint!}"
    );
}

#[test]
fn test_example2_different_args_no_cte_and_nullability() {
    let res = compile_fixture("reports/month_over_month.sqlm", "month_over_month");
    assert!(!res.sql.contains("WITH "), "{}", res.sql);
    assert!(res.sql.contains("DATE '2026-11-01'"), "{}", res.sql);
    assert!(res.sql.contains("DATE '2026-10-01'"), "{}", res.sql);
    assert_eq!(
        res.signature.format(),
        "month_over_month() → {user_id bigint!, spend numeric!, prev_spend numeric!, delta numeric!}"
    );
}

#[test]
fn test_example3_duplicate_call_lifted_to_not_materialized_cte() {
    let res = compile_fixture("reports/spend_share_auto.sqlm", "spend_share_auto");
    assert!(
        res.sql.contains("WITH spend_by_user_1 AS NOT MATERIALIZED ("),
        "{}",
        res.sql
    );
    assert_eq!(
        res.sql.matches("spend_by_user_1").count(),
        3, // 1 definition + 2 references
        "{}",
        res.sql
    );
}

#[test]
fn test_example4_explicit_materialization_inside_fn() {
    let res = compile_fixture("reports/spend_share_report.sqlm", "spend_share_report");
    assert!(res.sql.contains("WITH s AS MATERIALIZED ("), "{}", res.sql);
    // Outer query should not have a top-level WITH
    assert!(res.sql.starts_with("SELECT "), "{}", res.sql);
}

#[test]
fn test_example4_lift_rule_when_spend_share_called_twice() {
    let dir = temp_dir("lift_rule");
    let reports = fixtures_dir().join("lib/reports.sqlm").canonicalize().unwrap();
    let qfile = dir.join("double_share.sqlm");
    std::fs::write(
        &qfile,
        format!(
            "from '{}' import spend_share;\n\
             query double_share() as (\n\
               from spend_share('2026-11-01', '2026-12-01') a\n\
               join spend_share('2026-11-01', '2026-12-01') b on b.user_id = a.user_id\n\
               select a.user_id, a.share, b.share as share_b\n\
             );\n",
            reports.display()
        ),
    )
    .unwrap();

    let schema = load_schema(&schema_path()).unwrap();
    let project = resolve_project(&[qfile.clone()], schema).unwrap();
    let res = Compiler::new(&project)
        .compile_definition(&qfile, "double_share")
        .unwrap();
    assert!(
        res.sql.starts_with("WITH spend_share_1 AS MATERIALIZED ("),
        "Lift rule failed:\n{}",
        res.sql
    );
}

#[test]
fn test_example5_mut_calling_fn_with_explicit_bind_casts() {
    let res = compile_fixture("ops/upgrade_top_spenders.sqlm", "upgrade_top_spenders");
    assert!(matches!(res.stmt, Stmt::Update(_)));
    assert!(res.sql.contains("$1::date"), "{}", res.sql);
    assert!(res.sql.contains("$2::date"), "{}", res.sql);
    assert!(res.sql.contains("$3::numeric"), "{}", res.sql);
    assert!(res.sql.contains("RETURNING u.id, u.email"), "{}", res.sql);
    assert!(!res.sql.contains("spend_by_user"), "{}", res.sql);
    assert_eq!(
        res.signature.format(),
        "upgrade_top_spenders($start date, $stop date, $min_spend numeric) → {id bigint!, email text!}"
    );
}

#[test]
fn test_worked_fn_signatures() {
    assert_eq!(
        infer_fixture("lib/users.sqlm", "active_users").format(),
        "active_users($since timestamptz) → {id bigint!, email text!, plan text!}"
    );
    assert_eq!(
        infer_fixture("lib/orders.sqlm", "spend_by_user").format(),
        "spend_by_user($start date, $stop date) → {user_id bigint!, spend numeric!, order_count bigint!}"
    );
}

#[test]
fn test_nullability_rules() {
    let dir = temp_dir("nullability");
    let f = dir.join("nulls.sqlm");
    std::fs::write(
        &f,
        r#"
        query aggs() as (
          from orders
          group by user_id
          select user_id,
                 sum(total) as all_spend,
                 sum(total) filter (where status = 'paid') as paid_spend,
                 count(*) filter (where status = 'paid') as paid_count
        );

        query ungrouped() as (
          from orders
          select sum(total) as s, count(*) as c
        );

        query joins() as (
          from users u
          left join orders o on o.user_id = u.id
          select u.email, o.total as raw_total, coalesce(o.total, 0) as safe_total
        );

        query cases() as (
          from users
          select case when plan = 'pro' then 1 end as no_else,
                 case when plan = 'pro' then 1 else 0 end as with_else
        );

        mut soft_delete($id bigint) as (
          update users set deleted_at = now() where id = $id
        );
        "#,
    )
    .unwrap();

    let schema = load_schema(&schema_path()).unwrap();
    let project = resolve_project(&[f.clone()], schema).unwrap();
    let mut tc = TypeChecker::new(&project);

    assert_eq!(
        tc.infer_definition(&f, "aggs").unwrap().format(),
        "aggs() → {user_id bigint!, all_spend numeric!, paid_spend numeric?, paid_count bigint!}"
    );
    assert_eq!(
        tc.infer_definition(&f, "ungrouped").unwrap().format(),
        "ungrouped() → {s numeric?, c bigint!}"
    );
    assert_eq!(
        tc.infer_definition(&f, "joins").unwrap().format(),
        "joins() → {email text!, raw_total numeric?, safe_total numeric!}"
    );
    assert_eq!(
        tc.infer_definition(&f, "cases").unwrap().format(),
        "cases() → {no_else integer?, with_else integer!}"
    );
    assert_eq!(
        tc.infer_definition(&f, "soft_delete").unwrap().format(),
        "soft_delete($id bigint) → void"
    );
}

#[test]
fn test_error_diagnostics() {
    let dir = temp_dir("errors");
    let schema = load_schema(&schema_path()).unwrap();

    // Misspelled column
    let bad_col = dir.join("bad_col.sqlm");
    std::fs::write(&bad_col, "query q() as (from users select id, emial);\n").unwrap();
    let project = resolve_project(&[bad_col.clone()], schema.clone()).unwrap();
    let err = TypeChecker::new(&project)
        .infer_definition(&bad_col, "q")
        .unwrap_err();
    assert!(err.iter().any(|d| d.message.contains("emial")), "{err:?}");

    // Import cycle
    let a = dir.join("a.sqlm");
    let b = dir.join("b.sqlm");
    std::fs::write(&a, "from './b.sqlm' import fb;\nexport fn fa() as (from users select id);\n").unwrap();
    std::fs::write(&b, "from './a.sqlm' import fa;\nexport fn fb() as (from users select id);\n").unwrap();
    let cycle_err = resolve_project(&[a], schema.clone()).unwrap_err();
    assert!(
        cycle_err.iter().any(|d| d.message.contains("Import cycle")),
        "{cycle_err:?}"
    );

    // Volatile arg not deduplicated
    let vol = dir.join("vol.sqlm");
    std::fs::write(
        &vol,
        r#"
        fn pick($x double precision) as (
          from orders where total >= $x select id, total
        );
        query two_random() as (
          from pick(random()) a
          join pick(random()) b on b.id = a.id
          select a.id, a.total
        );
        "#,
    )
    .unwrap();
    let vol_proj = resolve_project(&[vol.clone()], schema.clone()).unwrap();
    let vol_res = Compiler::new(&vol_proj)
        .compile_definition(&vol, "two_random")
        .unwrap();
    assert!(!vol_res.sql.contains("WITH "), "{}", vol_res.sql);

    // From-first with SELECT before WHERE (`from ... select ... where ...`)
    let from_sel_where = dir.join("from_sel_where.sqlm");
    std::fs::write(
        &from_sel_where,
        "query q() as (\n  from users u\n  select u.email, u.id\n  where u.id = 123\n);\n",
    )
    .unwrap();
    let fsw_proj = resolve_project(&[from_sel_where.clone()], schema.clone()).unwrap();
    let fsw_res = Compiler::new(&fsw_proj)
        .compile_definition(&from_sel_where, "q")
        .unwrap();
    assert!(fsw_res.sql.contains("SELECT u.email, u.id"), "{}", fsw_res.sql);
    assert!(fsw_res.sql.contains("WHERE u.id = 123"), "{}", fsw_res.sql);

    // Aliased table referenced by original name gives a clear hint
    let bad_alias = dir.join("bad_alias.sqlm");
    std::fs::write(
        &bad_alias,
        "query q() as (\n  from users u\n  where users.id = 123\n  select u.email\n);\n",
    )
    .unwrap();
    let ba_proj = resolve_project(&[bad_alias.clone()], schema).unwrap();
    let ba_err = TypeChecker::new(&ba_proj)
        .infer_definition(&bad_alias, "q")
        .unwrap_err();
    assert!(
        ba_err
            .iter()
            .any(|d| d.message.contains("aliased as 'u'")),
        "{ba_err:?}"
    );
}

#[test]
fn test_row_polymorphic_table_params_and_implicit_select_star() {
    let dir = std::env::temp_dir().join(format!("sqlm_poly_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let schema_path = dir.join("schema.sql");
    std::fs::write(
        &schema_path,
        r#"
        create table users (
            id bigint primary key,
            org_id bigint not null,
            email text not null,
            deleted boolean not null default false
        );
        create table orders (
            id bigint primary key,
            user_id bigint not null,
            total numeric not null,
            deleted boolean
        );
        create table invoices (
            id bigint primary key,
            amount numeric not null
        );
        "#,
    )
    .unwrap();
    let schema = load_schema(&schema_path).unwrap();

    let filters = dir.join("filters.sqlm");
    std::fs::write(
        &filters,
        r#"
        export fn exclude_soft_deleted($rows table { deleted bool!, .. }) as (
          from $rows
          where not deleted
        );

        export fn exclude_soft_deleted_nullable($rows table { deleted bool?, .. }) as (
          from $rows
          where deleted is not true
        );

        export fn active_for_org($rows table { deleted bool!, org_id bigint!, .. }, $org_id bigint) as (
          from exclude_soft_deleted($rows)
          where org_id = $org_id
        );

        export fn with_row_count($rows table { .. }) as (
          from $rows
          select *, count(*) over () as total_rows
        );
        "#,
    )
    .unwrap();

    let queries = dir.join("queries.sqlm");
    std::fs::write(
        &queries,
        r#"
        from './filters.sqlm' import exclude_soft_deleted, exclude_soft_deleted_nullable, active_for_org, with_row_count;

        query active_users() as (
          from exclude_soft_deleted(users) u
          select u.id, u.email
        );

        query active_users_implicit_star() as (
          from exclude_soft_deleted(users)
        );

        query org_users($org_id bigint) as (
          from active_for_org(users, $org_id)
        );

        query active_orders() as (
          from exclude_soft_deleted_nullable(orders)
        );

        query counted_users() as (
          from with_row_count(exclude_soft_deleted(users))
        );
        "#,
    )
    .unwrap();

    let proj = resolve_project(&[queries.clone()], schema.clone()).unwrap();
    let mut tc = TypeChecker::new(&proj);

    // 1. Definition-level polymorphic signature
    let fn_sig = tc.infer_definition(&filters, "exclude_soft_deleted").unwrap();
    assert_eq!(
        fn_sig.format(),
        "exclude_soft_deleted($rows table {deleted boolean!, ..}) → {deleted boolean!, ..$rows}"
    );

    // 2. Call-site instantiation preserves full `users` row type
    let q_star = tc
        .infer_definition(&queries, "active_users_implicit_star")
        .unwrap();
    assert_eq!(
        q_star.format(),
        "active_users_implicit_star() → {id bigint!, org_id bigint!, email text!, deleted boolean!}"
    );

    // 3. Chained pass-through (`active_for_org` -> `exclude_soft_deleted`)
    let q_org = tc.infer_definition(&queries, "org_users").unwrap();
    assert_eq!(
        q_org.format(),
        "org_users($org_id bigint) → {id bigint!, org_id bigint!, email text!, deleted boolean!}"
    );

    // 4. Adding a column via `select *, count(*) over () as total_rows`
    let q_counted = tc.infer_definition(&queries, "counted_users").unwrap();
    assert_eq!(
        q_counted.format(),
        "counted_users() → {id bigint!, org_id bigint!, email text!, deleted boolean!, total_rows bigint!}"
    );

    // 5. Compilation succeeds and emits flattened SQL
    let compiled = Compiler::new(&proj)
        .compile_definition(&queries, "org_users")
        .unwrap();
    assert!(compiled.sql.contains("FROM users"), "{}", compiled.sql);
    assert!(
        compiled
            .sql
            .contains("WHERE NOT deleted AND org_id = $1::bigint"),
        "{}",
        compiled.sql
    );

    // 6. Error: missing required column (`invoices` has no `deleted`)
    let bad_missing = dir.join("bad_missing.sqlm");
    std::fs::write(
        &bad_missing,
        "from './filters.sqlm' import exclude_soft_deleted;\nquery q() as (from exclude_soft_deleted(invoices));\n",
    )
    .unwrap();
    let bm_proj = resolve_project(&[bad_missing.clone()], schema.clone()).unwrap();
    let bm_err = TypeChecker::new(&bm_proj)
        .infer_definition(&bad_missing, "q")
        .unwrap_err();
    assert!(
        bm_err
            .iter()
            .any(|d| d.message.contains("missing required column 'deleted boolean!'")),
        "{bm_err:?}"
    );

    // 7. Error: nullable column passed to non-null `deleted bool!` (`orders.deleted` is nullable)
    let bad_null = dir.join("bad_null.sqlm");
    std::fs::write(
        &bad_null,
        "from './filters.sqlm' import exclude_soft_deleted;\nquery q() as (from exclude_soft_deleted(orders));\n",
    )
    .unwrap();
    let bn_proj = resolve_project(&[bad_null.clone()], schema.clone()).unwrap();
    let bn_err = TypeChecker::new(&bn_proj)
        .infer_definition(&bad_null, "q")
        .unwrap_err();
    assert!(
        bn_err
            .iter()
            .any(|d| d.message.contains("is nullable") && d.message.contains("deleted boolean!")),
        "{bn_err:?}"
    );

    // 8. Error: table param on `query` entry point is rejected
    let bad_entry = dir.join("bad_entry.sqlm");
    std::fs::write(
        &bad_entry,
        "query q($r table { id bigint!, .. }) as (from $r);\n",
    )
    .unwrap();
    let be_err = resolve_project(&[bad_entry], schema).unwrap_err();
    assert!(
        be_err
            .iter()
            .any(|d| d.message.contains("only valid on 'fn'")),
        "{be_err:?}"
    );

    // 9. LSP completion after `from exclude_soft_deleted(users) u select u.` offers `users` columns
    let comp_src = "from './filters.sqlm' import exclude_soft_deleted;\nquery q() as (\n  from exclude_soft_deleted(users) u\n  select u.\n);\n";
    let mut overrides = std::collections::HashMap::new();
    let canonical_q = queries.canonicalize().unwrap();
    overrides.insert(canonical_q.clone(), comp_src.to_string());
    let analysis = sqlm::Analysis::for_file(&canonical_q, Some(&schema_path), &overrides);
    let dot_off = (comp_src.find("u.").unwrap() + 2) as u32;
    let completions = analysis.complete(&canonical_q, rowan::TextSize::from(dot_off));
    let labels: Vec<&str> = completions.iter().map(|c| c.label.as_str()).collect();
    assert!(labels.contains(&"email"), "expected 'email' in completions: {labels:?}");
    assert!(labels.contains(&"org_id"), "expected 'org_id' in completions: {labels:?}");
    assert!(labels.contains(&"deleted"), "expected 'deleted' in completions: {labels:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_export_expr_inlining_types_and_diagnostics() {
    let dir = std::env::temp_dir().join(format!("sqlm_expr_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let schema_path = dir.join("schema.sql");
    std::fs::write(
        &schema_path,
        r#"
        create table entries (
            id bigint primary key,
            user_id text not null,
            created_at timestamp not null,
            sentiment_score double precision,
            weight integer not null
        );
        "#,
    )
    .unwrap();
    let schema = load_schema(&schema_path).unwrap();

    let exprs = dir.join("exprs.sqlm");
    std::fs::write(
        &exprs,
        r#"
        -- Computes a rolling average over a time interval.
        export expr rolling_avg(
            $val double precision?,
            $order_by timestamp?,
            $interval interval
        ) as (
            AVG($val) OVER (
                ORDER BY $order_by
                RANGE BETWEEN $interval PRECEDING AND CURRENT ROW
            )
        );

        export expr add_two($a integer?, $b integer?) as (
            $a + $b
        );

        export expr non_null_double($x integer) as (
            $x * 2
        );
        "#,
    )
    .unwrap();

    let queries = dir.join("queries.sqlm");
    std::fs::write(
        &queries,
        r#"
        from './exprs.sqlm' import rolling_avg, add_two, non_null_double;

        query sentiment_report() as (
            from entries
            select
                created_at,
                rolling_avg(sentiment_score, created_at, '7 days') as avg_7d,
                rolling_avg(sentiment_score, created_at, '30 days') as avg_30d,
                add_two(weight, 1) * 3 as scaled_weight,
                non_null_double(weight) as doubled
        );
        "#,
    )
    .unwrap();

    let proj = resolve_project(&[queries.clone()], schema.clone()).unwrap();
    let mut tc = TypeChecker::new(&proj);

    // 1. Definition-level expr signature
    let expr_sig = tc.infer_definition(&exprs, "rolling_avg").unwrap();
    assert_eq!(
        expr_sig.format(),
        "rolling_avg($val double precision?, $order_by timestamp?, $interval interval) → double precision?"
    );

    // 2. Call-site nullability preserved (`add_two(weight, 1)` is non-null because both args are non-null!)
    let q_sig = tc.infer_definition(&queries, "sentiment_report").unwrap();
    assert_eq!(
        q_sig.format(),
        "sentiment_report() → {created_at timestamp!, avg_7d double precision?, avg_30d double precision?, scaled_weight integer!, doubled integer!}"
    );

    // 3. Compilation inlines window expressions cleanly & parenthesizes binary exprs for precedence
    let compiled = Compiler::new(&proj)
        .compile_definition(&queries, "sentiment_report")
        .unwrap();
    assert!(
        compiled.sql.contains(
            "AVG(sentiment_score) OVER (ORDER BY created_at RANGE BETWEEN INTERVAL '7 days' PRECEDING AND CURRENT ROW) AS avg_7d"
        ),
        "{}",
        compiled.sql
    );
    assert!(
        compiled.sql.contains(
            "AVG(sentiment_score) OVER (ORDER BY created_at RANGE BETWEEN INTERVAL '30 days' PRECEDING AND CURRENT ROW) AS avg_30d"
        ),
        "{}",
        compiled.sql
    );
    assert!(
        compiled.sql.contains("(weight + 1) * 3 AS scaled_weight"),
        "{}",
        compiled.sql
    );

    // 4. Error: using an expr in FROM position
    let bad_from = dir.join("bad_from.sqlm");
    std::fs::write(
        &bad_from,
        "from './exprs.sqlm' import add_two;\nquery q() as (from add_two(1, 2));\n",
    )
    .unwrap();
    let bf_proj = resolve_project(&[bad_from.clone()], schema.clone()).unwrap();
    let bf_err = TypeChecker::new(&bf_proj)
        .infer_definition(&bad_from, "q")
        .unwrap_err();
    assert!(
        bf_err
            .iter()
            .any(|d| d.message.contains("is an 'expr', not a table 'fn'")),
        "{bf_err:?}"
    );

    // 5. Error: calling a table fn in expression position
    let bad_scalar = dir.join("bad_scalar.sqlm");
    std::fs::write(
        &bad_scalar,
        "fn all_entries() as (from entries select id);\nquery q() as (from entries select all_entries() as x);\n",
    )
    .unwrap();
    let bs_proj = resolve_project(&[bad_scalar.clone()], schema.clone()).unwrap();
    let bs_err = TypeChecker::new(&bs_proj)
        .infer_definition(&bad_scalar, "q")
        .unwrap_err();
    assert!(
        bs_err
            .iter()
            .any(|d| d.message.contains("is a table 'fn', not a scalar 'expr'")),
        "{bs_err:?}"
    );

    // 6. Hover & signature help on an imported `expr` call
    let canonical_q = queries.canonicalize().unwrap();
    let q_src = std::fs::read_to_string(&canonical_q).unwrap();
    let analysis = sqlm::Analysis::for_file(&canonical_q, Some(&schema_path), &std::collections::HashMap::new());
    let call_off = q_src.find("rolling_avg(sentiment_score").unwrap() as u32;
    let hover = analysis.hover(&canonical_q, rowan::TextSize::from(call_off)).unwrap();
    assert!(hover.contents.contains("rolling_avg("), "{}", hover.contents);
    assert!(
        hover.doc.as_deref().unwrap_or("").contains("rolling average"),
        "{:?}",
        hover.doc
    );

    // 7. Data-modifying CTE marked `as not materialized` is rejected with a clear error
    let bad_dml_cte = dir.join("bad_dml_cte.sqlm");
    std::fs::write(
        &bad_dml_cte,
        "mut purge() as (\n  with d as not materialized (delete from entries where id = 1 returning id)\n  delete from entries using d where entries.id = d.id\n);\n",
    )
    .unwrap();
    let bad_dml_err = resolve_project(&[bad_dml_cte], schema).unwrap_err();
    assert!(
        bad_dml_err
            .iter()
            .any(|d| d.message.contains("cannot be marked NOT MATERIALIZED")),
        "{bad_dml_err:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_lossless_cst_and_half_typed_recovery() {
    // 1. Every fixture file round-trips losslessly through the rowan CST
    for rel in [
        "lib/users.sqlm",
        "lib/orders.sqlm",
        "lib/reports.sqlm",
        "reports/top_pro_customers.sqlm",
        "reports/month_over_month.sqlm",
        "reports/spend_share_auto.sqlm",
        "reports/spend_share_report.sqlm",
        "ops/upgrade_top_spenders.sqlm",
    ] {
        let path = fixtures_dir().join(rel);
        let src = std::fs::read_to_string(&path).unwrap();
        let parsed = parse_sqlm(&src);
        assert!(
            parsed.errors.is_empty(),
            "Unexpected parse errors in {}: {:?}",
            Path::new(rel).display(),
            parsed.errors
        );
        assert_eq!(parsed.syntax.text().to_string(), src);
    }

    // 2. Half-typed / broken inputs never panic, preserve lossless text, and emit diagnostics
    let broken_inputs = [
        "import active_users from",
        "export fn broken($x date) as (from users where deleted_at is null select u.",
        "query incomplete() as (select from users);",
        "mut oops($id bigint) as (update users set );",
        "fn unclosed($a text) as (select id from users",
        "@@@ garbage tokens ###\nquery ok() as (from users select id);",
    ];

    for input in broken_inputs {
        let parsed = parse_sqlm(input);
        assert_eq!(
            parsed.syntax.text().to_string(),
            input,
            "CST must be lossless even on broken input"
        );
        assert!(
            !parsed.errors.is_empty(),
            "Expected diagnostics for broken input: {input}"
        );
    }
}

#[test]
fn test_case_folding() {
    let dir = std::env::temp_dir().join(format!("sqlm_case_folding_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let schema_file = dir.join("schema.sql");
    std::fs::write(
        &schema_file,
        r#"
        CREATE TABLE Messages (
            ID bigint PRIMARY KEY,
            Content text NOT NULL,
            "MixedCol" text
        );
        CREATE TABLE "ExactTable" (
            id bigint PRIMARY KEY
        );
        "#,
    )
    .unwrap();

    let ok_file = dir.join("ok.sqlm");
    std::fs::write(
        &ok_file,
        r#"
        query ReadMessages() as (
            from Messages M
            select M.Content, M."MixedCol", M.content AS "DisplayName"
        );
        query ReadExact() as (
            from "ExactTable" e
            select e.id
        );
        "#,
    )
    .unwrap();

    let bad_file = dir.join("bad.sqlm");
    std::fs::write(
        &bad_file,
        r#"
        query bad_col() as (
            from messages m
            select m."Content"
        );
        "#,
    )
    .unwrap();

    let bad_table_file = dir.join("bad_table.sqlm");
    std::fs::write(
        &bad_table_file,
        r#"
        query bad_tbl() as (
            from exacttable
            select id
        );
        "#,
    )
    .unwrap();

    let schema = load_schema(&schema_file).unwrap();
    let proj = resolve_project(&[ok_file.clone()], schema.clone()).unwrap();
    let mut tc = TypeChecker::new(&proj);

    // Unquoted definition name and projected column fold to lowercase; quoted names stay exact.
    let sig = tc.infer_definition(&ok_file, "readmessages").unwrap();
    assert_eq!(
        sig.format(),
        "readmessages() → {content text!, MixedCol text?, DisplayName text!}"
    );

    let compiled = Compiler::new(&proj)
        .compile_definition(&ok_file, "readmessages")
        .unwrap();
    assert!(compiled.sql.contains("FROM messages AS m"), "{}", compiled.sql);
    assert!(compiled.sql.contains("m.\"MixedCol\""), "{}", compiled.sql);
    assert!(compiled.sql.contains("AS \"DisplayName\""), "{}", compiled.sql);

    let exact_sig = tc.infer_definition(&ok_file, "readexact").unwrap();
    assert_eq!(exact_sig.format(), "readexact() → {id bigint!}");
    let exact_compiled = Compiler::new(&proj)
        .compile_definition(&ok_file, "readexact")
        .unwrap();
    assert!(
        exact_compiled.sql.contains("FROM \"ExactTable\" AS e"),
        "{}",
        exact_compiled.sql
    );

    // Quoted "Content" does not match folded column `content`.
    let bad_proj = resolve_project(&[bad_file.clone()], schema.clone()).unwrap();
    let err = TypeChecker::new(&bad_proj)
        .infer_definition(&bad_file, "bad_col")
        .unwrap_err();
    assert!(
        err.iter().any(|d| d.message.contains("Content")),
        "expected error mentioning Content, got: {err:?}"
    );

    // Unquoted `exacttable` does not match quoted table `"ExactTable"`.
    let bad_tbl_proj = resolve_project(&[bad_table_file.clone()], schema).unwrap();
    let err = TypeChecker::new(&bad_tbl_proj)
        .infer_definition(&bad_table_file, "bad_tbl")
        .unwrap_err();
    assert!(
        err.iter().any(|d| d.message.contains("exacttable")),
        "expected error mentioning exacttable, got: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_mut_unsafe_select_dml_cte_trailing_select_and_on_conflict() {
    let dir = std::env::temp_dir().join(format!(
        "sqlm_job_queue_ergonomics_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let schema_file = dir.join("schema.sql");
    std::fs::write(
        &schema_file,
        r#"
        CREATE TABLE IF NOT EXISTS items (
            id text NOT NULL,
            seq bigserial PRIMARY KEY,
            name text NOT NULL,
            views integer NOT NULL
        );

        CREATE INDEX IF NOT EXISTS items_views_idx ON items (views DESC);
        "#,
    )
    .unwrap();
    let schema = load_schema(&schema_file).unwrap();

    let ok_file = dir.join("ok.sqlm");
    std::fs::write(
        &ok_file,
        r#"
        from 'pg/unsafe' import pg_notify;

        -- #1a: mut wrapping a pg/unsafe SELECT
        mut notify_item($ch text, $msg text) as (
            select pg_notify($ch, $msg) as sent
        );

        -- #1b: mut wrapping a data-modifying CTE + SELECT
        mut purge_low_views($min integer) as (
            with removed as (
                delete from items where views < $min returning id
            )
            from removed
            select count(*) as removed_count
        );

        -- #3: from-first query with trailing select after order by / limit / for update skip locked
        query top_items($lim integer) as (
            from items
            where views > 0
            order by views desc
            limit $lim
            for update skip locked
            select id, name, views
        );

        -- #4a: INSERT ... ON CONFLICT (...) DO UPDATE SET ... WHERE ... RETURNING ...
        mut upsert_item($id text, $name text, $views integer) as (
            insert into items (id, name, views)
            values ($id, $name, $views)
            on conflict (id) do update
            set name = excluded.name,
                views = items.views + excluded.views
            where excluded.views > 0
            returning id, name, views
        );

        -- #4b: INSERT ... ON CONFLICT DO NOTHING RETURNING ...
        mut insert_item_once($id text, $name text, $views integer) as (
            insert into items (id, name, views)
            values ($id, $name, $views)
            on conflict do nothing
            returning id
        );
        "#,
    )
    .unwrap();

    let bad_pure_mut = dir.join("bad_pure_mut.sqlm");
    std::fs::write(
        &bad_pure_mut,
        r#"
        mut read_only_in_mut() as (
            from items select id
        );
        "#,
    )
    .unwrap();

    let bad_excluded = dir.join("bad_excluded.sqlm");
    std::fs::write(
        &bad_excluded,
        r#"
        mut bad_upsert($id text, $name text, $views integer) as (
            insert into items (id, name, views)
            values ($id, $name, $views)
            on conflict (id) do update
            set name = excluded.nmae
            returning id
        );
        "#,
    )
    .unwrap();

    let proj = resolve_project(&[ok_file.clone()], schema.clone()).unwrap();
    let mut tc = TypeChecker::new(&proj);
    let compiler = Compiler::new(&proj);

    // #1a
    let notify_sig = tc.infer_definition(&ok_file, "notify_item").unwrap();
    assert_eq!(notify_sig.returns.unwrap().columns.len(), 1);
    let notify_sql = compiler.compile_definition(&ok_file, "notify_item").unwrap();
    assert!(
        notify_sql.sql.contains("pg_notify($1::text, $2::text)"),
        "{}",
        notify_sql.sql
    );

    // #1b
    let purge_sig = tc.infer_definition(&ok_file, "purge_low_views").unwrap();
    assert_eq!(purge_sig.returns.unwrap().columns[0].name, "removed_count");
    let purge_sql = compiler
        .compile_definition(&ok_file, "purge_low_views")
        .unwrap();
    assert!(
        purge_sql.sql.contains("DELETE FROM items"),
        "{}",
        purge_sql.sql
    );

    // #3 + FOR UPDATE SKIP LOCKED
    let top_sig = tc.infer_definition(&ok_file, "top_items").unwrap();
    assert_eq!(top_sig.returns.unwrap().columns.len(), 3);
    let top_sql = compiler.compile_definition(&ok_file, "top_items").unwrap();
    assert!(
        top_sql.sql.contains("SELECT id, name, views\nFROM items")
            && top_sql.sql.contains("ORDER BY views DESC")
            && top_sql.sql.contains("LIMIT $1::integer")
            && top_sql.sql.contains("FOR UPDATE SKIP LOCKED"),
        "{}",
        top_sql.sql
    );

    // #4a
    let upsert_sig = tc.infer_definition(&ok_file, "upsert_item").unwrap();
    assert_eq!(upsert_sig.returns.unwrap().columns.len(), 3);
    let upsert_sql = compiler.compile_definition(&ok_file, "upsert_item").unwrap();
    assert!(
        upsert_sql.sql.contains("ON CONFLICT (id) DO UPDATE SET")
            && upsert_sql.sql.contains("excluded.name")
            && upsert_sql.sql.contains("WHERE excluded.views > 0")
            && upsert_sql.sql.contains("RETURNING id, name, views"),
        "{}",
        upsert_sql.sql
    );

    // #4b
    let once_sig = tc.infer_definition(&ok_file, "insert_item_once").unwrap();
    assert_eq!(once_sig.returns.unwrap().columns.len(), 1);
    let once_sql = compiler
        .compile_definition(&ok_file, "insert_item_once")
        .unwrap();
    assert!(
        once_sql.sql.contains("ON CONFLICT DO NOTHING")
            && once_sql.sql.contains("RETURNING id"),
        "{}",
        once_sql.sql
    );

    // Pure read-only SELECT inside mut must still be rejected.
    let bad_mut_proj = resolve_project(&[bad_pure_mut.clone()], schema.clone()).unwrap();
    let err = TypeChecker::new(&bad_mut_proj)
        .infer_definition(&bad_pure_mut, "read_only_in_mut")
        .unwrap_err();
    assert!(
        err.iter().any(|d| d.message.contains("pg/unsafe")),
        "expected mut read-only error, got: {err:?}"
    );

    // Unknown column on `excluded` in ON CONFLICT DO UPDATE must be rejected.
    let bad_excl_proj = resolve_project(&[bad_excluded.clone()], schema).unwrap();
    let err = TypeChecker::new(&bad_excl_proj)
        .infer_definition(&bad_excluded, "bad_upsert")
        .unwrap_err();
    assert!(
        err.iter().any(|d| d.message.contains("nmae")),
        "expected error mentioning nmae, got: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
