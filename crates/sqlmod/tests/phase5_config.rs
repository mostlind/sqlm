use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

use sqlmod::{Analysis, TargetLang, parse_config};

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
fn test_parse_sqlmod_toml() {
    let toml = r#"
# Example sqlmod project configuration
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
fn test_zero_arg_cli_with_sqlmod_toml_and_npm_launcher() {
    let dir = std::env::temp_dir().join(format!("sqlmod_phase5_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir_all(&fixtures_dir(), &dir);

    // Move schema.sql into a nested folder to prove sqlmod.toml schema discovery works
    std::fs::create_dir_all(dir.join("db")).unwrap();
    std::fs::rename(dir.join("schema.sql"), dir.join("db/schema.sql")).unwrap();

    std::fs::write(
        dir.join("sqlmod.toml"),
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

    // 1. LSP Analysis finds db/schema.sql via sqlmod.toml
    let report = dir.join("reports/top_pro_customers.sqlm");
    let analysis = Analysis::for_file(&report, None, &HashMap::new());
    assert!(
        analysis.diagnostics_for(&report).is_empty(),
        "{:?}",
        analysis.diagnostics_for(&report)
    );

    let bin = env!("CARGO_BIN_EXE_sqlmod");

    // 2. Zero-arg `sqlmod check`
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

    // 3. Zero-arg `sqlmod build` writes compiled SQL into dist/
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

    // 4. Zero-arg `sqlmod gen` generates both Python and TypeScript targets with overrides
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

    // 5. `sqlmod --version` via npm bin wrapper
    let npm_bin = workspace_root().join("packages/npm/sqlmod/bin/sqlmod.js");
    let node_out = Command::new("node")
        .arg(&npm_bin)
        .arg("--version")
        .env("SQLMOD_BINARY_PATH", bin)
        .output()
        .unwrap();
    assert!(
        node_out.status.success(),
        "npm wrapper failed: {}",
        String::from_utf8_lossy(&node_out.stderr)
    );
    let ver = String::from_utf8_lossy(&node_out.stdout);
    assert!(ver.trim().starts_with("sqlmod "), "{ver}");

    let _ = std::fs::remove_dir_all(&dir);
}
