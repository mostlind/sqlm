use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rowan::TextSize;
use sqlm::{
    Analysis, Compiler, Severity, TypeChecker, load_config, load_schema, parse_schema,
    resolve_project_with_config,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sqlm_phase11_{label}_{}_{}",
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

fn write_stripe_pkg(pkg_dir: &Path) {
    write_file(
        &pkg_dir.join("sqlm.toml"),
        r#"
[package]
name = "sqlm_stripe"
version = "0.2.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.exports]
"." = "src/revenue.sqlm"
"#,
    );
    write_file(
        &pkg_dir.join("src/requires.sqlm"),
        r#"
-- Stripe charge rows required by sqlm_stripe.
requires table stripe.charges {
  id text,
  customer text?,
  amount bigint,
  currency text,
  created timestamptz
};
"#,
    );
    write_file(
        &pkg_dir.join("src/revenue.sqlm"),
        r#"
fn positive_rows($t table { amount bigint, .. }) as (
  from $t
  where amount > 0
);

export fn all_charges() as (
  from stripe.charges
  select *
);

export fn qualified_star_charges() as (
  from stripe.charges
  where stripe.charges.amount > 0
  select stripe.charges.*
);

export fn revenue_by_day($since date) as (
  from stripe.charges
  where created >= $since
  group by created::date, currency
  select created::date as day, currency, sum(amount) as amount
);

export fn positive_charges() as (
  from positive_rows(stripe.charges)
  select *
);
"#,
    );
}

#[test]
fn test_stripe_fixture_package_remapped_binding_and_hidden_extra_columns() {
    let base = unique_temp_dir("stripe_fixture");
    let pkg_dir = base.join("sqlm_stripe");
    let app_dir = base.join("app");

    write_stripe_pkg(&pkg_dir);

    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
sqlm_stripe = { path = "../sqlm_stripe" }

[table_bindings]
"Stripe.Charges" = "Fivetran_Stripe.Charge"
"#,
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table users (
  id text primary key,
  email text not null
);

create table fivetran_stripe.charge (
  id text primary key,
  customer text,
  amount bigint not null,
  currency varchar(16) not null,
  created timestamp with time zone not null,
  secret_internal_col text not null,
  extra_meta jsonb
);
"#,
    );
    write_file(
        &app_dir.join("src/reports.sqlm"),
        r#"
from 'sqlm_stripe' import all_charges, qualified_star_charges, revenue_by_day, positive_charges;

query dump_charges() as (
  from all_charges()
  select *
);

query dump_qualified() as (
  from qualified_star_charges()
  select *
);

query daily_rev($since date) as (
  from revenue_by_day($since)
  select day, currency, amount
);

query pos_charges() as (
  from positive_charges()
  select *
);

query deduped_charges() as (
  from all_charges() a
  join all_charges() b on a.id = b.id
  select a.id, b.amount
);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let entry = app_dir.join("src/reports.sqlm");

    let (project, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    let errors: Vec<_> = diags
        .iter()
        .filter(|d| d.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "unexpected resolve errors: {errors:#?}");

    let mut checker = TypeChecker::new(&project);
    let sigs = checker.check_all().expect("type-check should succeed");

    // 1. Extra columns on fivetran_stripe.charge stay hidden in exported row types.
    let dump_sig = &sigs[&(entry.canonicalize().unwrap(), "dump_charges".to_string())];
    let col_names: Vec<&str> = dump_sig
        .returns
        .as_ref()
        .unwrap()
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        col_names,
        vec!["id", "customer", "amount", "currency", "created"]
    );

    let compiler = Compiler::new(&project);

    // 2. Compiled SQL projects only the declared columns from fivetran_stripe.charge.
    let dump = compiler.compile_definition(&entry, "dump_charges").unwrap();
    assert!(
        dump.sql.contains("FROM fivetran_stripe.charge"),
        "expected physical table in SQL:\n{}",
        dump.sql
    );
    assert!(
        dump.sql
            .contains("SELECT id, customer, amount, currency, created"),
        "expected projected declared columns in SQL:\n{}",
        dump.sql
    );
    assert!(
        !dump.sql.contains("stripe.charges"),
        "logical required table name should not remain in compiled SQL:\n{}",
        dump.sql
    );
    assert!(
        !dump.sql.contains("secret_internal_col") && !dump.sql.contains("extra_meta"),
        "extra columns must not leak into compiled SQL:\n{}",
        dump.sql
    );

    // 3. Unaliased 3-part `stripe.charges.amount` & `stripe.charges.*` rewrite to `charges.*`.
    let qual = compiler
        .compile_definition(&entry, "dump_qualified")
        .unwrap();
    assert!(
        qual.sql.contains("WHERE charges.amount > 0"),
        "expected 3-part column ref rewritten to alias:\n{}",
        qual.sql
    );
    assert!(
        qual.sql.contains("SELECT charges.*"),
        "expected 3-part qualified star rewritten to alias:\n{}",
        qual.sql
    );
    assert!(
        !qual.sql.contains("stripe.charges"),
        "no logical table qualifier should remain:\n{}",
        qual.sql
    );

    // 4. Required table passed to a row-polymorphic fn is projected before entering the fn.
    let pos = compiler.compile_definition(&entry, "pos_charges").unwrap();
    let pos_cols: Vec<&str> = pos
        .signature
        .returns
        .as_ref()
        .unwrap()
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    assert_eq!(
        pos_cols,
        vec!["id", "customer", "amount", "currency", "created"]
    );
    assert!(
        pos.sql.contains("FROM fivetran_stripe.charge"),
        "expected bound table in polymorphic call:\n{}",
        pos.sql
    );
    assert!(!pos.sql.contains("stripe.charges"));

    // 5. Deduplication lifts duplicate calls to a single CTE referencing physical table.
    let dedup = compiler
        .compile_definition(&entry, "deduped_charges")
        .unwrap();
    assert!(
        dedup.sql.contains("WITH all_charges_1 AS NOT MATERIALIZED"),
        "expected lifted CTE:\n{}",
        dedup.sql
    );
    assert_eq!(
        dedup.sql.matches("FROM fivetran_stripe.charge").count(),
        1,
        "physical table scan should be deduplicated once in CTE:\n{}",
        dedup.sql
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_package_isolation_undeclared_tables_hidden_columns_and_misplaced_requires() {
    let base = unique_temp_dir("isolation");
    let pkg_dir = base.join("bad_pkg");
    let app_dir = base.join("app");

    write_file(
        &pkg_dir.join("sqlm.toml"),
        r#"
[package]
name = "bad_pkg"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.exports]
"." = "src/lib.sqlm"
"#,
    );
    write_file(
        &pkg_dir.join("src/requires.sqlm"),
        r#"
requires table charges {
  id text,
  amount bigint
};
"#,
    );
    // 1. References consumer's `users` (undeclared), 2. references hidden column `secret`,
    // 3. contains misplaced `requires table`, 4. defines `fn charges()` shadowing required table.
    write_file(
        &pkg_dir.join("src/lib.sqlm"),
        r#"
requires table other_tbl {
  id text
};

export fn charges() as (
  from charges select id
);

export fn peek_users() as (
  from users select id
);

export fn peek_hidden() as (
  from charges select secret
);
"#,
    );

    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
bad_pkg = { path = "../bad_pkg" }
"#,
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table users (id text primary key);
create table charges (id text primary key, amount bigint not null, secret text not null);
"#,
    );
    write_file(
        &app_dir.join("src/main.sqlm"),
        r#"
from 'bad_pkg' import peek_users, peek_hidden;

query q1() as (from peek_users() select id);
query q2() as (from peek_hidden() select secret);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let entry = app_dir.join("src/main.sqlm");

    let (project, res_diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    let res_msgs: Vec<&str> = res_diags.iter().map(|d| d.message.as_str()).collect();
    assert!(
        res_msgs.iter().any(|m| m.contains("Misplaced requires")),
        "expected Misplaced requires error, got: {res_msgs:#?}"
    );
    assert!(
        res_msgs
            .iter()
            .any(|m| m.contains("Fn shadows required table")),
        "expected Fn shadows required table error, got: {res_msgs:#?}"
    );

    let mut checker = TypeChecker::new(&project);
    let err_u = checker
        .infer_definition(&pkg_dir.join("src/lib.sqlm"), "peek_users")
        .expect_err("package must not see consumer schema.sql");
    assert!(
        err_u
            .iter()
            .any(|d| d.message.contains("Undeclared table 'users'")),
        "expected Undeclared table error, got: {err_u:#?}"
    );

    let err_h = checker
        .infer_definition(&pkg_dir.join("src/lib.sqlm"), "peek_hidden")
        .expect_err("package must not see extra columns");
    assert!(
        err_h
            .iter()
            .any(|d| d.message.contains("Unknown column 'secret'")),
        "expected Unknown column error, got: {err_h:#?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_transitive_requirement_bubbling_and_shared_global_binding() {
    let base = unique_temp_dir("transitive");
    let stripe_dir = base.join("sqlm_stripe");
    let finance_dir = base.join("acme_finance");
    let billing_dir = base.join("sqlm_billing");
    let app_dir = base.join("app");

    write_stripe_pkg(&stripe_dir);

    // Middle package `acme_finance` depends on `sqlm_stripe` without re-declaring `stripe.charges`.
    write_file(
        &finance_dir.join("sqlm.toml"),
        r#"
[package]
name = "acme_finance"
version = "1.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/index.sqlm"

[dependencies]
sqlm_stripe = { path = "../sqlm_stripe" }
"#,
    );
    write_file(
        &finance_dir.join("src/index.sqlm"),
        r#"
from 'sqlm_stripe' import revenue_by_day;

export fn recent_revenue($since date) as (
  from revenue_by_day($since)
  where amount > 0
  select day, currency, amount
);
"#,
    );

    // Second package `sqlm_billing` ALSO requires `stripe.charges` with an additional column `paid boolean`.
    write_file(
        &billing_dir.join("sqlm.toml"),
        r#"
[package]
name = "sqlm_billing"
version = "0.5.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.exports]
"." = "src/index.sqlm"
"#,
    );
    write_file(
        &billing_dir.join("src/requires.sqlm"),
        r#"
requires table stripe.charges {
  id text,
  amount bigint,
  paid boolean
};
"#,
    );
    write_file(
        &billing_dir.join("src/index.sqlm"),
        r#"
export fn paid_charges() as (
  from stripe.charges
  where paid
  select id, amount
);
"#,
    );

    // Step 1: Unbound in root app -> error names the transitive chain!
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
acme_finance = { path = "../acme_finance" }
sqlm_billing = { path = "../sqlm_billing" }
"#,
    );
    write_file(&app_dir.join("schema.sql"), "create table users (id text primary key);");
    write_file(
        &app_dir.join("src/app.sqlm"),
        r#"
from 'acme_finance' import recent_revenue;
from 'sqlm_billing' import paid_charges;

query q_rev($since date) as (from recent_revenue($since) select *);
query q_paid() as (from paid_charges() select *);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let entry = app_dir.join("src/app.sqlm");

    let (_, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("Unbound required table: 'stripe.charges' (required by sqlm_stripe 0.2.0 via acme_finance 1.1.0)")
            && d.path.as_ref().is_some_and(|p| p.ends_with("app/sqlm.toml"))),
        "expected transitive chain diagnostic pointing at root sqlm.toml, got: {diags:#?}"
    );
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("Unbound required table: 'stripe.charges' (required by sqlm_billing 0.5.0)")),
        "expected second package's unbound diagnostic, got: {diags:#?}"
    );

    // Step 2: Bind globally in root, missing `paid` column -> sqlm_billing fails, sqlm_stripe passes.
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
acme_finance = { path = "../acme_finance" }
sqlm_billing = { path = "../sqlm_billing" }

[table_bindings]
"stripe.charges" = "fivetran_stripe.charge"
"#,
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table fivetran_stripe.charge (
  id text primary key,
  customer text,
  amount bigint not null,
  currency text not null,
  created timestamptz not null
);
"#,
    );
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let (_, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    assert_eq!(diags.len(), 1, "expected only sqlm_billing missing-col error: {diags:#?}");
    assert!(
        diags[0].message.contains("sqlm_billing 0.5.0")
            && diags[0].message.contains("paid boolean!")
            && diags[0]
                .path
                .as_ref()
                .is_some_and(|p| p.ends_with("app/schema.sql")),
        "unexpected diagnostic: {:#?}",
        diags[0]
    );

    // Step 3: Add `paid boolean not null` -> both packages check and compile cleanly!
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table fivetran_stripe.charge (
  id text primary key,
  customer text,
  amount bigint not null,
  currency text not null,
  created timestamptz not null,
  paid boolean not null
);
"#,
    );
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "expected zero errors, got: {diags:#?}");

    let compiler = Compiler::new(&project);
    let rev = compiler.compile_definition(&entry, "q_rev").unwrap();
    let paid = compiler.compile_definition(&entry, "q_paid").unwrap();
    assert!(rev.sql.contains("FROM fivetran_stripe.charge"));
    assert!(paid.sql.contains("FROM fivetran_stripe.charge"));
    assert!(!rev.sql.contains("stripe.charges"));
    assert!(!paid.sql.contains("stripe.charges"));

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_compatibility_matrix_including_modifiers_varchar_and_domains() {
    let base = unique_temp_dir("compat");
    let pkg_dir = base.join("compat_pkg");
    let app_dir = base.join("app");

    write_file(
        &pkg_dir.join("sqlm.toml"),
        r#"
[package]
name = "compat_pkg"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.exports]
"." = "src/lib.sqlm"
"#,
    );
    write_file(
        &pkg_dir.join("src/requires.sqlm"),
        r#"
requires table events {
  strict_text text!,
  opt_text text?,
  big_num bigint,
  var_text text,
  amt numeric,
  email_col text,
  email_arr text[],
  needed_col text
};
"#,
    );
    write_file(
        &pkg_dir.join("src/lib.sqlm"),
        r#"
export fn get_events() as (
  from events select *
);
"#,
    );
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
compat_pkg = { path = "../compat_pkg" }
"#,
    );
    write_file(
        &app_dir.join("src/main.sqlm"),
        r#"
from 'compat_pkg' import get_events;
query q() as (from get_events() select *);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let entry = app_dir.join("src/main.sqlm");

    // Case 1: All valid rows of the compatibility table (auto-bound by matching name `events`):
    // - text! vs text not null -> OK
    // - text? vs text not null -> OK (non-null satisfies nullable)
    // - bigint vs int8 not null -> OK
    // - text vs varchar(255) not null -> OK
    // - numeric vs numeric(12,2) not null -> OK
    // - text vs domain over text -> OK
    // - text[] vs domain[] -> OK
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create domain email as text check (value like '%@%');

create table events (
  strict_text text not null,
  opt_text text not null,
  big_num int8 not null,
  var_text varchar(255) not null,
  amt numeric(12, 2) not null,
  email_col email not null,
  email_arr email[] not null,
  needed_col text not null
);
"#,
    );
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(
        diags.is_empty(),
        "valid compatibility matrix should have 0 errors, got: {diags:#?}"
    );
    let mut checker = TypeChecker::new(&project);
    checker.check_all().unwrap();

    // Case 2: All error rows of the compatibility table:
    // - strict_text: nullable text -> Error
    // - big_num: integer (not bigint) -> Error (no widening in v1)
    // - needed_col: missing -> Error
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create domain email as text;

create table events (
  strict_text text,
  opt_text text not null,
  big_num integer not null,
  var_text varchar(255) not null,
  amt numeric(12, 2) not null,
  email_col email not null,
  email_arr email[] not null
);
"#,
    );
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let (_, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    let msgs: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
    assert!(
        msgs.iter()
            .any(|m| m.contains("strict_text") && m.contains("requires non-null")),
        "expected nullable violation for strict_text, got: {msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("big_num") && m.contains("expects type 'bigint'") && m.contains("'integer'")),
        "expected bigint vs integer error, got: {msgs:#?}"
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("needed_col") && m.contains("missing")),
        "expected missing column error, got: {msgs:#?}"
    );
    // Every compatibility error must point to root schema.sql, never inside compat_pkg.
    for d in &diags {
        assert!(
            d.path.as_ref().is_some_and(|p| p.ends_with("app/schema.sql")),
            "error should point to consumer schema.sql, got: {d:#?}"
        );
    }

    // Case 3: Explicit [table_bindings] mapping to a nonexistent physical table -> error at sqlm.toml.
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
compat_pkg = { path = "../compat_pkg" }

[table_bindings]
events = "missing_schema.nonexistent"
"#,
    );
    let cfg_missing = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema_empty = parse_schema("create table other (id text primary key);").unwrap();
    let (_, diags) = resolve_project_with_config(
        &[entry],
        schema_empty,
        Some(&cfg_missing),
        &HashMap::new(),
    );
    assert!(
        diags.iter().any(|d| d
            .message
            .contains("mapped to 'missing_schema.nonexistent' in [table_bindings]")
            && d.path.as_ref().is_some_and(|p| p.ends_with("app/sqlm.toml"))),
        "expected missing bound table error at sqlm.toml, got: {diags:#?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_project_level_requires_standalone_package_check_and_lsp() {
    let base = unique_temp_dir("lsp_and_standalone");
    let pkg_dir = base.join("sqlm_stripe");
    let app_dir = base.join("app");

    write_stripe_pkg(&pkg_dir);

    // 1. Standalone package `sqlm check` with NO schema.sql succeeds!
    let bin = env!("CARGO_BIN_EXE_sqlm");
    let out = Command::new(bin)
        .current_dir(&pkg_dir)
        .arg("check")
        .output()
        .expect("run sqlm check in standalone package");
    assert!(
        out.status.success(),
        "standalone package sqlm check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("revenue_by_day($since date)"),
        "expected signature output:\n{stdout}"
    );

    // 2. Consuming workspace: test LSP hover, goto-def, and completions inside package module
    //    AND project-level `requires` file alongside `schema.sql`.
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]
requires = "src/requires.sqlm"

[dependencies]
sqlm_stripe = { path = "../sqlm_stripe" }

[table_bindings]
"stripe.charges" = "fivetran_stripe.charge"
"ext.audit_log" = "raw.audit"
"#,
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table users (id text primary key, email text not null);
create table fivetran_stripe.charge (
  id text primary key,
  customer text,
  amount bigint not null,
  currency text not null,
  created timestamptz not null,
  secret_internal_col text not null
);
create table raw.audit (
  id text primary key,
  action text not null,
  extra_debug text
);
"#,
    );
    write_file(
        &app_dir.join("src/requires.sqlm"),
        r#"
requires table ext.audit_log {
  id text,
  action text
};
"#,
    );
    write_file(
        &app_dir.join("src/app.sqlm"),
        r#"
from 'sqlm_stripe' import revenue_by_day;

query recent_audit() as (
  from ext.audit_log
  select *
);

query rev($since date) as (
  from revenue_by_day($since)
  select *
);
"#,
    );

    // Compile project-level required table and verify hidden column enforcement.
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&app_dir.join("schema.sql")).unwrap();
    let app_file = app_dir.join("src/app.sqlm");
    let (project, diags) =
        resolve_project_with_config(&[app_file.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "unexpected errors: {diags:#?}");
    let compiler = Compiler::new(&project);
    let audit = compiler
        .compile_definition(&app_file, "recent_audit")
        .unwrap();
    assert!(audit.sql.contains("SELECT id, action"));
    assert!(audit.sql.contains("FROM raw.audit"));
    assert!(!audit.sql.contains("extra_debug"));

    // LSP Analysis from consuming workspace inspecting the dependency file `sqlm_stripe/src/revenue.sqlm`.
    let analysis = Analysis::for_workspace(&app_dir, &app_file, None, &HashMap::new());
    assert!(
        analysis
            .diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "unexpected workspace diagnostics: {:#?}",
        analysis.diagnostics
    );

    let pkg_rev = pkg_dir.join("src/revenue.sqlm").canonicalize().unwrap();
    let pkg_req = pkg_dir.join("src/requires.sqlm").canonicalize().unwrap();
    let pkg_src = std::fs::read_to_string(&pkg_rev).unwrap();

    // Hover on `stripe.charges` inside `revenue.sqlm` shows declared columns AND bound physical table.
    let pos = pkg_src.find("stripe.charges").unwrap() + 2;
    let hover = analysis
        .hover(&pkg_rev, TextSize::from(pos as u32))
        .expect("hover on required table");
    assert!(
        hover
            .contents
            .contains("requires table stripe.charges (bound to fivetran_stripe.charge)"),
        "unexpected hover contents: {}",
        hover.contents
    );
    assert!(
        !hover.contents.contains("secret_internal_col"),
        "hover must not leak extra physical columns: {}",
        hover.contents
    );

    // Goto-definition on `stripe.charges` jumps to `sqlm_stripe/src/requires.sqlm`.
    let goto = analysis
        .goto_definition(&pkg_rev, TextSize::from(pos as u32))
        .expect("goto-definition on required table");
    assert_eq!(goto.path, pkg_req);

    // Completion after `from ` inside package offers ONLY `stripe.charges`, never consumer `users`.
    let mut overrides = HashMap::new();
    let edited_pkg = "export fn tmp() as (\n  from \n);\n".to_string();
    let from_cursor = edited_pkg.find("from ").unwrap() + 5;
    overrides.insert(pkg_rev.clone(), edited_pkg);
    let analysis_comp = Analysis::for_workspace(&app_dir, &app_file, None, &overrides);
    let table_comps = analysis_comp.complete(&pkg_rev, TextSize::from(from_cursor as u32));
    let labels: Vec<&str> = table_comps.iter().map(|c| c.label.as_str()).collect();
    assert!(
        labels.contains(&"stripe.charges"),
        "expected stripe.charges in package FROM completions: {labels:?}"
    );
    assert!(
        !labels.contains(&"users") && !labels.contains(&"fivetran_stripe.charge"),
        "package FROM completions must not expose consumer schema tables: {labels:?}"
    );

    // Qualified column completion after `c.` inside package offers ONLY declared columns (never `secret_internal_col`).
    let mut overrides2 = HashMap::new();
    let edited_col = "export fn tmp() as (\n  from stripe.charges c\n  select c.\n);\n".to_string();
    let col_cursor = edited_col.find("c.").unwrap() + 2;
    overrides2.insert(pkg_rev.clone(), edited_col);
    let analysis_col = Analysis::for_workspace(&app_dir, &app_file, None, &overrides2);
    let col_comps = analysis_col.complete(&pkg_rev, TextSize::from(col_cursor as u32));
    let col_labels: Vec<&str> = col_comps.iter().map(|c| c.label.as_str()).collect();
    assert_eq!(
        col_labels,
        vec!["id", "customer", "amount", "currency", "created"]
    );

    let _ = std::fs::remove_dir_all(&base);
}
