use std::collections::HashMap;
use std::path::PathBuf;

use rowan::TextSize;

use sqlmod::Analysis;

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
            .contains("spend_share($start date, $stop date) → {user_id bigint!, share numeric?}"),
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
        tbl_hover.contents.contains("table users → {id bigint!, email text!"),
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
