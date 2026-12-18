use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use sqlm::{
    Analysis, Compiler, DependencySpec, ImportSpecifier, Severity, TypeChecker, load_config,
    load_schema, parse_config, parse_import_specifier, resolve_project_with_config,
};

fn tmp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sqlm_p7_{label}_{}", std::process::id()));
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

#[test]
fn test_manifest_parsing_and_validation() {
    let valid = r#"
schema = ".sqlm/schema.sql"
dialect = "postgres"
dialect_version = "16"
edition = "2026"
sources = ["src"]
requires = "src/requires.sqlm"

[package]
name = "sqlm-utils"
version = "0.3.1"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
min_versions = { postgres = "12" }
requires = "src/requires.sqlm"

[package.exports]
"." = "src/lib.sqlm"
"dedupe" = "src/dedupe.sqlm"
"windows" = "src/analytics/windows.sqlm"

[dependencies]
sqlm_dates = { git = "https://github.com/mostlind/sqlm_dates", tag = "v0.1.0" }
local_pkg = { path = "../local-pkg" }

[table_bindings]
"stripe.charges" = "fivetran_stripe.charge"
"#;

    let cfg = parse_config(valid, PathBuf::from("/tmp/sqlm-utils")).unwrap();
    assert_eq!(cfg.dialect_version.as_deref(), Some("16"));
    assert_eq!(cfg.effective_edition(), "2026");
    let pkg = cfg.package.as_ref().unwrap();
    assert_eq!(pkg.name, "sqlm-utils");
    assert_eq!(pkg.version, "0.3.1");
    assert_eq!(pkg.edition, "2026");
    assert_eq!(pkg.license, "MIT");
    assert_eq!(pkg.dialects, vec!["postgres"]);
    assert_eq!(pkg.min_versions.get("postgres").map(String::as_str), Some("12"));
    assert_eq!(pkg.exports.get(".").unwrap(), &PathBuf::from("src/lib.sqlm"));
    assert_eq!(pkg.exports.len(), 3);
    assert!(matches!(
        cfg.dependencies.get("sqlm_dates"),
        Some(DependencySpec::Git { git, tag }) if git == "https://github.com/mostlind/sqlm_dates" && tag == "v0.1.0"
    ));
    assert!(matches!(
        cfg.dependencies.get("local_pkg"),
        Some(DependencySpec::Path { path }) if path == &PathBuf::from("../local-pkg")
    ));
    assert_eq!(
        cfg.table_bindings.get("stripe.charges").map(String::as_str),
        Some("fivetran_stripe.charge")
    );

    // Invalid manifests
    let bad_cases = [
        // Missing required [package] fields
        ("[package]\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n", "name"),
        ("[package]\nname = \"x\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n", "version"),
        ("[package]\nname = \"x\"\nversion = \"0.1.0\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n", "edition"),
        ("[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2026\"\ndialects = [\"postgres\"]\n[package.exports]\n", "license"),
        ("[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\n[package.exports]\n", "dialects"),
        ("[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n", "exports"),
        // Unsupported edition
        ("edition = \"2099\"\n", "unsupported edition"),
        // Bad semver
        ("[package]\nname = \"x\"\nversion = \"1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n", "semver"),
        // Scoped package name
        ("[dependencies]\n\"@sqlm/utils\" = { path = \"../x\" }\n", "scoped package"),
        // Bad dependency combinations
        ("[dependencies]\na = { git = \"https://example.com/a\" }\n", "tag"),
        ("[dependencies]\na = { tag = \"v1\" }\n", "without 'git'"),
        ("[dependencies]\na = { git = \"https://example.com/a\", tag = \"v1\", path = \"../a\" }\n", "both"),
        ("[dependencies]\na = {}\n", "must specify"),
        // Duplicate git URL / path
        ("[dependencies]\na = { git = \"https://example.com/a\", tag = \"v1\" }\nb = { git = \"https://example.com/a/\", tag = \"v2\" }\n", "duplicate dependency"),
        ("[dependencies]\na = { path = \"../same\" }\nb = { path = \"../same\" }\n", "duplicate dependency"),
        // Unknown key
        ("bogus = true\n", "unknown field"),
    ];

    for (src, needle) in bad_cases {
        let err = parse_config(src, PathBuf::from("/tmp/p")).unwrap_err();
        assert!(
            err.to_lowercase().contains(needle),
            "expected '{needle}' in error '{err}' for:\n{src}"
        );
    }

    // Specifier parser (including reserved @scope/name rule)
    assert_eq!(
        parse_import_specifier("@sqlm/job-queue/enqueue"),
        ImportSpecifier::Scoped {
            package: "@sqlm/job-queue".to_string(),
            subpath: "enqueue".to_string(),
        }
    );
    assert_eq!(
        parse_import_specifier("sqlm-utils"),
        ImportSpecifier::Package {
            package: "sqlm-utils",
            subpath: ".",
        }
    );
    assert_eq!(
        parse_import_specifier("sqlm-utils/analytics/windows"),
        ImportSpecifier::Package {
            package: "sqlm-utils",
            subpath: "analytics/windows",
        }
    );
}

#[test]
fn test_path_dependency_reexports_dedupe_and_cli() {
    let root = tmp_dir("reexports");
    let pkg_dir = root.join("sqlm-utils");
    let app_dir = root.join("app");

    // Package with root "." re-exporting from submodules, subpath exports,
    // and an unreferenced tests/smoke.sqlm containing a `query` (must be allowed!).
    write_file(
        &pkg_dir.join("sqlm.toml"),
        r#"
[package]
name = "sqlm-utils"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]

[package.exports]
"." = "src/lib.sqlm"
"filters" = "src/filters.sqlm"
"analytics" = "src/analytics.sqlm"
"#,
    );
    write_file(
        &pkg_dir.join("src/filters.sqlm"),
        r#"
export fn exclude_soft_deleted($rows table { deleted_at timestamp?, .. }) as (
    from $rows
    where deleted_at is null
);
"#,
    );
    write_file(
        &pkg_dir.join("src/analytics.sqlm"),
        r#"
export expr rolling_avg($val double precision?, $order_by timestamp?) as (
    AVG($val) OVER (ORDER BY $order_by)
);
"#,
    );
    write_file(
        &pkg_dir.join("src/lib.sqlm"),
        r#"
from './filters.sqlm' export exclude_soft_deleted;
from './analytics.sqlm' export rolling_avg as rolling_mean;
"#,
    );
    write_file(
        &pkg_dir.join("tests/smoke.sqlm"),
        r#"
from '../src/lib.sqlm' import exclude_soft_deleted;
query smoke() as (from exclude_soft_deleted(items));
"#,
    );

    // Consumer app
    write_file(
        &app_dir.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
sources = ["sqlm"]
out_dir = "dist"

[dependencies]
sqlm-utils = { path = "../sqlm-utils" }
"#,
    );
    write_file(
        &app_dir.join("schema.sql"),
        r#"
create table users (
    id text primary key,
    deleted_at timestamp
);
create table entries (
    id text primary key,
    user_id text not null,
    created_at timestamp not null,
    score double precision,
    deleted_at timestamp
);
"#,
    );
    let report = app_dir.join("sqlm/report.sqlm");
    write_file(
        &report,
        r#"
from 'sqlm-utils' import exclude_soft_deleted, rolling_mean;
from 'sqlm-utils/filters' import exclude_soft_deleted as active;

query active_pair() as (
    from exclude_soft_deleted(users) a
    join active(users) b on a.id = b.id
    select a.id
);

query scored() as (
    from exclude_soft_deleted(entries) e
    select e.id, rolling_mean(e.score, e.created_at) as avg_score
);
"#,
    );

    let cfg = load_config(&app_dir.join("sqlm.toml")).unwrap();
    let schema = load_schema(&cfg.schema_path()).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[report.clone()], schema, Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "unexpected diagnostics: {diags:?}");

    // One definition, many paths: both imports resolve to the exact same ResolvedFn.
    let report_canon = report.canonicalize().unwrap();
    let filters_canon = pkg_dir.join("src/filters.sqlm").canonicalize().unwrap();
    let env = project.fn_env.get(&report_canon).unwrap();
    assert_eq!(env["exclude_soft_deleted"].module_path, filters_canon);
    assert_eq!(env["active"], env["exclude_soft_deleted"]);

    // Deduplication merges identical calls imported through root and subpath.
    let compiled = Compiler::new(&project)
        .compile_definition(&report_canon, "active_pair")
        .unwrap();
    assert!(
        compiled.sql.contains("WITH ") && compiled.sql.contains("NOT MATERIALIZED"),
        "expected deduplicated CTE across root/subpath imports:\n{}",
        compiled.sql
    );

    // Re-exported aliased expr works.
    let mut tc = TypeChecker::new(&project);
    let scored_sig = tc.infer_definition(&report_canon, "scored").unwrap();
    assert_eq!(
        scored_sig.format(),
        "scored() → {id text!, avg_score double precision?}"
    );

    // Goto-definition jumps to the original definition in filters.sqlm.
    let analysis = Analysis::for_file(&report, None, &HashMap::new());
    assert!(analysis.diagnostics_for(&report).is_empty());
    let src = std::fs::read_to_string(&report).unwrap();
    let call_offset = src.find("exclude_soft_deleted(users)").unwrap() as u32;
    let target = analysis.goto_definition(&report, call_offset.into()).unwrap();
    assert_eq!(target.path, filters_canon);

    // Zero-arg CLI `sqlm check` and `sqlm build` succeed.
    let bin = env!("CARGO_BIN_EXE_sqlm");
    let check_out = Command::new(bin)
        .arg("check")
        .current_dir(&app_dir)
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "sqlm check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let build_out = Command::new(bin)
        .arg("build")
        .current_dir(&app_dir)
        .output()
        .unwrap();
    assert!(
        build_out.status.success(),
        "sqlm build failed: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    assert!(app_dir.join("dist/active_pair.sql").is_file());
    assert!(app_dir.join("dist/scored.sql").is_file());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_transitive_two_versions_distinct_cte_names() {
    let root = tmp_dir("two_versions");
    let v1_shared = root.join("v1/shared");
    let v2_shared = root.join("v2/shared");
    let pkg_a = root.join("pkg-a");
    let pkg_b = root.join("pkg-b");
    let app = root.join("app");

    write_file(
        &v1_shared.join("sqlm.toml"),
        "[package]\nname = \"shared\"\nversion = \"1.0.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n",
    );
    write_file(
        &v1_shared.join("lib.sqlm"),
        "export fn helper($rows table { id integer, .. }) as (from $rows where id = 1);\n",
    );

    write_file(
        &v2_shared.join("sqlm.toml"),
        "[package]\nname = \"shared\"\nversion = \"2.0.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n",
    );
    write_file(
        &v2_shared.join("lib.sqlm"),
        "export fn helper($rows table { id integer, .. }) as (from $rows where id = 2);\n",
    );

    write_file(
        &pkg_a.join("sqlm.toml"),
        "[package]\nname = \"pkg-a\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n[dependencies]\nshared = { path = \"../v1/shared\" }\n",
    );
    write_file(
        &pkg_a.join("lib.sqlm"),
        "from 'shared' import helper;\nexport fn from_a($rows table { id integer, .. }) as (from helper($rows) x join helper($rows) y on x.id = y.id select x.id);\n",
    );

    write_file(
        &pkg_b.join("sqlm.toml"),
        "[package]\nname = \"pkg-b\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n[dependencies]\nshared = { path = \"../v2/shared\" }\n",
    );
    write_file(
        &pkg_b.join("lib.sqlm"),
        "from 'shared' import helper;\nexport fn from_b($rows table { id integer, .. }) as (from helper($rows) x join helper($rows) y on x.id = y.id select x.id);\n",
    );

    write_file(
        &app.join("sqlm.toml"),
        "schema = \"schema.sql\"\ndialect = \"postgres\"\n[dependencies]\npkg-a = { path = \"../pkg-a\" }\npkg-b = { path = \"../pkg-b\" }\n",
    );
    write_file(&app.join("schema.sql"), "create table items (id integer primary key);\n");
    let main_sqlm = app.join("main.sqlm");
    write_file(
        &main_sqlm,
        "from 'pkg-a' import from_a;\nfrom 'pkg-b' import from_b;\nquery both() as (from from_a(items) a join from_b(items) b on a.id = b.id select a.id);\n",
    );

    let cfg = load_config(&app.join("sqlm.toml")).unwrap();
    let schema = load_schema(&cfg.schema_path()).unwrap();
    let (project, diags) =
        resolve_project_with_config(&[main_sqlm.clone()], schema.clone(), Some(&cfg), &HashMap::new());
    assert!(diags.is_empty(), "{diags:?}");

    let compiled = Compiler::new(&project)
        .compile_definition(&main_sqlm, "both")
        .unwrap();
    assert!(compiled.sql.contains("id = 1"), "{}", compiled.sql);
    assert!(compiled.sql.contains("id = 2"), "{}", compiled.sql);

    // Root cannot directly import a transitive dependency (`shared`).
    let direct = app.join("direct.sqlm");
    write_file(&direct, "from 'shared' import helper;\n");
    let (_, bad_diags) = resolve_project_with_config(&[direct], schema, Some(&cfg), &HashMap::new());
    assert!(
        bad_diags.iter().any(|d| d.message.contains("Unknown package 'shared'")),
        "{bad_diags:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_package_errors_and_warnings() {
    let root = tmp_dir("errors");
    let app = root.join("app");
    let outside_file = root.join("outside.sqlm");
    write_file(&outside_file, "export fn nope() as (select 1);\n");

    // Inside-project path dependency
    let inside_pkg = app.join("vendor/inside");
    write_file(
        &inside_pkg.join("sqlm.toml"),
        "[package]\nname = \"inside\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"lib.sqlm\"\n",
    );
    write_file(&inside_pkg.join("lib.sqlm"), "export fn f() as (select 1);\n");

    // No sqlm.toml
    let empty_dir = root.join("empty-pkg");
    std::fs::create_dir_all(&empty_dir).unwrap();

    // Name mismatch
    let wrong_name = root.join("wrong-name");
    write_file(
        &wrong_name.join("sqlm.toml"),
        "[package]\nname = \"actual\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n",
    );

    // Unsupported dialect
    let bq_pkg = root.join("bq-only");
    write_file(
        &bq_pkg.join("sqlm.toml"),
        "[package]\nname = \"bq-only\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"bigquery\"]\n[package.exports]\n",
    );

    // Package with [table_bindings] warning, no root export, and an exported module containing a `query`
    let noisy = root.join("noisy");
    write_file(
        &noisy.join("sqlm.toml"),
        "[package]\nname = \"noisy\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\"sub\" = \"sub.sqlm\"\n\"bad\" = \"bad.sqlm\"\n[table_bindings]\n\"a\" = \"b\"\n",
    );
    write_file(&noisy.join("sub.sqlm"), "export fn ok() as (select 1);\n");
    write_file(&noisy.join("bad.sqlm"), "query forbidden() as (select 1);\n");
    write_file(&noisy.join("secret.sqlm"), "export fn shh() as (select 1);\n");

    write_file(
        &app.join("sqlm.toml"),
        r#"
schema = "schema.sql"
dialect = "postgres"
[dependencies]
inside = { path = "vendor/inside" }
empty-pkg = { path = "../empty-pkg" }
wrong-name = { path = "../wrong-name" }
bq-only = { path = "../bq-only" }
noisy = { path = "../noisy" }
"#,
    );
    write_file(&app.join("schema.sql"), "");

    let entry = app.join("main.sqlm");
    write_file(
        &entry,
        r#"
from '../outside.sqlm' import nope;
from '@sqlm/job-queue/enqueue' import enqueue;
from 'noisy' import ok;
from 'noisy/secret' import shh;
from 'noisy/bad' import forbidden;
from 'noisy/sub' export ok;
from './a.sqlm' export dup;
from './b.sqlm' export dup;
"#,
    );
    write_file(&app.join("a.sqlm"), "export fn dup() as (select 1);\n");
    write_file(&app.join("b.sqlm"), "export fn dup() as (select 2);\n");

    let cfg = load_config(&app.join("sqlm.toml")).unwrap();
    let schema = load_schema(&cfg.schema_path()).unwrap();
    let (_, diags) = resolve_project_with_config(&[entry], schema, Some(&cfg), &HashMap::new());

    let has = |sev: Severity, needle: &str| {
        diags
            .iter()
            .any(|d| d.severity == sev && d.message.contains(needle))
    };

    assert!(has(Severity::Error, "Path dependency inside project"), "{diags:?}");
    assert!(has(Severity::Error, "Not a package"), "{diags:?}");
    assert!(has(Severity::Error, "Name mismatch"), "{diags:?}");
    assert!(has(Severity::Error, "Dialect not supported"), "{diags:?}");
    assert!(has(Severity::Warning, "Bindings ignored in a package"), "{diags:?}");
    assert!(has(Severity::Error, "Import outside root"), "{diags:?}");
    assert!(has(Severity::Error, "Scoped package '@sqlm/job-queue'"), "{diags:?}");
    assert!(has(Severity::Error, "No root export"), "{diags:?}");
    assert!(has(Severity::Error, "Module not exported"), "{diags:?}");
    assert!(has(Severity::Error, "Entry point in a package"), "{diags:?}");
    assert!(has(Severity::Error, "Re-exporting from a dependency"), "{diags:?}");
    assert!(has(Severity::Error, "Duplicate export name 'dup'"), "{diags:?}");

    // Wildcard re-export parser error
    let parsed = sqlm::parse_sqlm("from './a.sqlm' export *;");
    assert!(
        parsed.errors.iter().any(|d| d.message.contains("export *")),
        "{:?}",
        parsed.errors
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_lsp_completions_and_goto_for_packages_and_reexports() {
    let root = tmp_dir("lsp_pkg");
    let pkg_dir = root.join("sqlm-utils");
    let app_dir = root.join("app");

    write_file(
        &pkg_dir.join("sqlm.toml"),
        "[package]\nname = \"sqlm-utils\"\nversion = \"0.1.0\"\nedition = \"2026\"\nlicense = \"MIT\"\ndialects = [\"postgres\"]\n[package.exports]\n\".\" = \"src/lib.sqlm\"\n\"filters\" = \"src/filters.sqlm\"\n",
    );
    let filters = pkg_dir.join("src/filters.sqlm");
    write_file(
        &filters,
        "export fn exclude_soft_deleted($rows table { deleted_at timestamp?, .. }) as (from $rows where deleted_at is null);\n",
    );
    let lib = pkg_dir.join("src/lib.sqlm");
    let lib_src = "from './filters.sqlm' export exclude_soft_deleted as active_only;\n";
    write_file(&lib, lib_src);

    write_file(
        &app_dir.join("sqlm.toml"),
        "schema = \".sqlm/schema.sql\"\ndialect = \"postgres\"\nsources = [\"sqlm\"]\n[dependencies]\nsqlm-utils = { path = \"../sqlm-utils\" }\n",
    );
    write_file(&app_dir.join(".sqlm/schema.sql"), "create table users (id text primary key, deleted_at timestamp);\n");
    let report = app_dir.join("sqlm/report.sqlm");
    write_file(&report, "");

    let complete = |file: &Path, src: &str| -> Vec<String> {
        let mut overrides = HashMap::new();
        overrides.insert(file.canonicalize().unwrap(), src.to_string());
        let analysis = Analysis::for_file(file, None, &overrides);
        analysis
            .complete(file, (src.len() as u32).into())
            .into_iter()
            .map(|c| c.label)
            .collect()
    };

    // Package root and subpath suggestions after `from '`
    let pkgs = complete(&report, "from '");
    assert!(pkgs.contains(&"sqlm-utils".to_string()), "{pkgs:?}");
    assert!(pkgs.contains(&"sqlm-utils/filters".to_string()), "{pkgs:?}");

    // Subpath completion after `from 'sqlm-utils/`
    let subs = complete(&report, "from 'sqlm-utils/");
    assert!(subs.contains(&"filters".to_string()), "{subs:?}");

    // Re-exported aliased item completion after `from 'sqlm-utils' import `
    let items = complete(&report, "from 'sqlm-utils' import ");
    assert!(items.contains(&"active_only".to_string()), "{items:?}");

    // Both `import` and `export` offered after a relative `from '...' `
    let kws = complete(&lib, "from './filters.sqlm' ");
    assert!(kws.contains(&"import".to_string()) && kws.contains(&"export".to_string()), "{kws:?}");

    // Exported item completion after `from './filters.sqlm' export `
    let reexp_items = complete(&lib, "from './filters.sqlm' export ");
    assert!(reexp_items.contains(&"exclude_soft_deleted".to_string()), "{reexp_items:?}");

    // Goto-definition on a re-export item jumps to original definition
    let analysis = Analysis::for_file(&lib, None, &HashMap::new());
    let off = lib_src.find("exclude_soft_deleted").unwrap() as u32;
    let target = analysis.goto_definition(&lib, off.into()).unwrap();
    assert_eq!(target.path, filters.canonicalize().unwrap());

    let _ = std::fs::remove_dir_all(&root);
}
