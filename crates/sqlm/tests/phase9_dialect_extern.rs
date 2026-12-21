use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sqlm::{
    Analysis, CodegenOptions, Compiler, Dialect, TargetLang, TypeChecker, generate, load_config,
    load_schema, parse_sqlm, resolve_project_with_config,
};

fn tmp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sqlm_p9_{label}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn write_mini_pg_package(pg_dir: &Path) {
    write_file(
        &pg_dir.join("sqlm.toml"),
        r#"
[package]
name = "pg"
version = "16.0.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/pg.sqlm"
"#,
    );
    write_file(
        &pg_dir.join("src/pg.sqlm"),
        r#"
-- Truncate timestamp with time zone to specified units.
export extern strict immutable expr date_trunc($field text, $source timestamptz) returns timestamptz;
export extern strict immutable expr date_trunc($field text, $source timestamp) returns timestamp;
export extern strict immutable expr date_trunc($field text, $source interval) returns interval;

export extern stable expr now() returns timestamptz!;
export extern volatile expr random() returns double precision!;
export extern volatile expr custom_nonce() returns bigint!;
export extern immutable expr concat(...$args any) returns text!;
export extern strict immutable expr lower($s text) returns text;
export extern strict immutable expr length($s text) returns integer;
export extern strict immutable expr to_epoch($ts timestamptz) returns bigint;

-- Strict function that can still return NULL on non-null input.
export extern strict immutable expr regexp_match($s text, $pat text) returns text[]?;

-- Overloaded numeric function to test preferred-type tie-breaking.
export extern strict immutable expr round($v numeric) returns numeric;
export extern strict immutable expr round($v double precision) returns double precision;

-- Compatible polymorphism.
export extern immutable expr pick_common<C: compatible>($a C, $b C) returns C?;

-- Window functions.
export extern window row_number() returns bigint!;
export extern window lag<T>($value T) returns T?;

-- Aggregates.
export extern agg count() returns bigint!;
export extern agg count($value any) returns bigint!;
export extern agg sum($value smallint) returns bigint;
export extern agg sum($value integer) returns bigint;
export extern agg sum($value bigint) returns numeric;
export extern agg sum($value numeric) returns numeric;
export extern agg array_agg<T: nonarray>($value T) returns T[];

-- Set-returning functions.
export extern strict immutable fn generate_series($start bigint, $stop bigint) returns table { generate_series bigint! };
export extern strict immutable fn jsonb_each($from_json jsonb) returns table { key text!, value jsonb };
export extern strict immutable fn unnest<T>($arr T[]) returns table { unnest T? };
"#,
    );
}

#[test]
fn test_extern_kinds_overloads_polymorphism_and_nullability() {
    let root = tmp_dir("extern_core");
    let pg_dir = root.join("pg");
    let app_dir = root.join("app");
    write_mini_pg_package(&pg_dir);

    write_file(
        &app_dir.join("sqlm.toml"),
        "schema = \"schema.sql\"\ndialect = \"postgres\"\n[dependencies]\npg = { path = \"../pg\" }\n",
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table events (
    id bigint primary key,
    seq integer not null,
    amount numeric(10, 2) not null,
    label text not null,
    note text,
    tags text[] not null,
    created_at timestamptz not null,
    local_ts timestamp,
    payload jsonb not null
);
"#,
    );

    let main_sqlm = app_dir.join("main.sqlm");
    write_file(
        &main_sqlm,
        r#"
from 'pg' import
    date_trunc,
    now,
    concat,
    lower,
    length,
    to_epoch,
    regexp_match,
    round,
    pick_common,
    row_number,
    lag,
    count,
    sum,
    array_agg,
    generate_series,
    jsonb_each,
    unnest;

query scalar_and_window() as (
    from events e
    select
        date_trunc('day', e.created_at) as d_tz,
        date_trunc('day', e.local_ts) as d_ts,
        to_epoch('2026-01-01') as ep_lit,
        now() as ts_now,
        concat(e.label, ':', e.note) as joined,
        lower(e.label) as low_nn,
        lower(e.note) as low_null,
        length(e.label) as len_nn,
        regexp_match(e.label, '^[a-z]+') as rx,
        round(e.seq) as rounded_int,
        pick_common(e.seq, e.amount) as widened,
        row_number() over (order by e.id) as rn,
        lag(e.label) over (order by e.id) as prev_label
);

query agg_grouped() as (
    from events e
    group by e.label
    select
        e.label,
        count(*) as n,
        sum(e.seq) as sum_seq,
        sum(e.id) as sum_id,
        array_agg(e.label) as labels
);

query srf_queries() as (
    from generate_series(1, 10) gs
    join unnest(ARRAY_PLACEHOLDER) u on true
    select gs.generate_series
);

query srf_typed($doc jsonb, $tags text[]) as (
    from generate_series(1, 5) gs
    join jsonb_each($doc) kv on true
    join unnest($tags) t on true
    select gs.generate_series, kv.key, kv.value, t.unnest
);
"#,
    );

    // Fix srf_queries to avoid unknown identifier ARRAY_PLACEHOLDER
    let fixed_main = std::fs::read_to_string(&main_sqlm)
        .unwrap()
        .replace(
            "query srf_queries() as (\n    from generate_series(1, 10) gs\n    join unnest(ARRAY_PLACEHOLDER) u on true\n    select gs.generate_series\n);\n\n",
            "",
        );
    write_file(&main_sqlm, &fixed_main);

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&cfg.schema_path()).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[main_sqlm.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "{diags:?}");

    let mut tc = TypeChecker::new(&project);
    let s1 = tc.infer_definition(&main_sqlm, "scalar_and_window").unwrap();
    assert_eq!(
        s1.format(),
        "scalar_and_window() → {d_tz timestamptz!, d_ts timestamp?, ep_lit bigint!, ts_now timestamptz!, joined text!, low_nn text!, low_null text?, len_nn integer!, rx text[]?, rounded_int double precision!, widened numeric?, rn bigint!, prev_label text?}"
    );

    let s2 = tc.infer_definition(&main_sqlm, "agg_grouped").unwrap();
    assert_eq!(
        s2.format(),
        "agg_grouped() → {label text!, n bigint!, sum_seq bigint!, sum_id numeric!, labels text[]!}"
    );

    let s3 = tc.infer_definition(&main_sqlm, "srf_typed").unwrap();
    assert_eq!(
        s3.format(),
        "srf_typed($doc jsonb, $tags text[]) → {generate_series bigint!, key text!, value jsonb!, unnest text?}"
    );

    // Position and constraint errors
    let bad_file = app_dir.join("bad.sqlm");
    write_file(
        &bad_file,
        r#"
from 'pg' import row_number, generate_series, lower, array_agg, date_trunc;

query win_without_over() as (from events e select row_number() as rn);
query srf_in_select() as (from events e select generate_series(1, 5) as g);
query expr_in_from() as (from lower('x') l select l.x);
query array_of_array() as (from events e group by e.id select array_agg(e.tags) as bad);
query ambig_date_trunc() as (from events e select date_trunc('day', '2026-01-01') as d);
"#,
    );
    let schema2 = load_schema(&cfg.schema_path()).unwrap();
    let (bad_proj, bad_diags) =
        resolve_project_with_config(&[bad_file.clone()], schema2, Some(&cfg), &HashMap::new());
    assert!(bad_diags.is_empty(), "{bad_diags:?}");
    let mut bad_tc = TypeChecker::new(&bad_proj);

    let e1 = bad_tc.infer_definition(&bad_file, "win_without_over").unwrap_err();
    assert!(e1[0].message.contains("OVER"), "{e1:?}");

    let e2 = bad_tc.infer_definition(&bad_file, "srf_in_select").unwrap_err();
    assert!(e2[0].message.contains("FROM/JOIN/WITH"), "{e2:?}");

    let e3 = bad_tc.infer_definition(&bad_file, "expr_in_from").unwrap_err();
    assert!(e3[0].message.contains("FROM/JOIN/WITH"), "{e3:?}");

    let e4 = bad_tc.infer_definition(&bad_file, "array_of_array").unwrap_err();
    assert!(e4[0].message.contains("No matching overload"), "{e4:?}");

    let e5 = bad_tc.infer_definition(&bad_file, "ambig_date_trunc").unwrap_err();
    assert!(
        e5[0].message.contains("Ambiguous call") && e5[0].message.contains("::type"),
        "{e5:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_extern_alias_emission_volatility_dedupe_and_lsp() {
    let root = tmp_dir("alias_vol");
    let pg_dir = root.join("pg");
    let app_dir = root.join("app");
    write_mini_pg_package(&pg_dir);

    write_file(
        &app_dir.join("sqlm.toml"),
        "schema = \"schema.sql\"\ndialect = \"postgres\"\n[dependencies]\npg = { path = \"../pg\" }\n",
    );
    write_file(
        &app_dir.join("schema.sql"),
        "create table users (id bigint primary key, created_at timestamptz not null);\n",
    );
    let main_sqlm = app_dir.join("main.sqlm");
    let main_src = r#"
from 'pg' import date_trunc as trunc, custom_nonce, generate_series as gen_s;

fn volatile_users() as (
    from users u
    where u.id = custom_nonce()
    select u.id
);

query test_alias_and_vol() as (
    from volatile_users() a
    join volatile_users() b on a.id = b.id
    join gen_s(1, 3) gs on true
    select trunc('day', gs.generate_series::text::timestamptz) as d
);
"#;
    write_file(&main_sqlm, main_src);

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&cfg.schema_path()).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[main_sqlm.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "{diags:?}");

    let compiled = Compiler::new(&project)
        .compile_definition(&main_sqlm, "test_alias_and_vol")
        .unwrap();

    // Aliased externs MUST emit their original names in SQL!
    assert!(compiled.sql.contains("SELECT date_trunc("), "{}", compiled.sql);
    assert!(!compiled.sql.contains("SELECT trunc("), "{}", compiled.sql);
    assert!(compiled.sql.contains("generate_series("), "{}", compiled.sql);
    assert!(!compiled.sql.contains("gen_s("), "{}", compiled.sql);

    // `volatile_users()` calls volatile extern `custom_nonce()`, so calling it twice
    // MUST NOT deduplicate/lift it into a shared WITH CTE!
    assert!(
        !compiled.sql.starts_with("WITH "),
        "volatile fn call should not be deduplicated into a CTE:\n{}",
        compiled.sql
    );

    // LSP hover & goto-definition on `trunc` jump to `date_trunc` in pg.sqlm with doc comment
    let analysis = Analysis::for_file(&main_sqlm, None, &HashMap::new());
    let call_off = main_src.find("trunc('day'").unwrap() as u32;
    let hover = analysis.hover(&main_sqlm, call_off.into()).unwrap();
    assert!(hover.contents.contains("date_trunc"), "{}", hover.contents);
    assert!(
        hover
            .doc
            .as_deref()
            .unwrap_or("")
            .contains("Truncate timestamp"),
        "{:?}",
        hover.doc
    );
    let goto = analysis.goto_definition(&main_sqlm, call_off.into()).unwrap();
    assert_eq!(goto.path, pg_dir.join("src/pg.sqlm").canonicalize().unwrap());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_extern_type_and_array_codegen_and_call_site_verification() {
    let root = tmp_dir("ext_type_codegen");
    let vec_dir = root.join("pgvector");
    let pg17_dir = root.join("pg17");
    let app_dir = root.join("app");

    write_file(
        &vec_dir.join("sqlm.toml"),
        "[package]\nname = \"pgvector\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n",
    );
    write_file(
        &vec_dir.join("lib.sqlm"),
        r#"
export extern type vector;
export extern strict immutable expr cosine_distance($a vector, $b vector) returns double precision;
"#,
    );

    write_file(
        &pg17_dir.join("sqlm.toml"),
        "[package]\nname = \"pg\"\nversion = \"17.0.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"pg.sqlm\"\n",
    );
    write_file(
        &pg17_dir.join("pg.sqlm"),
        r#"
export extern strict immutable expr pg17_only($x text) returns text;
export extern strict immutable expr changed_vol($x text) returns text;
"#,
    );

    write_file(
        &app_dir.join("sqlm.toml"),
        "schema = \"schema.sql\"\ndialect = \"postgres\"\n[dependencies]\npgvector = { path = \"../pgvector\" }\npg = { path = \"../pg17\" }\n",
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table docs (
    id text primary key,
    tags text[] not null,
    embedding vector(1536) not null
);
"#,
    );
    let qfile = app_dir.join("queries.sqlm");
    write_file(
        &qfile,
        r#"
from 'pgvector' import vector, cosine_distance;
from 'pg' import pg17_only, changed_vol;

query nearest_docs($query_vec vector, $filter_tags text[]) as (
    from docs d
    select
        d.id,
        d.tags,
        d.embedding,
        cosine_distance(d.embedding, $query_vec) as dist,
        pg17_only(d.id) as p17,
        changed_vol(d.id) as cv
);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&cfg.schema_path()).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[qfile.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "{diags:?}");
    assert!(project.extern_types.contains("vector"));

    // Type check & verify recorded call sites
    let mut tc = TypeChecker::new(&project);
    let sig = tc.infer_definition(&qfile, "nearest_docs").unwrap();
    assert_eq!(
        sig.format(),
        "nearest_docs($query_vec vector, $filter_tags text[]) → {id text!, tags text[]!, embedding vector!, dist double precision!, p17 text!, cv text!}"
    );

    // Re-resolve recorded calls against a Postgres 16 target where `pg17_only` is missing
    // and `changed_vol` is volatile instead of immutable!
    let pg16_parsed = parse_sqlm(
        "export extern strict volatile expr changed_vol($x text) returns text;\n\
         export extern strict immutable expr cosine_distance($a vector, $b vector) returns double precision;\n",
    );
    let (pg16_mod, pg16_errs) =
        sqlm::ast::lower_module(&pg16_parsed.syntax, PathBuf::from("pg16.sqlm"), String::new());
    assert!(pg16_errs.is_empty(), "{pg16_errs:?}");
    let mut target_map: HashMap<String, Vec<sqlm::ExternDecl>> = HashMap::new();
    for ext in pg16_mod.externs {
        target_map.entry(ext.name.clone()).or_default().push(ext);
    }
    let compat_errors =
        Dialect::builtin_pg().verify_recorded_calls(tc.recorded_extern_calls(), &target_map, "pg 16.0.0");
    assert!(
        compat_errors
            .iter()
            .any(|e| e.contains("pg17_only") && e.contains("missing")),
        "{compat_errors:?}"
    );
    assert!(
        compat_errors
            .iter()
            .any(|e| e.contains("changed_vol") && e.contains("volatility")),
        "{compat_errors:?}"
    );
    assert!(
        !compat_errors.iter().any(|e| e.contains("cosine_distance")),
        "{compat_errors:?}"
    );

    // Codegen: opaque `vector` -> `str` / `string`, `text[]` -> `list[str]` / `string[]`
    let compiled = Compiler::new(&project).compile_all().unwrap();
    let mut py_opts = CodegenOptions::new(TargetLang::PythonAsyncpg);
    py_opts.extern_types = project.extern_types.clone();
    let py = generate(&compiled, &py_opts).unwrap();
    assert!(py.contains("tags: list[str]"), "{py}");
    assert!(py.contains("embedding: str"), "{py}");
    assert!(py.contains("query_vec: str"), "{py}");
    assert!(py.contains("filter_tags: list[str]"), "{py}");

    let mut ts_opts = CodegenOptions::new(TargetLang::TypeScriptPg);
    ts_opts.extern_types = project.extern_types.clone();
    let ts = generate(&compiled, &ts_opts).unwrap();
    assert!(ts.contains("tags: string[];"), "{ts}");
    assert!(ts.contains("embedding: string;"), "{ts}");
    assert!(ts.contains("queryVec: string"), "{ts}");
    assert!(ts.contains("filterTags: string[]"), "{ts}");

    let _ = std::fs::remove_dir_all(&root);
}
