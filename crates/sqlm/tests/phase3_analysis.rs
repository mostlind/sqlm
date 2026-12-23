use std::collections::HashMap;
use std::path::PathBuf;

use rowan::TextSize;

use sqlm::Analysis;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests/fixtures")
}

#[test]
fn test_hover_on_call_and_materialized_fn() {
    let report = fixtures_dir().join("reports/spend_share_report.sqlm");
    let src = std::fs::read_to_string(&report).unwrap();
    let analysis = Analysis::for_file(&report, None, &HashMap::new());
    assert!(analysis.diagnostics_for(&report).is_empty());

    // Hover on `spend_share` call -> shows signature + `materializes: s`
    let call_offset = src.find("spend_share('2026").unwrap() as u32;
    let hover = analysis.hover(&report, TextSize::from(call_offset)).unwrap();
    assert!(
        hover
            .contents
            .contains("spend_share($start date, $stop date) → {\n  user_id bigint!,\n  share numeric?\n}"),
        "{}",
        hover.contents
    );
    assert!(
        hover.contents.contains("materializes: s"),
        "{}",
        hover.contents
    );

    // Hover on `users` table -> shows schema table row type
    let tbl_offset = src.find("from users").unwrap() as u32 + 5;
    let tbl_hover = analysis.hover(&report, TextSize::from(tbl_offset)).unwrap();
    assert!(
        tbl_hover
            .contents
            .contains("table users → {\n  id bigint!,\n  email text!"),
        "{}",
        tbl_hover.contents
    );
}

#[test]
fn test_goto_definition_fn_and_schema_table() {
    let report = fixtures_dir().join("reports/top_pro_customers.sqlm");
    let src = std::fs::read_to_string(&report).unwrap();
    let analysis = Analysis::for_file(&report, None, &HashMap::new());

    // Go to definition on `active_users` call -> lib/users.sqlm
    let fn_offset = src.find("active_users(now").unwrap() as u32;
    let target = analysis
        .goto_definition(&report, TextSize::from(fn_offset))
        .unwrap();
    assert!(
        target.path.ends_with("lib/users.sqlm"),
        "unexpected target: {:?}",
        target
    );

    // Go to definition on `users` in lib/users.sqlm -> schema.sql
    let users_file = fixtures_dir().join("lib/users.sqlm");
    let users_src = std::fs::read_to_string(&users_file).unwrap();
    let users_analysis = Analysis::for_file(&users_file, None, &HashMap::new());
    let tbl_offset = users_src.find("from users").unwrap() as u32 + 5;
    let tbl_target = users_analysis
        .goto_definition(&users_file, TextSize::from(tbl_offset))
        .unwrap();
    assert!(
        tbl_target.path.ends_with("schema.sql"),
        "unexpected target: {:?}",
        tbl_target
    );
    let schema_src = std::fs::read_to_string(&tbl_target.path).unwrap();
    let start: usize = tbl_target.range.start().into();
    let end: usize = tbl_target.range.end().into();
    assert_eq!(&schema_src[start..end], "users");
}

#[test]
fn test_unsaved_buffer_diagnostics_and_compiled_sql() {
    let report = fixtures_dir()
        .join("reports/top_pro_customers.sqlm")
        .canonicalize()
        .unwrap();

    // 1. Valid file -> compiled SQL succeeds
    let clean = Analysis::for_file(&report, None, &HashMap::new());
    let compiled = clean.compiled_sql(&report).unwrap();
    assert!(compiled.contains("SELECT u.email, s.spend, s.order_count"));

    // 2. Unsaved buffer with a misspelled column -> diagnostics report it without touching disk
    let mut overrides = HashMap::new();
    let orig = std::fs::read_to_string(&report).unwrap();
    let broken = orig.replace("u.email", "u.emial");
    overrides.insert(report.clone(), broken);

    let dirty = Analysis::for_file(&report, None, &overrides);
    let diags = dirty.diagnostics_for(&report);
    assert!(
        diags.iter().any(|d| d.message.contains("emial")),
        "expected diagnostic for misspelled column, got: {diags:?}"
    );
}

#[test]
fn test_doc_comments_in_hover() {
    let dir = std::env::temp_dir().join(format!("sqlm_doc_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Copy schema.sql so Analysis finds it
    std::fs::copy(fixtures_dir().join("schema.sql"), dir.join("schema.sql")).unwrap();

    let lib = dir.join("lib.sqlm");
    let lib_src = "\
-- Detached file header comment (separated by blank line, should not attach)

-- Returns non-deleted users active since `$since`.
-- Excludes soft-deleted accounts.
export fn active_users($since timestamptz) as (
  from users
  where deleted_at is null and last_seen_at >= $since
  select id, email
);

/*
 * Counts all orders for a given status.
 */
export fn count_orders($status text) as (
  from orders
  where status = $status
  select count(*) as n
);
";
    std::fs::write(&lib, lib_src).unwrap();

    let report = dir.join("report.sqlm");
    let report_src = "\
from './lib.sqlm' import active_users, count_orders;

-- Top-level query doc
query recent() as (
  from active_users(now()) u
  select u.id, u.email
);
";
    std::fs::write(&report, report_src).unwrap();

    let analysis = Analysis::for_file(&report, None, &HashMap::new());
    assert!(analysis.diagnostics_for(&report).is_empty());

    // Hover on call `active_users` -> shows multi-line `--` doc (without detached header)
    let call_off = report_src.find("active_users(now").unwrap() as u32;
    let call_hover = analysis.hover(&report, TextSize::from(call_off)).unwrap();
    assert_eq!(
        call_hover.doc.as_deref(),
        Some("Returns non-deleted users active since `$since`.\nExcludes soft-deleted accounts.")
    );

    // Hover on import item `count_orders` -> shows `/* ... */` block doc
    let imp_off = report_src.find("count_orders").unwrap() as u32;
    let imp_hover = analysis.hover(&report, TextSize::from(imp_off)).unwrap();
    assert_eq!(
        imp_hover.doc.as_deref(),
        Some("Counts all orders for a given status.")
    );

    // Hover on query definition `recent` -> shows its doc
    let q_off = report_src.find("recent").unwrap() as u32;
    let q_hover = analysis.hover(&report, TextSize::from(q_off)).unwrap();
    assert_eq!(q_hover.doc.as_deref(), Some("Top-level query doc"));
}

#[test]
fn test_column_param_and_alias_hover() {
    // 1. Qualified column & alias hover on top_pro_customers.sqlm
    let report = fixtures_dir()
        .join("reports/top_pro_customers.sqlm")
        .canonicalize()
        .unwrap();
    let src = std::fs::read_to_string(&report).unwrap();
    let analysis = Analysis::for_file(&report, None, &HashMap::new());

    let email_off = (src.find("u.email").unwrap() + 2) as u32;
    let email_hover = analysis.hover(&report, TextSize::from(email_off)).unwrap();
    assert_eq!(email_hover.contents, "(column) u.email: text!");

    let u_off = src.find("u.email").unwrap() as u32;
    let u_hover = analysis.hover(&report, TextSize::from(u_off)).unwrap();
    assert!(u_hover.contents.starts_with("u → {"), "{}", u_hover.contents);
    assert!(u_hover.contents.contains("email text!"), "{}", u_hover.contents);

    // 2. Unqualified column, SELECT alias, and $param hover on a self-contained project
    //    (does not depend on external git packages being pre-populated in the local cache).
    let tmp = std::env::temp_dir().join(format!(
        "sqlm_hover_self_contained_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(tmp.join("src")).unwrap();
    std::fs::write(
        tmp.join("schema.sql"),
        r#"
create table users (
  id text primary key,
  deleted_at timestamp
);
create table entries (
  id text primary key,
  created_at timestamp,
  user_id text,
  sentiment_score double precision,
  deleted_at timestamp
);
"#,
    )
    .unwrap();
    std::fs::write(
        tmp.join("src/filters.sqlm"),
        r#"
export fn exclude_soft_deleted($rows table { deleted_at timestamp?, .. }) as (
  from $rows
  where deleted_at is null
);
"#,
    )
    .unwrap();
    std::fs::write(
        tmp.join("src/entries.sqlm"),
        r#"
from './filters.sqlm' import exclude_soft_deleted;

export fn entries_by_user($id text) as (
  from exclude_soft_deleted(users) u
  join exclude_soft_deleted(entries) e on u.id = e.user_id
  where u.id = $id
  select e.*
);
"#,
    )
    .unwrap();
    std::fs::write(
        tmp.join("src/analytics.sqlm"),
        r#"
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
"#,
    )
    .unwrap();
    let jsrc = r#"
from './entries.sqlm' import entries_by_user;
from './analytics.sqlm' import rolling_avg;

query rolling_average_sentiment($user_id text) as (
  from entries_by_user($user_id)
  select
    created_at,
    rolling_avg(sentiment_score, created_at, '7 days') as rolling_7d_avg
  order by created_at
);
"#;
    let journal_report = tmp.join("src/reports.sqlm");
    std::fs::write(&journal_report, jsrc).unwrap();
    let journal_report = journal_report.canonicalize().unwrap();
    let janalysis = Analysis::for_file(&journal_report, None, &HashMap::new());

    let created_off = jsrc.find("created_at,").unwrap() as u32;
    let created_hover = janalysis
        .hover(&journal_report, TextSize::from(created_off))
        .unwrap();
    assert_eq!(
        created_hover.contents,
        "(column) entries_by_user.created_at: timestamp?"
    );

    let sent_off = jsrc.find("sentiment_score").unwrap() as u32;
    let sent_hover = janalysis
        .hover(&journal_report, TextSize::from(sent_off))
        .unwrap();
    assert_eq!(
        sent_hover.contents,
        "(column) entries_by_user.sentiment_score: double precision?"
    );

    let alias_off = jsrc.find("rolling_7d_avg").unwrap() as u32;
    let alias_hover = janalysis
        .hover(&journal_report, TextSize::from(alias_off))
        .unwrap();
    assert_eq!(
        alias_hover.contents,
        "(column) rolling_7d_avg: double precision?"
    );

    let param_off = jsrc.find("$user_id)").unwrap() as u32;
    let param_hover = janalysis
        .hover(&journal_report, TextSize::from(param_off))
        .unwrap();
    assert_eq!(param_hover.contents, "param $user_id text");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn test_unnamed_columns_rejected_in_compiler_and_lsp() {
    let tmp = std::env::temp_dir().join(format!("sqlm_unnamed_col_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    std::fs::write(
        tmp.join("schema.sql"),
        "create table users (id text primary key, name text not null);\n",
    )
    .unwrap();

    // Unnamed output column in query fails in LSP diagnostics and compiler
    let bad = tmp.join("bad.sqlm");
    std::fs::write(
        &bad,
        "query hello($name text) as (\n  select 'hello ' || $name\n);\n",
    )
    .unwrap();
    let bad = bad.canonicalize().unwrap();
    let bad_analysis = Analysis::for_file(&bad, None, &HashMap::new());
    let diags = bad_analysis.diagnostics_for(&bad);
    assert!(
        diags.iter().any(|d| d.message.contains("Unnamed output column")),
        "expected unnamed column diagnostic, got: {diags:?}"
    );

    // Explicit alias + EXISTS (SELECT 1 ...) + scalar subquery (SELECT 1 + 1) all pass cleanly
    let good = tmp.join("good.sqlm");
    std::fs::write(
        &good,
        r#"
query hello($name text) as (
  select
    'hello ' || $name as greeting,
    (select 1 + 1) as two
  from users u
  where exists (select 1 from users u2 where u2.id = u.id)
);
"#,
    )
    .unwrap();
    let good = good.canonicalize().unwrap();
    let good_analysis = Analysis::for_file(&good, None, &HashMap::new());
    assert!(
        good_analysis.diagnostics_for(&good).is_empty(),
        "unexpected diagnostics: {:?}",
        good_analysis.diagnostics_for(&good)
    );

    let _ = std::fs::remove_dir_all(&tmp);
}
