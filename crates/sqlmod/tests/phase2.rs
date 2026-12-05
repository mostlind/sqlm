use std::path::{Path, PathBuf};

use sqlmod::ast::Stmt;
use sqlmod::{Compiler, TypeChecker, load_schema, parse_sqlm, resolve_project};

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

fn compile_fixture(rel: &str, name: &str) -> sqlmod::CompiledEntryPoint {
    let schema = load_schema(&schema_path()).expect("schema should parse");
    let entry = fixtures_dir().join(rel);
    let project = resolve_project(&[entry.clone()], schema).expect("project should resolve");
    Compiler::new(&project)
        .compile_definition(&entry, name)
        .expect("should compile")
}

fn infer_fixture(rel: &str, name: &str) -> sqlmod::Signature {
    let schema = load_schema(&schema_path()).expect("schema should parse");
    let entry = fixtures_dir().join(rel);
    let project = resolve_project(&[entry.clone()], schema).expect("project should resolve");
    TypeChecker::new(&project)
        .infer_definition(&entry, name)
        .expect("should infer")
}

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "sqlmod_test_{}_{}",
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
