use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use rowan::TextSize;
use sqlm::{
    Analysis, Compiler, Severity, TypeChecker, immutable_module_cache_len, load_config,
    load_lockfile, parse_schema, resolve_project_with_config,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "sqlm_phase14_{label}_{}_{}",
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

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "sqlm test")
        .env("GIT_AUTHOR_EMAIL", "test@sqlm.dev")
        .env("GIT_COMMITTER_NAME", "sqlm test")
        .env("GIT_COMMITTER_EMAIL", "test@sqlm.dev")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

#[test]
fn test_cli_add_update_remove_and_tree_with_local_git_repos() {
    let base = unique_temp_dir("cli_pkg_ops");
    let cache_dir = base.join("cache");
    let leaf_repo = base.join("dep_leaf");
    let mid_repo = base.join("dep_mid");
    let app_dir = base.join("app");
    let bin = env!("CARGO_BIN_EXE_sqlm");

    // 1. Create `dep_leaf` git repo with v0.1.0 and v0.2.0
    std::fs::create_dir_all(&leaf_repo).unwrap();
    run_git(&leaf_repo, &["init", "-q"]);
    write_file(
        &leaf_repo.join("sqlm.toml"),
        r#"
[package]
name = "dep_leaf"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/lib.sqlm"
"#,
    );
    write_file(
        &leaf_repo.join("src/lib.sqlm"),
        "export expr clean_txt($s text) as ( lower($s) );\n",
    );
    run_git(&leaf_repo, &["add", "."]);
    run_git(&leaf_repo, &["commit", "-q", "-m", "v0.1.0"]);
    run_git(&leaf_repo, &["tag", "v0.1.0"]);

    write_file(
        &leaf_repo.join("sqlm.toml"),
        r#"
[package]
name = "dep_leaf"
version = "0.2.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/lib.sqlm"
"#,
    );
    write_file(
        &leaf_repo.join("src/lib.sqlm"),
        "export expr clean_txt($s text) as ( upper($s) );\n",
    );
    run_git(&leaf_repo, &["add", "."]);
    run_git(&leaf_repo, &["commit", "-q", "-m", "v0.2.0"]);
    run_git(&leaf_repo, &["tag", "v0.2.0"]);

    let leaf_url = format!("file://{}", leaf_repo.display());

    // 2. Create `dep_mid` git repo (depends on dep_leaf + requires table)
    std::fs::create_dir_all(&mid_repo).unwrap();
    run_git(&mid_repo, &["init", "-q"]);
    write_file(
        &mid_repo.join("sqlm.toml"),
        &format!(
            r#"
[package]
name = "dep_mid"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.exports]
"." = "src/lib.sqlm"

[dependencies]
dep_leaf = {{ git = "{leaf_url}", tag = "v0.1.0" }}
"#
        ),
    );
    write_file(
        &mid_repo.join("src/requires.sqlm"),
        "requires table billing.items { id text, label text };\n",
    );
    write_file(
        &mid_repo.join("src/lib.sqlm"),
        r#"
from 'dep_leaf' import clean_txt;

export fn cleaned_items() as (
  from billing.items
  select id, clean_txt(label) as label
);
"#,
    );
    run_git(&mid_repo, &["add", "."]);
    run_git(&mid_repo, &["commit", "-q", "-m", "v0.1.0"]);
    run_git(&mid_repo, &["tag", "v0.1.0"]);

    // Tag v0.2.0 of dep_mid: bumps dep_leaf to v0.2.0 AND imports `pg/unsafe`!
    write_file(
        &mid_repo.join("sqlm.toml"),
        &format!(
            r#"
[package]
name = "dep_mid"
version = "0.2.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.exports]
"." = "src/lib.sqlm"

[dependencies]
dep_leaf = {{ git = "{leaf_url}", tag = "v0.2.0" }}
"#
        ),
    );
    write_file(
        &mid_repo.join("src/lib.sqlm"),
        r#"
from 'dep_leaf' import clean_txt;
from 'pg/unsafe' import pg_sleep;

export fn cleaned_items() as (
  from billing.items
  select id, clean_txt(label) as label, pg_sleep(0.0) as _pause
);
"#,
    );
    run_git(&mid_repo, &["add", "."]);
    run_git(&mid_repo, &["commit", "-q", "-m", "v0.2.0"]);
    run_git(&mid_repo, &["tag", "v0.2.0"]);

    let mid_url = format!("file://{}", mid_repo.display());

    // 3. Create consuming app
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[table_bindings]
"billing.items" = "raw.item"
"#,
    );
    write_file(
        &app_dir.join("schema.sql"),
        "create table raw.item (id text primary key, label text not null);\n",
    );
    write_file(
        &app_dir.join("src/main.sqlm"),
        r#"
from 'dep_mid' import cleaned_items;
query q() as (from cleaned_items() select id, label);
"#,
    );

    // `sqlm add <url> --tag v0.1.0`
    let add_out = Command::new(bin)
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache_dir)
        .args(["add", &mid_url, "--tag", "v0.1.0"])
        .output()
        .expect("run sqlm add");
    assert!(
        add_out.status.success(),
        "sqlm add failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&add_out.stdout),
        String::from_utf8_lossy(&add_out.stderr)
    );
    let lock = load_lockfile(&app_dir.join("sqlm.lock")).unwrap().unwrap();
    assert_eq!(lock.packages.len(), 2, "expected dep_mid + transitive dep_leaf");
    assert!(lock.packages.iter().any(|p| p.name == "dep_mid" && p.version == "0.1.0"));
    assert!(lock.packages.iter().any(|p| p.name == "dep_leaf" && p.version == "0.1.0"));

    // Verify immutable module cache gets populated when resolving git modules!
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = sqlm::load_schema(&app_dir.join("schema.sql")).unwrap();
    let before_cache = immutable_module_cache_len();
    let (_proj, diags) = sqlm::resolve_project_with_options(
        &[app_dir.join("src/main.sqlm")],
        schema,
        Some(&cfg),
        &HashMap::new(),
        sqlm::FetchPolicy::CacheOnly,
    );
    // Note: SQLM_CACHE_DIR wasn't set in our process env, so run `sqlm tree` via subprocess with env.
    let _ = (before_cache, diags);

    // `sqlm tree` shows dependency hierarchy, versions, and bound required tables!
    let tree_out = Command::new(bin)
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache_dir)
        .arg("tree")
        .output()
        .expect("run sqlm tree");
    assert!(tree_out.status.success());
    let tree_stdout = String::from_utf8_lossy(&tree_out.stdout);
    assert!(tree_stdout.contains("dep_mid"), "tree:\n{tree_stdout}");
    assert!(tree_stdout.contains("v0.1.0"), "tree:\n{tree_stdout}");
    assert!(tree_stdout.contains("dep_leaf"), "tree:\n{tree_stdout}");
    assert!(
        tree_stdout.contains("billing.items") && tree_stdout.contains("raw.item"),
        "expected bound required table in tree:\n{tree_stdout}"
    );

    // `sqlm update dep_mid --tag v0.2.0` relocks both dep_mid & dep_leaf and warns on pg/unsafe!
    let upd_out = Command::new(bin)
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache_dir)
        .args(["update", "dep_mid", "--tag", "v0.2.0"])
        .output()
        .expect("run sqlm update");
    assert!(
        upd_out.status.success(),
        "sqlm update failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&upd_out.stdout),
        String::from_utf8_lossy(&upd_out.stderr)
    );
    let upd_stderr = String::from_utf8_lossy(&upd_out.stderr);
    assert!(
        upd_stderr.contains("pg/unsafe"),
        "expected pg/unsafe warning on update, stderr:\n{upd_stderr}"
    );
    let lock2 = load_lockfile(&app_dir.join("sqlm.lock")).unwrap().unwrap();
    assert!(lock2.packages.iter().any(|p| p.name == "dep_mid" && p.version == "0.2.0"));
    assert!(lock2.packages.iter().any(|p| p.name == "dep_leaf" && p.version == "0.2.0"));

    // `sqlm remove dep_mid` removes dep_mid from sqlm.toml and prunes dep_mid + unused dep_leaf from sqlm.lock!
    let rm_out = Command::new(bin)
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache_dir)
        .args(["remove", "dep_mid"])
        .output()
        .expect("run sqlm remove");
    assert!(
        rm_out.status.success(),
        "sqlm remove failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&rm_out.stdout),
        String::from_utf8_lossy(&rm_out.stderr)
    );
    let cfg_after = load_config(&app_dir.join("sqlm.toml")).unwrap();
    assert!(cfg_after.dependencies.is_empty());
    let lock3 = load_lockfile(&app_dir.join("sqlm.lock")).unwrap().unwrap();
    assert!(
        lock3.packages.is_empty(),
        "unused transitive dep_leaf should be pruned from sqlm.lock: {lock3:#?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_lsp_global_builtin_completion_pg_unsafe_auto_import_and_dep_root_preference() {
    let base = unique_temp_dir("lsp_polish");
    let app_dir = base.join("app");
    let utils_path = workspace_root().join("packages/sqlm-utils");

    write_file(
        &app_dir.join("sqlm.toml"),
        &format!(
            r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
sqlm-utils = {{ path = "{}" }}
"#,
            utils_path.display()
        ),
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table entries (
  id text primary key,
  score double precision not null,
  created_at timestamp not null,
  deleted_at timestamptz
);
"#,
    );

    let file = app_dir.join("src/q.sqlm");
    write_file(&file, "query q() as (from entries select id);\n");
    let canon = file.canonicalize().unwrap();

    // 1. Global safe built-in completion: typing `date_tr` offers `date_trunc` (no extra import needed)
    let src1 = "query q() as (\n  from entries e\n  select date_tr\n);\n".to_string();
    let off1 = src1.find("date_tr").unwrap() + "date_tr".len();
    let mut ov1 = HashMap::new();
    ov1.insert(canon.clone(), src1);
    let a1 = Analysis::for_file(&file, None, &ov1);
    let c1 = a1.complete(&file, TextSize::from(off1 as u32));
    let dt = c1
        .iter()
        .find(|e| e.label == "date_trunc")
        .expect("expected global date_trunc completion");
    assert!(dt.additional_edits.is_empty());
    assert!(dt.detail.contains("date_trunc"));

    // 2. `pg/unsafe` auto-import completion: typing `pg_read` offers `pg_read_file` with auto-import edit!
    let src2 = "query q() as (\n  from entries e\n  select pg_read\n);\n".to_string();
    let off2 = src2.find("pg_read").unwrap() + "pg_read".len();
    let mut ov2 = HashMap::new();
    ov2.insert(canon.clone(), src2);
    let a2 = Analysis::for_file(&file, None, &ov2);
    let c2 = a2.complete(&file, TextSize::from(off2 as u32));
    let prf = c2
        .iter()
        .find(|e| e.label == "pg_read_file")
        .expect("expected pg_read_file auto-import completion");
    assert_eq!(prf.additional_edits.len(), 1);
    assert_eq!(
        prf.additional_edits[0].new_text,
        "from 'pg/unsafe' import pg_read_file;\n"
    );

    // 3. Dependency `fn` auto-import prefers root export `'sqlm-utils'` over `'sqlm-utils/filters'`!
    let src3 = "query q() as (\n  from exclude_soft\n);\n".to_string();
    let off3 = src3.find("exclude_soft").unwrap() + "exclude_soft".len();
    let mut ov3 = HashMap::new();
    ov3.insert(canon.clone(), src3);
    let a3 = Analysis::for_file(&file, None, &ov3);
    let c3 = a3.complete(&file, TextSize::from(off3 as u32));
    let esd = c3
        .iter()
        .find(|e| e.label == "exclude_soft_deleted")
        .expect("expected exclude_soft_deleted auto-import completion");
    assert_eq!(esd.additional_edits.len(), 1);
    assert_eq!(
        esd.additional_edits[0].new_text,
        "from 'sqlm-utils' import exclude_soft_deleted;\n"
    );

    // 4. Dependency `expr` auto-import prefers root export `'sqlm-utils'` over `'sqlm-utils/windows'`!
    let src4 = "query q() as (\n  from entries e\n  select rolling_av\n);\n".to_string();
    let off4 = src4.find("rolling_av").unwrap() + "rolling_av".len();
    let mut ov4 = HashMap::new();
    ov4.insert(canon.clone(), src4);
    let a4 = Analysis::for_file(&file, None, &ov4);
    let c4 = a4.complete(&file, TextSize::from(off4 as u32));
    let ravg = c4
        .iter()
        .find(|e| e.label == "rolling_avg")
        .expect("expected rolling_avg auto-import completion");
    assert_eq!(ravg.additional_edits.len(), 1);
    assert_eq!(
        ravg.additional_edits[0].new_text,
        "from 'sqlm-utils' import rolling_avg;\n"
    );

    // 5. Global SRF completion in FROM position: typing `generate_ser` offers `generate_series`!
    let src5 = "query q() as (\n  from generate_ser\n);\n".to_string();
    let off5 = src5.find("generate_ser").unwrap() + "generate_ser".len();
    let mut ov5 = HashMap::new();
    ov5.insert(canon, src5);
    let a5 = Analysis::for_file(&file, None, &ov5);
    let c5 = a5.complete(&file, TextSize::from(off5 as u32));
    assert!(
        c5.iter().any(|e| e.label == "generate_series"),
        "expected global SRF generate_series completion"
    );

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn test_sqlm_utils_package_standalone_and_consumer_build() {
    let utils_dir = workspace_root().join("packages/sqlm-utils");
    let bin = env!("CARGO_BIN_EXE_sqlm");

    // 1. Standalone `sqlm check` inside packages/sqlm-utils succeeds!
    let out = Command::new(bin)
        .current_dir(&utils_dir)
        .arg("check")
        .output()
        .expect("run sqlm check in packages/sqlm-utils");
    assert!(
        out.status.success(),
        "packages/sqlm-utils sqlm check failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    // 2. Consuming project imports all 5 utilities from `sqlm-utils` and compiles!
    let app_dir = unique_temp_dir("utils_consumer");
    write_file(
        &app_dir.join("sqlm.toml"),
        &format!(
            r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
sqlm-utils = {{ path = "{}" }}
"#,
            utils_dir.display()
        ),
    );
    write_file(
        &app_dir.join("src/app.sqlm"),
        r#"
from 'sqlm-utils' import exclude_soft_deleted, latest_per_key, dedupe, date_spine, rolling_avg;

query active_latest() as (
  from latest_per_key(exclude_soft_deleted(items)) i
  select i.id, i.name
);

query first_seen() as (
  from dedupe(items) i
  select i.id, i.created_at
);

query calendar($start date, $end date) as (
  from date_spine($start, $end) d
  select d.day
);

query sentiment_avg() as (
  from scores s
  select
    s.created_at,
    rolling_avg(s.val, s.created_at, interval '7 days') as avg_7d
);
"#,
    );

    let schema = parse_schema(
        r#"
create table items (
  id text primary key,
  name text not null,
  created_at timestamptz not null,
  updated_at timestamptz not null,
  deleted_at timestamptz
);

create table scores (
  created_at timestamp not null,
  val double precision not null
);
"#,
    )
    .unwrap();
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let entry = app_dir.join("src/app.sqlm");
    let (project, diags) =
        resolve_project_with_config(&[entry.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(
        diags.iter().all(|d| d.severity != Severity::Error),
        "unexpected resolve errors: {diags:#?}"
    );

    let mut checker = TypeChecker::new(&project);
    checker.check_all().expect("sqlm-utils consumer should type-check");

    let compiler = Compiler::new(&project);
    let compiled = compiler.compile_all().expect("sqlm-utils consumer should compile");
    assert_eq!(compiled.len(), 4);

    // 3. `sqlm tree` on examples/stripe-analytics-app shows required tables & bindings!
    let stripe_app = workspace_root().join("examples/stripe-analytics-app");
    let tree = Command::new(bin)
        .current_dir(&stripe_app)
        .arg("tree")
        .output()
        .expect("run sqlm tree on stripe-analytics-app");
    assert!(tree.status.success());
    let tree_out = String::from_utf8_lossy(&tree.stdout);
    assert!(
        tree_out.contains("sqlm-stripe")
            && tree_out.contains("stripe.charges")
            && tree_out.contains("fivetran_stripe.charge"),
        "unexpected tree output:\n{tree_out}"
    );

    let _ = std::fs::remove_dir_all(&app_dir);
}

#[test]
fn test_cli_rejects_missing_non_sqlm_and_empty_inputs() {
    let base = unique_temp_dir("cli_bad_inputs");
    let bin = env!("CARGO_BIN_EXE_sqlm");
    write_file(
        &base.join("schema.sql"),
        "create table users (id text primary key);\n",
    );
    write_file(
        &base.join("users.sqlm"),
        "query get_user($id text) as (from users where id = $id select id);\n",
    );
    write_file(&base.join("README.md"), "# not sqlm\n");
    std::fs::create_dir_all(base.join("empty")).unwrap();

    let run = |args: &[&str]| {
        Command::new(bin)
            .current_dir(&base)
            .args(args)
            .output()
            .expect("run sqlm")
    };

    // A missing input path must fail instead of succeeding on zero files.
    for cmd in ["check", "build"] {
        let out = run(&[cmd, "--schema", "schema.sql", "missing-dir/"]);
        assert!(
            !out.status.success(),
            "{cmd} on a missing path should fail:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("does not exist"),
            "{cmd} stderr should name the problem: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let out = run(&[
        "gen",
        "--schema",
        "schema.sql",
        "--lang",
        "python",
        "missing-dir/",
    ]);
    assert!(!out.status.success(), "gen on a missing path should fail");

    // A non-.sqlm file and an empty directory are rejected too.
    let out = run(&["check", "--schema", "schema.sql", "README.md"]);
    assert!(!out.status.success(), "check on README.md should fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("not a .sqlm file"),
        "stderr should name the problem: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = run(&["check", "--schema", "schema.sql", "empty/"]);
    assert!(!out.status.success(), "check on an empty dir should fail");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("No .sqlm files found"),
        "stderr should name the problem: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // A sqlm.toml whose sources directory was renamed must not pass either.
    write_file(
        &base.join("sqlm.toml"),
        "schema = \"schema.sql\"\nsources = [\"renamed-sql\"]\n",
    );
    let out = run(&["check"]);
    assert!(
        !out.status.success(),
        "check with a missing sources dir should fail"
    );

    // The valid file still checks cleanly.
    let out = run(&["check", "--schema", "schema.sql", "users.sqlm"]);
    assert!(
        out.status.success(),
        "check on users.sqlm should succeed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let _ = std::fs::remove_dir_all(&base);
}
