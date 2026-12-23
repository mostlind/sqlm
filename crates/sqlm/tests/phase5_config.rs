use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use sqlm::{Analysis, TargetLang, parse_config};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fixtures_dir() -> PathBuf {
    workspace_root().join("tests/fixtures")
}

fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) {
    std::fs::create_dir_all(dst).unwrap();
    for entry in std::fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let ty = entry.file_type().unwrap();
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_dir_all(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

#[test]
fn test_parse_sqlm_toml() {
    let toml = r#"
# Example sqlm project configuration
schema = "db/schema.sql"
dialect = "postgres"
sources = ["lib", "reports", "ops"]
out_dir = "dist"

[[gen]]
lang = "python"
driver = "asyncpg"
out = "gen/queries.py"

[[gen]]
lang = "typescript"
driver = "pg"
out = "gen/queries.ts"

[gen.type_overrides]
numeric = "number"
bigint = "bigint"
"#;

    let cfg = parse_config(toml, PathBuf::from("/proj")).unwrap();
    assert_eq!(cfg.schema_path(), PathBuf::from("/proj/db/schema.sql"));
    assert_eq!(cfg.dialect, "postgres");
    assert_eq!(
        cfg.source_paths(),
        vec![
            PathBuf::from("/proj/lib"),
            PathBuf::from("/proj/reports"),
            PathBuf::from("/proj/ops"),
        ]
    );
    assert_eq!(cfg.out_dir, Some(PathBuf::from("dist")));
    assert_eq!(cfg.gen_targets.len(), 2);
    assert_eq!(cfg.gen_targets[0].target_lang().unwrap(), TargetLang::PythonAsyncpg);
    assert_eq!(cfg.gen_targets[1].target_lang().unwrap(), TargetLang::TypeScriptPg);
    assert_eq!(
        cfg.gen_targets[1].type_overrides.get("numeric").map(String::as_str),
        Some("number")
    );
    assert_eq!(
        cfg.gen_targets[1].type_overrides.get("bigint").map(String::as_str),
        Some("bigint")
    );
}

#[test]
fn test_zero_arg_cli_with_sqlm_toml_and_npm_launcher() {
    let dir = std::env::temp_dir().join(format!("sqlm_phase5_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir_all(&fixtures_dir(), &dir);

    // Move schema.sql into a nested folder to prove sqlm.toml schema discovery works
    std::fs::create_dir_all(dir.join("db")).unwrap();
    std::fs::rename(dir.join("schema.sql"), dir.join("db/schema.sql")).unwrap();

    std::fs::write(
        dir.join("sqlm.toml"),
        r#"
schema = "db/schema.sql"
dialect = "postgres"
sources = ["lib", "reports", "ops"]
out_dir = "dist"

[[gen]]
lang = "python"
driver = "asyncpg"
out = "gen/queries.py"

[[gen]]
lang = "typescript"
driver = "pg"
out = "gen/queries.ts"

[gen.type_overrides]
numeric = "number"
"#,
    )
    .unwrap();

    // 1. LSP Analysis finds db/schema.sql via sqlm.toml
    let report = dir.join("reports/top_pro_customers.sqlm");
    let analysis = Analysis::for_file(&report, None, &HashMap::new());
    assert!(
        analysis.diagnostics_for(&report).is_empty(),
        "{:?}",
        analysis.diagnostics_for(&report)
    );

    let bin = env!("CARGO_BIN_EXE_sqlm");

    // 2. Zero-arg `sqlm check`
    let check_out = Command::new(bin)
        .arg("check")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(check_stdout.contains("top_pro_customers()"), "{check_stdout}");

    // 3. Zero-arg `sqlm build` writes compiled SQL into dist/
    let build_out = Command::new(bin)
        .arg("build")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        build_out.status.success(),
        "build failed: {}",
        String::from_utf8_lossy(&build_out.stderr)
    );
    assert!(dir.join("dist/top_pro_customers.sql").is_file());
    assert!(dir.join("dist/upgrade_top_spenders.sql").is_file());

    // 4. Zero-arg `sqlm gen` generates both Python and TypeScript targets with overrides
    let gen_out = Command::new(bin)
        .arg("gen")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        gen_out.status.success(),
        "gen failed: {}",
        String::from_utf8_lossy(&gen_out.stderr)
    );
    let py_code = std::fs::read_to_string(dir.join("gen/queries.py")).unwrap();
    assert!(py_code.contains("async def top_pro_customers("), "{py_code}");
    let ts_code = std::fs::read_to_string(dir.join("gen/queries.ts")).unwrap();
    assert!(ts_code.contains("export async function topProCustomers("), "{ts_code}");
    assert!(ts_code.contains("spend: number;"), "expected numeric->number override:\n{ts_code}");

    // 5. `sqlm --version` via npm bin wrapper
    let npm_bin = workspace_root().join("packages/npm/sqlm/bin/sqlm.js");
    let node_out = Command::new("node")
        .arg(&npm_bin)
        .arg("--version")
        .env("SQLM_BINARY_PATH", bin)
        .output()
        .unwrap();
    assert!(
        node_out.status.success(),
        "npm wrapper failed: {}",
        String::from_utf8_lossy(&node_out.stderr)
    );
    let ver = String::from_utf8_lossy(&node_out.stdout);
    assert!(ver.trim().starts_with("sqlm "), "{ver}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_init_cli_and_dotenv_database_url_resolution() {
    let dir = std::env::temp_dir().join(format!("sqlm_init_test_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sql")).unwrap();
    std::fs::write(dir.join("pyproject.toml"), "[project]\nname = \"demo\"\n").unwrap();

    let bin = env!("CARGO_BIN_EXE_sqlm");

    // `sqlm init --yes` creates sqlm.toml pointing at .sqlm/schema.sql & DATABASE_URL
    let out = Command::new(bin)
        .args(["init", "--yes"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "sqlm init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let cfg_path = dir.join("sqlm.toml");
    assert!(cfg_path.is_file());
    let cfg = sqlm::load_config(&cfg_path).unwrap();
    assert_eq!(cfg.schema, PathBuf::from(".sqlm/schema.sql"));
    assert_eq!(cfg.database_url_env.as_deref(), Some("DATABASE_URL"));
    assert_eq!(cfg.sources, vec![PathBuf::from(".")]);
    assert_eq!(cfg.gen_targets.len(), 1);
    assert_eq!(
        cfg.gen_targets[0].target_lang().unwrap(),
        TargetLang::PythonAsyncpg
    );

    // Starter .sqlm/schema.sql and root example.sqlm are scaffolded automatically
    let starter_schema = std::fs::read_to_string(dir.join(".sqlm/schema.sql")).unwrap();
    assert!(starter_schema.contains("sqlm schema pull"), "{starter_schema}");
    assert!(starter_schema.contains("create table"), "{starter_schema}");

    let example_sqlm = std::fs::read_to_string(dir.join("example.sqlm")).unwrap();
    assert!(example_sqlm.contains("Example sqlm file"), "{example_sqlm}");
    assert!(example_sqlm.contains("query hello"), "{example_sqlm}");

    // Ignored directories (like node_modules) are skipped when sources = ["."]
    std::fs::create_dir_all(dir.join("node_modules/bad")).unwrap();
    std::fs::write(
        dir.join("node_modules/bad/broken.sqlm"),
        "query broken() as ( select 1 );\n",
    )
    .unwrap();

    // `sqlm check` and `sqlm build` work immediately out of the box after `sqlm init`
    let check_init = Command::new(bin)
        .arg("check")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        check_init.status.success(),
        "sqlm check failed right after init: {}",
        String::from_utf8_lossy(&check_init.stderr)
    );
    let check_out = String::from_utf8_lossy(&check_init.stdout);
    assert!(check_out.contains("hello($name text) → {greeting text!}"), "{check_out}");

    // Re-running without --force fails safely
    let dup = Command::new(bin)
        .args(["init", "--yes"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!dup.status.success());

    // Re-running with --force and custom env var succeeds
    let forced = Command::new(bin)
        .args([
            "init",
            "--yes",
            "--force",
            "--database-url-env",
            "APP_DB_URL",
            "--lang",
            "none",
        ])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        forced.status.success(),
        "sqlm init --force failed: {}",
        String::from_utf8_lossy(&forced.stderr)
    );
    let cfg2 = sqlm::load_config(&cfg_path).unwrap();
    assert_eq!(cfg2.database_url_env.as_deref(), Some("APP_DB_URL"));
    assert!(cfg2.gen_targets.is_empty());

    // .env parsing & resolution priority
    std::fs::write(
        dir.join(".env"),
        "# local db\nexport APP_DB_URL=\"postgres://user:pass@localhost:5432/app\"\nOTHER=123 # comment\n",
    )
    .unwrap();
    let (resolved, src) =
        sqlm::resolve_database_url(None, "APP_DB_URL", &[dir.as_path()]).unwrap();
    assert_eq!(resolved, "postgres://user:pass@localhost:5432/app");
    assert!(src.contains(".env"), "{src}");

    let (explicit, src2) = sqlm::resolve_database_url(
        Some("postgres://override/db"),
        "APP_DB_URL",
        &[dir.as_path()],
    )
    .unwrap();
    assert_eq!(explicit, "postgres://override/db");
    assert_eq!(src2, "--database-url");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_cli_help_and_subcommand_help() {
    let bin = env!("CARGO_BIN_EXE_sqlm");

    // Top-level help shows inline command descriptions without dumping all subcommand flags
    let main_help = Command::new(bin)
        .arg("--help")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(main_help.status.success());
    let main_out = String::from_utf8_lossy(&main_help.stdout);
    assert!(main_out.contains("Commands:"), "{main_out}");
    assert!(main_out.contains("init"), "{main_out}");
    assert!(main_out.contains("schema"), "{main_out}");
    assert!(main_out.contains("sqlm <command> --help"), "{main_out}");
    assert!(!main_out.contains("--type-override"), "main help should stay concise:\n{main_out}");
    assert!(!main_out.contains("\x1b["), "NO_COLOR should disable ANSI codes");

    // Per-command help shows flags & descriptions
    for (args, expected_flag) in [
        (vec!["init", "--help"], "--database-url-env"),
        (vec!["sync", "--help"], "--config"),
        (vec!["schema", "--help"], "pull"),
        (vec!["schema", "pull", "--help"], "--pg-schema"),
        (vec!["check", "--help"], "--schema"),
        (vec!["build", "--help"], "--out-dir"),
        (vec!["gen", "--help"], "--type-override"),
        (vec!["lsp", "--help"], "stdio"),
        (vec!["help", "gen"], "--type-override"),
    ] {
        let out = Command::new(bin)
            .args(&args)
            .env("NO_COLOR", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "sqlm {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(expected_flag),
            "expected '{}' in `sqlm {}` output:\n{}",
            expected_flag,
            args.join(" "),
            stdout
        );
    }

    // CLICOLOR_FORCE emits ANSI color escapes
    let colored = Command::new(bin)
        .arg("--help")
        .env_remove("NO_COLOR")
        .env("CLICOLOR_FORCE", "1")
        .output()
        .unwrap();
    assert!(colored.status.success());
    let colored_out = String::from_utf8_lossy(&colored.stdout);
    assert!(colored_out.contains("\x1b["), "expected ANSI escape codes with CLICOLOR_FORCE=1");
}
