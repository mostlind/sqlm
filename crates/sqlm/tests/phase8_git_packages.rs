use std::path::{Path, PathBuf};
use std::process::Command;

use sqlm::{FetchPolicy, Severity, load_config, load_lockfile, sync_project_with_cache};

fn tmp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sqlm_p8_{label}_{}", std::process::id()));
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

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "sqlm-test")
        .env("GIT_AUTHOR_EMAIL", "test@sqlm.dev")
        .env("GIT_COMMITTER_NAME", "sqlm-test")
        .env("GIT_COMMITTER_EMAIL", "test@sqlm.dev")
        .output()
        .expect("git command failed to spawn");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    run_git(dir, &["init", "-q"]);
    run_git(dir, &["config", "user.name", "sqlm-test"]);
    run_git(dir, &["config", "user.email", "test@sqlm.dev"]);
}

fn commit_and_tag(dir: &Path, msg: &str, tag: &str, annotated: bool) -> String {
    run_git(dir, &["add", "-A"]);
    run_git(dir, &["commit", "-q", "-m", msg]);
    if annotated {
        run_git(dir, &["tag", "-a", tag, "-m", msg]);
    } else {
        run_git(dir, &["tag", tag]);
    }
    run_git(dir, &["rev-parse", "HEAD"])
}

fn file_url(dir: &Path) -> String {
    format!("file://{}", dir.canonicalize().unwrap().display())
}

#[test]
fn test_git_fetch_lockfile_deleted_tag_tamper_and_lsp_cache_only() {
    let root = tmp_dir("git_e2e");
    let cache = root.join("cache");
    let dates_repo = root.join("repos/sqlm-dates");
    let utils_repo = root.join("repos/sqlm-utils");
    let app_dir = root.join("app");

    // 1. Transitive git package `sqlm-dates` (annotated tag)
    init_git_repo(&dates_repo);
    write_file(
        &dates_repo.join("sqlm.toml"),
        r#"
[package]
name = "sqlm-dates"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/lib.sqlm"
"#,
    );
    write_file(
        &dates_repo.join("src/lib.sqlm"),
        "export expr is_recent($ts timestamp?) as ($ts >= TIMESTAMP '2026-01-01 00:00:00');\n",
    );
    let dates_sha = commit_and_tag(&dates_repo, "initial sqlm-dates", "v0.1.0", true);
    let dates_url = file_url(&dates_repo);

    // 2. Direct git package `sqlm-utils` depending on `sqlm-dates` (lightweight tag)
    init_git_repo(&utils_repo);
    write_file(
        &utils_repo.join("sqlm.toml"),
        &format!(
            r#"
[package]
name = "sqlm-utils"
version = "0.2.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/lib.sqlm"
"filters" = "src/filters.sqlm"

[dependencies]
sqlm-dates = {{ git = "{dates_url}", tag = "v0.1.0" }}
"#
        ),
    );
    write_file(
        &utils_repo.join("src/filters.sqlm"),
        r#"
from 'sqlm-dates' import is_recent;

export fn recent_active($rows table { deleted_at timestamp?, created_at timestamp?, .. }) as (
    from $rows
    where deleted_at is null and is_recent(created_at)
);
"#,
    );
    write_file(
        &utils_repo.join("src/lib.sqlm"),
        "from './filters.sqlm' export recent_active;\n",
    );
    let utils_sha = commit_and_tag(&utils_repo, "initial sqlm-utils", "release-0.2", false);
    let utils_url = file_url(&utils_repo);

    // 3. Root app depending on `sqlm-utils`
    write_file(
        &app_dir.join("sqlm.toml"),
        &format!(
            r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["sqlm"]
out_dir = "dist"

[dependencies]
sqlm-utils = {{ git = "{utils_url}", tag = "release-0.2" }}
"#
        ),
    );
    write_file(
        &app_dir.join("schema.sql"),
        "create table users (id text primary key, created_at timestamp, deleted_at timestamp);\n",
    );
    write_file(
        &app_dir.join("sqlm/report.sqlm"),
        r#"
from 'sqlm-utils' import recent_active;

query active_users() as (
    from recent_active(users) u
    select u.id
);
"#,
    );

    let bin = env!("CARGO_BIN_EXE_sqlm");

    // 4. Before syncing, CacheOnly (LSP mode) must NOT hit git/network and must hint `sqlm sync`
    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let (_, cache_only_diags) =
        sync_project_with_cache(&cfg, FetchPolicy::CacheOnly, &cache.join("packages"));
    assert!(
        cache_only_diags
            .iter()
            .any(|d| d.severity == Severity::Error && d.message.contains("sqlm sync")),
        "expected sqlm sync hint in CacheOnly mode: {cache_only_diags:?}"
    );
    assert!(!app_dir.join("sqlm.lock").exists());

    // 5. `sqlm check` from an empty cache auto-fetches both packages and writes `sqlm.lock`
    let check_out = Command::new(bin)
        .arg("check")
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "sqlm check failed:\n{}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    assert!(app_dir.join("sqlm.lock").is_file());

    let lock = load_lockfile(&app_dir.join("sqlm.lock")).unwrap().unwrap();
    assert_eq!(lock.version, 1);
    assert_eq!(lock.packages.len(), 2);
    let locked_utils = lock.packages.iter().find(|p| p.name == "sqlm-utils").unwrap();
    let locked_dates = lock.packages.iter().find(|p| p.name == "sqlm-dates").unwrap();
    assert_eq!(locked_utils.commit.as_deref(), Some(utils_sha.as_str()));
    assert_eq!(locked_dates.commit.as_deref(), Some(dates_sha.as_str()));
    assert!(locked_utils.hash.as_deref().unwrap().starts_with("sha256-"));
    assert_eq!(
        locked_utils.dependencies,
        vec![format!("sqlm-dates 0.1.0 {}", &dates_sha[..8])]
    );

    // 6. `sqlm build` succeeds using cached packages
    let build_out = Command::new(bin)
        .arg("build")
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        build_out.status.success(),
        "sqlm build failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    let built_sql = std::fs::read_to_string(app_dir.join("dist/active_users.sql")).unwrap();
    assert!(built_sql.contains("deleted_at IS NULL"), "{built_sql}");
    assert!(built_sql.contains("2026-01-01 00:00:00"), "{built_sql}");

    // 7. Delete the tag in `utils_repo`, wipe the cache, and run `sqlm sync` + `sqlm build`:
    //    locked build MUST still succeed by fetching the pinned commit SHA!
    run_git(&utils_repo, &["tag", "-d", "release-0.2"]);
    std::fs::remove_dir_all(&cache).unwrap();

    let sync_out = Command::new(bin)
        .arg("sync")
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        sync_out.status.success(),
        "locked sqlm sync after tag deletion failed:\n{}",
        String::from_utf8_lossy(&sync_out.stderr)
    );

    // CacheOnly now succeeds cleanly with no network!
    let (_, cache_ok_diags) =
        sync_project_with_cache(&cfg, FetchPolicy::CacheOnly, &cache.join("packages"));
    assert!(cache_ok_diags.is_empty(), "{cache_ok_diags:?}");

    // 8. Tamper with a cached .sqlm file -> hash mismatch MUST fail!
    let cached_filters = cache.join("packages").join(&utils_sha).join("src/filters.sqlm");
    let orig = std::fs::read_to_string(&cached_filters).unwrap();
    std::fs::write(&cached_filters, format!("{orig}\n-- tampered\n")).unwrap();

    let tamper_out = Command::new(bin)
        .arg("check")
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(!tamper_out.status.success(), "expected hash mismatch failure");
    let tamper_err = String::from_utf8_lossy(&tamper_out.stderr);
    assert!(tamper_err.contains("Hash mismatch"), "{tamper_err}");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_git_error_cases_missing_tag_and_path_dep_in_git_pkg() {
    let root = tmp_dir("git_errors");
    let cache = root.join("cache");
    let bad_repo = root.join("repos/bad-pkg");
    let app_dir = root.join("app");

    // Git package that illegally declares a path dependency
    init_git_repo(&bad_repo);
    write_file(
        &bad_repo.join("sqlm.toml"),
        r#"
[package]
name = "bad-pkg"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "lib.sqlm"

[dependencies]
local_helper = { path = "../local-helper" }
"#,
    );
    write_file(&bad_repo.join("lib.sqlm"), "export fn f() as (select 1);\n");
    commit_and_tag(&bad_repo, "bad pkg with path dep", "v0.1.0", false);
    let bad_url = file_url(&bad_repo);

    // 1. Missing tag error
    write_file(
        &app_dir.join("sqlm.toml"),
        &format!(
            "schema = \"schema.sql\"\ndialect = \"postgres\"\n[dependencies]\nbad-pkg = {{ git = \"{bad_url}\", tag = \"v9.9.9\" }}\n"
        ),
    );
    let cfg_missing = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let (_, diags_missing) =
        sync_project_with_cache(&cfg_missing, FetchPolicy::AutoFetch, &cache.join("packages"));
    assert!(
        diags_missing
            .iter()
            .any(|d| d.severity == Severity::Error && d.message.contains("Tag not found")),
        "{diags_missing:?}"
    );

    // 2. Path dependency inside a git package error
    write_file(
        &app_dir.join("sqlm.toml"),
        &format!(
            "schema = \"schema.sql\"\ndialect = \"postgres\"\n[dependencies]\nbad-pkg = {{ git = \"{bad_url}\", tag = \"v0.1.0\" }}\n"
        ),
    );
    let cfg_path_in_git = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let (_, diags_path) = sync_project_with_cache(
        &cfg_path_in_git,
        FetchPolicy::AutoFetch,
        &cache.join("packages"),
    );
    assert!(
        diags_path.iter().any(|d| {
            d.severity == Severity::Error && d.message.contains("Path dependency in a git package")
        }),
        "{diags_path:?}"
    );
    assert!(
        !app_dir.join("sqlm.lock").exists(),
        "sqlm.lock should not be written when sync fails"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_git_same_version_different_commits_in_lockfile() {
    let root = tmp_dir("two_git_commits");
    let cache = root.join("cache");
    let shared_repo = root.join("repos/shared");
    let pkg_a_repo = root.join("repos/pkg-a");
    let pkg_b_repo = root.join("repos/pkg-b");
    let app_dir = root.join("app");

    // Two different tags on `shared` whose manifests BOTH claim version = "0.1.0"
    init_git_repo(&shared_repo);
    write_file(
        &shared_repo.join("sqlm.toml"),
        "[package]\nname = \"shared\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n",
    );
    write_file(
        &shared_repo.join("lib.sqlm"),
        "export fn helper($rows table { id integer, .. }) as (from $rows where id = 10);\n",
    );
    let sha1 = commit_and_tag(&shared_repo, "first", "t1", false);

    write_file(
        &shared_repo.join("lib.sqlm"),
        "export fn helper($rows table { id integer, .. }) as (from $rows where id = 20);\n",
    );
    let sha2 = commit_and_tag(&shared_repo, "second", "t2", false);
    assert_ne!(sha1, sha2);
    let shared_url = file_url(&shared_repo);

    init_git_repo(&pkg_a_repo);
    write_file(
        &pkg_a_repo.join("sqlm.toml"),
        &format!(
            "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n[dependencies]\nshared = {{ git = \"{shared_url}\", tag = \"t1\" }}\n"
        ),
    );
    write_file(
        &pkg_a_repo.join("lib.sqlm"),
        "from 'shared' import helper;\nexport fn from_a($rows table { id integer, .. }) as (from helper($rows));\n",
    );
    commit_and_tag(&pkg_a_repo, "pkg-a", "v0.1.0", false);

    init_git_repo(&pkg_b_repo);
    write_file(
        &pkg_b_repo.join("sqlm.toml"),
        &format!(
            "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n[dependencies]\nshared = {{ git = \"{shared_url}\", tag = \"t2\" }}\n"
        ),
    );
    write_file(
        &pkg_b_repo.join("lib.sqlm"),
        "from 'shared' import helper;\nexport fn from_b($rows table { id integer, .. }) as (from helper($rows));\n",
    );
    commit_and_tag(&pkg_b_repo, "pkg-b", "v0.1.0", false);

    write_file(
        &app_dir.join("sqlm.toml"),
        &format!(
            "schema = \"schema.sql\"\ndialect = \"postgres\"\nsources = [\"sqlm\"]\nout_dir = \"dist\"\n[dependencies]\npkg-a = {{ git = \"{}\", tag = \"v0.1.0\" }}\npkg-b = {{ git = \"{}\", tag = \"v0.1.0\" }}\n",
            file_url(&pkg_a_repo),
            file_url(&pkg_b_repo),
        ),
    );
    write_file(&app_dir.join("schema.sql"), "create table items (id integer primary key);\n");
    write_file(
        &app_dir.join("sqlm/main.sqlm"),
        "from 'pkg-a' import from_a;\nfrom 'pkg-b' import from_b;\nquery both() as (from from_a(items) a join from_b(items) b on a.id = b.id select a.id);\n",
    );

    let bin = env!("CARGO_BIN_EXE_sqlm");
    let build_out = Command::new(bin)
        .arg("build")
        .current_dir(&app_dir)
        .env("SQLM_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        build_out.status.success(),
        "sqlm build failed:\n{}",
        String::from_utf8_lossy(&build_out.stderr)
    );

    let sql = std::fs::read_to_string(app_dir.join("dist/both.sql")).unwrap();
    assert!(sql.contains("id = 10"), "{sql}");
    assert!(sql.contains("id = 20"), "{sql}");

    // Lockfile disambiguates both `shared 0.1.0` commits cleanly.
    let lock = load_lockfile(&app_dir.join("sqlm.lock")).unwrap().unwrap();
    let shared_entries: Vec<_> = lock.packages.iter().filter(|p| p.name == "shared").collect();
    assert_eq!(shared_entries.len(), 2, "{lock:#?}");
    let pkg_a_lock = lock.packages.iter().find(|p| p.name == "pkg-a").unwrap();
    let pkg_b_lock = lock.packages.iter().find(|p| p.name == "pkg-b").unwrap();
    assert_eq!(pkg_a_lock.dependencies, vec![format!("shared 0.1.0 {}", &sha1[..8])]);
    assert_eq!(pkg_b_lock.dependencies, vec![format!("shared 0.1.0 {}", &sha2[..8])]);

    let _ = std::fs::remove_dir_all(&root);
}
