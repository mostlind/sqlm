use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use sqlm::{
    Compiler, Severity, TypeChecker, default_bundled_pg, load_config, parse_schema,
    resolve_project_with_config, select_bundled_pg,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sqlm_phase12_{label}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, contents).unwrap();
}

#[test]
fn test_bundled_pg_snapshots_parse_cleanly_and_apply_overrides() {
    assert_eq!(sqlm::bundled_pg_versions(), vec![14, 15, 16, 17, 18, 19]);
    // Every single bundled snapshot (14..=19) must parse and lower with 0 errors.
    for major in 14u32..=19 {
        let s = select_bundled_pg(Some(&major.to_string())).unwrap();
        assert_eq!(s.major, major);
        assert!(
            s.safe_module.externs.len() > 2000,
            "expected >2000 safe built-in signatures for pg {major}, got {}",
            s.safe_module.externs.len()
        );
        assert!(
            s.unsafe_module.externs.len() > 80,
            "expected >80 unsafe signatures for pg {major}, got {}",
            s.unsafe_module.externs.len()
        );
    }
    // Verify real cross-version catalog deltas:
    // - `regexp_substr` was added in Postgres 15
    // - `uuidv7` was added in Postgres 18
    let pg14 = select_bundled_pg(Some("14")).unwrap();
    let pg15 = select_bundled_pg(Some("15")).unwrap();
    let pg17 = select_bundled_pg(Some("17")).unwrap();
    let pg18 = select_bundled_pg(Some("18")).unwrap();
    assert!(!pg14.safe_by_name.contains_key("regexp_substr"));
    assert!(pg15.safe_by_name.contains_key("regexp_substr"));
    assert!(!pg17.safe_by_name.contains_key("uuidv7"));
    assert!(pg18.safe_by_name.contains_key("uuidv7"));

    let snap = default_bundled_pg();
    assert_eq!(snap.major, 19);

    // Safe built-ins present with doc comments
    let dt = snap
        .safe_by_name
        .get("date_trunc")
        .expect("date_trunc in safe pg");
    assert!(dt.len() >= 2);
    assert!(
        dt.iter().any(|e| e.doc.is_some()),
        "expected pg_description doc comment on date_trunc"
    );

    // Hand-curated overrides applied cleanly
    assert!(
        snap.safe_by_name.contains_key("count"),
        "count should be in safe pg"
    );
    let count_decls = &snap.safe_by_name["count"];
    assert!(
        count_decls.iter().any(|e| e.params.is_empty()),
        "zero-arg count() override for count(*) should exist"
    );
    assert!(
        snap.safe_by_name.contains_key("left") && snap.safe_by_name.contains_key("right"),
        "keyword-named Postgres functions left() and right() should parse cleanly"
    );
    assert!(
        snap.safe_by_name["array_length"].len() == 1,
        "override should replace array_length without duplicating it: {:?}",
        snap.safe_by_name["array_length"]
    );

    // Safety split: privileged and hand-picked unsafe functions live ONLY in pg/unsafe
    for unsafe_fn in [
        "pg_read_file",
        "pg_ls_dir",
        "lo_import",
        "lo_export",
        "lo_unlink",
        "pg_terminate_backend",
        "pg_cancel_backend",
        "set_config",
        "pg_sleep",
        "pg_advisory_lock",
        "pg_notify",
        "nextval",
        "setval",
    ] {
        assert!(
            snap.unsafe_by_name.contains_key(unsafe_fn),
            "expected '{unsafe_fn}' in pg/unsafe"
        );
        assert!(
            !snap.safe_by_name.contains_key(unsafe_fn),
            "'{unsafe_fn}' must NOT be in safe pg"
        );
    }

    // Version selection
    assert!(select_bundled_pg(None).is_ok());
    assert!(select_bundled_pg(Some(&snap.major.to_string())).is_ok());
    let err = select_bundled_pg(Some("99")).unwrap_err();
    assert!(err.contains("99") && err.contains("[dependencies]"));
}

#[test]
fn test_bundled_pg_imports_and_unsafe_split_without_dependencies() {
    let dir = unique_temp_dir("bundled_imports");
    let snap = default_bundled_pg();

    write_file(
        &dir.join("sqlm.toml"),
        &format!(
            r#"
schema = "schema.sql"
dialect = "postgres"
dialect_version = "{}"
sources = ["src"]
"#,
            snap.major
        ),
    );
    write_file(
        &dir.join("src/queries.sqlm"),
        r#"
from 'pg' import date_trunc, left, right, length, regexp_match, jsonb_extract_path_text, row_number, lag, count, unnest, jsonb_each;
from 'pg/unsafe' import pg_read_file, pg_sleep;

query analytics($d date) as (
  from events e
  select
    date_trunc('day', e.created_at) as day,
    left(e.name, 5) as prefix,
    right(e.name, 3) as suffix,
    length(e.name) as name_len,
    regexp_match(e.name, '^[a-z]+') as matched,
    jsonb_extract_path_text(e.payload, 'user', 'id') as extracted,
    row_number() over (order by e.id) as rn,
    lag(e.amount) over (order by e.id) as prev_amt
);

query expand_tags() as (
  from events e
  join unnest(e.tags) t on true
  select e.id, t.unnest as tag
);

query read_admin() as (
  from events e
  select pg_read_file('/tmp/ok') as content, pg_sleep(0.1) as slept
);
"#,
    );

    let schema = parse_schema(
        r#"
create table events (
  id bigint primary key,
  name text not null,
  amount integer not null,
  created_at timestamptz not null,
  payload jsonb not null,
  tags text[] not null
);
"#,
    )
    .unwrap();

    let cfg = load_config(&dir.join("sqlm.toml")).unwrap();
    let entry = dir.join("src/queries.sqlm");
    let (project, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected resolve errors: {errors:#?}");

    let mut checker = TypeChecker::new(&project);
    let sigs = checker.check_all().expect("type check should succeed");

    let a_sig = &sigs[&(entry.canonicalize().unwrap(), "analytics".to_string())];
    let a_ret = a_sig.returns.as_ref().unwrap();
    assert_eq!(a_ret.get("day").unwrap().pg_type, "timestamptz");
    assert!(!a_ret.get("day").unwrap().nullable);
    assert_eq!(a_ret.get("prefix").unwrap().pg_type, "text");
    assert!(!a_ret.get("prefix").unwrap().nullable);
    assert_eq!(a_ret.get("suffix").unwrap().pg_type, "text");
    assert_eq!(a_ret.get("name_len").unwrap().pg_type, "integer");
    // Null-on-non-null overrides!
    assert_eq!(a_ret.get("matched").unwrap().pg_type, "text[]");
    assert!(a_ret.get("matched").unwrap().nullable);
    assert_eq!(a_ret.get("extracted").unwrap().pg_type, "text");
    assert!(a_ret.get("extracted").unwrap().nullable);
    // Window functions: row_number is non-null, lag is nullable at edges
    assert_eq!(a_ret.get("rn").unwrap().pg_type, "bigint");
    assert!(!a_ret.get("rn").unwrap().nullable);
    assert_eq!(a_ret.get("prev_amt").unwrap().pg_type, "integer");
    assert!(a_ret.get("prev_amt").unwrap().nullable);

    // unnest yields nullable element even for non-null text[]
    let t_sig = &sigs[&(entry.canonicalize().unwrap(), "expand_tags".to_string())];
    let tag_col = t_sig.returns.as_ref().unwrap().get("tag").unwrap();
    assert_eq!(tag_col.pg_type, "text");
    assert!(tag_col.nullable);

    // Compiling emits valid SQL
    let compiled = Compiler::new(&project)
        .compile_definition(&entry, "analytics")
        .unwrap();
    assert!(compiled.sql.contains("left(e.name, 5)"));
    assert!(compiled.sql.contains("date_trunc('day', e.created_at)"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_pg_dependency_override_and_min_versions_enforcement() {
    let base = unique_temp_dir("pg_override_min_ver");
    let custom_pg_dir = base.join("custom_pg");
    let helper_pkg_dir = base.join("needs_pg17");
    let app_dir = base.join("app");

    // Custom `pg` package claiming version 17.0.0 with a PG-17-only function
    write_file(
        &custom_pg_dir.join("sqlm.toml"),
        r#"
[package]
name = "pg"
version = "17.0.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/pg.sqlm"
"#,
    );
    write_file(
        &custom_pg_dir.join("src/pg.sqlm"),
        r#"
export extern strict immutable expr pg17_demo_fn($x text) returns bigint;
"#,
    );

    // Helper package requiring postgres >= 17
    write_file(
        &helper_pkg_dir.join("sqlm.toml"),
        r#"
[package]
name = "needs_pg17"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
min_versions = { postgres = "17" }

[package.exports]
"." = "src/lib.sqlm"
"#,
    );
    write_file(
        &helper_pkg_dir.join("src/lib.sqlm"),
        r#"
export expr ok($x text) as ( $x );
"#,
    );

    // Case 1: Root targets Postgres 14 via dialect_version -> min_versions = 17 fails with "Database version too old"
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
dialect_version = "14"
sources = ["src"]

[dependencies]
needs_pg17 = { path = "../needs_pg17" }
"#,
    );
    write_file(
        &app_dir.join("src/main.sqlm"),
        r#"
from 'needs_pg17' import ok;
query q() as (from items select ok(name) as n);
"#,
    );
    let schema = parse_schema("create table items (name text not null);").unwrap();
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let entry = app_dir.join("src/main.sqlm");
    let (_, diags) =
        resolve_project_with_config(&[entry.clone()], schema.clone(), Some(&cfg), &HashMap::new());
    assert!(
        diags
            .iter()
            .any(|d| d.message.contains("Database version too old")
                && d.message.contains("needs_pg17")
                && d.message.contains("postgres >= 17")),
        "expected Database version too old error, got: {diags:#?}"
    );

    // Case 2: Root overrides `pg` in `[dependencies]` with custom_pg 17.0.0 -> passes AND exports pg17_demo_fn!
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
pg = { path = "../custom_pg" }
needs_pg17 = { path = "../needs_pg17" }
"#,
    );
    write_file(
        &app_dir.join("src/main.sqlm"),
        r#"
from 'pg' import pg17_demo_fn;
from 'needs_pg17' import ok;
query q() as (from items select pg17_demo_fn(ok(name)) as n);
"#,
    );
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected errors with pg override: {errors:#?}");
    assert_eq!(project.active_pg_major, Some(17));

    let mut checker = TypeChecker::new(&project);
    let sig = checker.infer_definition(&entry, "q").unwrap();
    assert_eq!(
        sig.returns.unwrap().get("n").unwrap().pg_type,
        "bigint"
    );

    let _ = std::fs::remove_dir_all(&base);
}
