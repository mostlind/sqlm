use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rowan::TextSize;
use sqlm::{
    Analysis, Compiler, Severity, TypeChecker, load_config, parse_schema, resolve_project,
    resolve_project_with_config,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sqlm_phase13_{label}_{}_{}",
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
fn test_global_safe_pg_builtins_without_imports_and_volatility_dedupe() {
    let dir = unique_temp_dir("global_safe");
    write_file(
        &dir.join("queries.sqlm"),
        r#"
fn with_random() as (
  from messages m
  select m.id, random() as r
);

fn with_length() as (
  from messages m
  select m.id, length(m.content) as n
);

query global_all($doc jsonb, $tags text[]) as (
  from messages m
  join generate_series(1, 3) gs on true
  join unnest($tags) u on true
  select
    date_trunc('day', m.created_at) as day,
    left(m.content, 5) as prefix,
    right(m.content, 3) as suffix,
    length(m.content) as len,
    trim(m.content) as trimmed,
    coalesce(m.note, 'none') as note_safe,
    nullif(m.content, '') as non_empty,
    greatest(m.score, 0) as clamped,
    regexp_match(m.content, '^[a-z]+') as matched,
    jsonb_extract_path_text($doc, 'k') as jv,
    row_number() over (order by m.id) as rn,
    lag(m.score) over (order by m.id) as prev_score,
    gs.generate_series as idx,
    u.unnest as tag
);

query dedupe_pure() as (
  from with_length() a
  join with_length() b on a.id = b.id
  select a.id, b.n
);

query no_dedupe_volatile() as (
  from with_random() a
  join with_random() b on a.id = b.id
  select a.id, a.r as r1, b.r as r2
);
"#,
    );

    let schema = parse_schema(
        r#"
create table messages (
  id bigint primary key,
  content text not null,
  note text,
  score integer not null,
  created_at timestamptz not null
);
"#,
    )
    .unwrap();

    let file = dir.join("queries.sqlm");
    let project = resolve_project(&[file.clone()], schema).unwrap();
    let mut checker = TypeChecker::new(&project);
    let sigs = checker.check_all().expect("all global safe built-ins should check");

    let sig = &sigs[&(file.canonicalize().unwrap(), "global_all".to_string())];
    let ret = sig.returns.as_ref().unwrap();
    assert_eq!(ret.get("day").unwrap().pg_type, "timestamptz");
    assert!(!ret.get("day").unwrap().nullable);
    assert_eq!(ret.get("prefix").unwrap().pg_type, "text");
    assert_eq!(ret.get("suffix").unwrap().pg_type, "text");
    assert_eq!(ret.get("len").unwrap().pg_type, "integer");
    assert_eq!(ret.get("trimmed").unwrap().pg_type, "text");
    assert_eq!(ret.get("note_safe").unwrap().pg_type, "text");
    assert!(!ret.get("note_safe").unwrap().nullable);
    assert!(ret.get("non_empty").unwrap().nullable);
    assert_eq!(ret.get("clamped").unwrap().pg_type, "integer");
    assert_eq!(ret.get("matched").unwrap().pg_type, "text[]");
    assert!(ret.get("matched").unwrap().nullable);
    assert_eq!(ret.get("jv").unwrap().pg_type, "text");
    assert!(ret.get("jv").unwrap().nullable);
    assert_eq!(ret.get("rn").unwrap().pg_type, "bigint");
    assert!(!ret.get("rn").unwrap().nullable);
    assert_eq!(ret.get("prev_score").unwrap().pg_type, "integer");
    assert!(ret.get("prev_score").unwrap().nullable);
    assert_eq!(ret.get("idx").unwrap().pg_type, "integer");
    assert_eq!(ret.get("tag").unwrap().pg_type, "text");
    assert!(ret.get("tag").unwrap().nullable);

    let compiler = Compiler::new(&project);
    let pure = compiler.compile_definition(&file, "dedupe_pure").unwrap();
    assert!(
        pure.sql.contains("WITH with_length_1 AS NOT MATERIALIZED"),
        "immutable global built-in should allow CTE dedupe:\n{}",
        pure.sql
    );
    let vol = compiler
        .compile_definition(&file, "no_dedupe_volatile")
        .unwrap();
    assert!(
        !vol.sql.contains("WITH with_random_1"),
        "volatile global built-in random() must prevent CTE dedupe:\n{}",
        vol.sql
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_unknown_calls_error_with_did_you_mean_and_unsafe_requires_import() {
    let dir = unique_temp_dir("unknown_and_unsafe");
    write_file(
        &dir.join("bad.sqlm"),
        r#"
query typo_length() as (
  from messages m
  select lenght(m.content) as n
);

query typo_date_trunc() as (
  from messages m
  select date_truc('day', m.created_at) as d
);

query totally_unknown() as (
  from messages m
  select zzz_not_a_real_fn(m.content) as x
);

query typo_window() as (
  from messages m
  select row_numbr() over (order by m.id) as rn
);

query typo_srf() as (
  from generate_seris(1, 5) gs
  select gs.generate_seris
);

query unimported_unsafe_read() as (
  from messages m
  select pg_read_file('/etc/passwd') as f
);

query unimported_unsafe_sleep() as (
  from messages m
  select pg_sleep(1) as s
);
"#,
    );

    write_file(
        &dir.join("explicit_unsafe.sqlm"),
        r#"
from 'pg/unsafe' import pg_read_file, pg_sleep;

query allowed_unsafe() as (
  from messages m
  select pg_read_file('/tmp/ok') as f, pg_sleep(0.1) as s
);
"#,
    );

    let schema = parse_schema(
        r#"
create table messages (
  id bigint primary key,
  content text not null,
  created_at timestamptz not null
);
"#,
    )
    .unwrap();

    let bad = dir.join("bad.sqlm");
    let ok = dir.join("explicit_unsafe.sqlm");
    let project = resolve_project(&[bad.clone(), ok.clone()], schema).unwrap();
    let mut checker = TypeChecker::new(&project);

    let e1 = checker.infer_definition(&bad, "typo_length").unwrap_err();
    assert!(
        e1.iter()
            .any(|d| d.message.contains("Unknown function 'lenght'") && d.message.contains("did you mean 'length'?")),
        "expected did-you-mean length error, got: {e1:#?}"
    );

    let e2 = checker
        .infer_definition(&bad, "typo_date_trunc")
        .unwrap_err();
    assert!(
        e2.iter().any(|d| d.message.contains("Unknown function 'date_truc'")
            && d.message.contains("did you mean 'date_trunc'?")),
        "expected did-you-mean date_trunc error, got: {e2:#?}"
    );

    let e3 = checker
        .infer_definition(&bad, "totally_unknown")
        .unwrap_err();
    assert!(
        e3.iter().any(|d| d.message == "Unknown function 'zzz_not_a_real_fn'"),
        "expected plain unknown function error without bogus hint, got: {e3:#?}"
    );

    let e4 = checker.infer_definition(&bad, "typo_window").unwrap_err();
    assert!(
        e4.iter().any(|d| d.message.contains("Unknown function 'row_numbr'")
            && d.message.contains("did you mean 'row_number'?")),
        "expected did-you-mean row_number error, got: {e4:#?}"
    );

    let e5 = checker.infer_definition(&bad, "typo_srf").unwrap_err();
    assert!(
        e5.iter().any(|d| d.message.contains("Unknown function 'generate_seris'")
            && d.message.contains("did you mean 'generate_series'?")),
        "expected did-you-mean generate_series error, got: {e5:#?}"
    );

    let e6 = checker
        .infer_definition(&bad, "unimported_unsafe_read")
        .unwrap_err();
    assert!(
        e6.iter().any(|d| d.message.contains("pg_read_file")
            && d.message.contains("from 'pg/unsafe' import pg_read_file;")),
        "expected pg/unsafe import hint for pg_read_file, got: {e6:#?}"
    );

    let e7 = checker
        .infer_definition(&bad, "unimported_unsafe_sleep")
        .unwrap_err();
    assert!(
        e7.iter().any(|d| d.message.contains("pg_sleep")
            && d.message.contains("from 'pg/unsafe' import pg_sleep;")),
        "expected pg/unsafe import hint for pg_sleep, got: {e7:#?}"
    );

    // Explicit `from 'pg/unsafe' import ...` works cleanly!
    let sig_ok = checker.infer_definition(&ok, "allowed_unsafe").unwrap();
    assert_eq!(sig_ok.returns.unwrap().get("f").unwrap().pg_type, "text");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_cross_package_pg_version_verification_and_global_builtin_hover() {
    let base = unique_temp_dir("cross_pkg_verify");
    let pg17_dir = base.join("pg17_mock");
    let pkg_dir = base.join("pkg_uses_pg17");
    let app_dir = base.join("app");

    // Mock PG 17 package declaring a function that does NOT exist in bundled PG 14.
    write_file(
        &pg17_dir.join("sqlm.toml"),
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
        &pg17_dir.join("src/pg.sqlm"),
        r#"
export extern strict immutable expr pg17_only_hash($x text) returns bigint;
"#,
    );

    // Dependency package `pkg_uses_pg17` pins `pg17_mock` and calls `pg17_only_hash` globally!
    write_file(
        &pkg_dir.join("sqlm.toml"),
        r#"
[package]
name = "pkg_uses_pg17"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/lib.sqlm"

[dependencies]
pg = { path = "../pg17_mock" }
"#,
    );
    write_file(
        &pkg_dir.join("src/lib.sqlm"),
        r#"
export expr hash_label($x text) as ( pg17_only_hash($x) );
"#,
    );

    // Case 1: Root targets default bundled PG 14 -> cross-package call-site verification FAILS!
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
pkg_uses_pg17 = { path = "../pkg_uses_pg17" }
"#,
    );
    write_file(&app_dir.join("schema.sql"), "create table items (name text not null, created_at timestamptz not null);");
    write_file(
        &app_dir.join("src/app.sqlm"),
        r#"
from 'pkg_uses_pg17' import hash_label;

query q() as (
  from items
  select hash_label(name) as h, date_trunc('day', created_at) as day
);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = sqlm::load_schema(&app_dir.join("schema.sql")).unwrap();
    let entry = app_dir.join("src/app.sqlm");

    let (project, res_diags) =
        resolve_project_with_config(&[entry.clone()], schema.clone(), Some(&cfg), &HashMap::new());
    assert!(
        res_diags.iter().all(|d| d.severity != Severity::Error),
        "unexpected resolve errors: {res_diags:#?}"
    );

    let mut checker = TypeChecker::new(&project);
    let err = checker
        .check_all()
        .expect_err("pg17_only_hash missing from root target pg 14 should fail verification");
    assert!(
        err.iter()
            .any(|d| d.message.contains("Built-in missing from target")
                && d.message.contains("pkg_uses_pg17")
                && d.message.contains("pg17_only_hash")),
        "expected Built-in missing from target diagnostic, got: {err:#?}"
    );

    // Compiler also rejects it!
    let comp_err = Compiler::new(&project)
        .compile_definition(&entry, "q")
        .expect_err("compile_definition must enforce cross-package pg verification");
    assert!(
        comp_err
            .iter()
            .any(|d| d.message.contains("Built-in missing from target"))
    );

    // LSP hover on unimported global `date_trunc` shows real Postgres overloads & doc comments!
    let analysis = Analysis::for_file(&entry, Some(&app_dir.join("schema.sql")), &HashMap::new());
    let src = std::fs::read_to_string(&entry).unwrap();
    let dt_pos = src.find("date_trunc").unwrap() + 2;
    let hover = analysis
        .hover(&entry, TextSize::from(dt_pos as u32))
        .expect("hover on global built-in date_trunc");
    assert!(
        hover.contents.contains("strict immutable expr date_trunc")
            && hover.contents.contains("strict stable expr date_trunc"),
        "unexpected hover contents: {}",
        hover.contents
    );
    assert!(
        hover.doc.as_deref().is_some_and(|d| d.contains("truncate")),
        "expected pg_description doc comment on global date_trunc hover, got: {:?}",
        hover.doc
    );

    // Case 2: Root overrides `[dependencies] pg` with `pg17_mock` -> passes cleanly!
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
pg = { path = "../pg17_mock" }
pkg_uses_pg17 = { path = "../pkg_uses_pg17" }
"#,
    );
    write_file(
        &app_dir.join("src/app.sqlm"),
        r#"
from 'pkg_uses_pg17' import hash_label;

query q() as (
  from items
  select hash_label(name) as h
);
"#,
    );
    let cfg2 = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let (project2, res_diags2) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg2), &HashMap::new());
    assert!(res_diags2.is_empty(), "unexpected resolve errors: {res_diags2:#?}");
    let mut checker2 = TypeChecker::new(&project2);
    let sigs2 = checker2
        .check_all()
        .expect("matching pg 17 target should pass verification");
    assert_eq!(
        sigs2[&(entry.canonicalize().unwrap(), "q".to_string())]
            .returns
            .as_ref()
            .unwrap()
            .get("h")
            .unwrap()
            .pg_type,
        "bigint"
    );

    let _ = std::fs::remove_dir_all(&base);
}
