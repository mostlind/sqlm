use std::path::PathBuf;
use std::process::Command;

use sqlmod::{CodegenOptions, Compiler, TargetLang, generate, load_schema, resolve_project};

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

fn compile_all_fixtures() -> Vec<sqlmod::CompiledEntryPoint> {
    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();
    let entries = vec![
        fixtures_dir().join("reports/top_pro_customers.sqlm"),
        fixtures_dir().join("reports/month_over_month.sqlm"),
        fixtures_dir().join("reports/spend_share_auto.sqlm"),
        fixtures_dir().join("reports/spend_share_report.sqlm"),
        fixtures_dir().join("ops/upgrade_top_spenders.sqlm"),
    ];
    let project = resolve_project(&entries, schema).unwrap();
    Compiler::new(&project).compile_all().unwrap()
}

#[test]
fn test_python_asyncpg_codegen_and_syntax() {
    let compiled = compile_all_fixtures();
    let code = generate(&compiled, &CodegenOptions::new(TargetLang::PythonAsyncpg)).unwrap();

    // Only query and mut generate functions; reusable fn definitions do not
    assert!(!code.contains("async def active_users("), "{code}");
    assert!(!code.contains("async def paid_orders("), "{code}");
    assert!(!code.contains("async def spend_by_user("), "{code}");
    assert!(!code.contains("async def spend_share("), "{code}");

    // Entry points are present with accurate types and nullability
    assert!(code.contains("class TopProCustomersRow:"), "{code}");
    assert!(code.contains("email: str"), "{code}");
    assert!(code.contains("spend: Decimal"), "{code}");
    assert!(code.contains("order_count: int"), "{code}");
    assert!(code.contains("share: Decimal | None"), "{code}");
    assert!(
        code.contains("async def upgrade_top_spenders(conn: AsyncConnection, start: date, stop: date, min_spend: Decimal) -> list[UpgradeTopSpendersRow]:"),
        "{code}"
    );
    assert!(code.contains("$1::date"), "{code}");
    assert!(code.contains("$3::numeric"), "{code}");

    // Verify generated Python compiles cleanly with Python 3
    let out_file = std::env::temp_dir().join(format!("sqlmod_gen_{}.py", std::process::id()));
    std::fs::write(&out_file, &code).unwrap();
    let py = workspace_root().join(".venv/bin/python");
    if py.exists() {
        let status = Command::new(py)
            .args(["-m", "py_compile", out_file.to_str().unwrap()])
            .status()
            .unwrap();
        assert!(status.success(), "Generated Python failed py_compile");
    }
    let _ = std::fs::remove_file(&out_file);
}

#[test]
fn test_typescript_pg_codegen_and_strict_tsc() {
    let compiled = compile_all_fixtures();
    let code = generate(&compiled, &CodegenOptions::new(TargetLang::TypeScriptPg)).unwrap();

    // Reusable fn definitions do not generate code
    assert!(!code.contains("function activeUsers("), "{code}");
    assert!(!code.contains("function spendByUser("), "{code}");

    // Entry points use camelCase names/fields and node-postgres default types
    assert!(code.contains("export interface TopProCustomersRow {"), "{code}");
    assert!(code.contains("email: string;"), "{code}");
    assert!(code.contains("orderCount: string;"), "{code}");
    assert!(code.contains("share: string | null;"), "{code}");
    assert!(
        code.contains("export async function upgradeTopSpenders(db: Queryable, args: { start: Date; stop: Date; minSpend: string }): Promise<UpgradeTopSpendersRow[]>"),
        "{code}"
    );
    assert!(code.contains("[args.start, args.stop, args.minSpend]"), "{code}");

    // Verify generated TypeScript passes `tsc --noEmit --strict`
    let tsc = workspace_root().join("editors/vscode/node_modules/.bin/tsc");
    if tsc.exists() {
        let out_file = std::env::temp_dir().join(format!("sqlmod_gen_{}.ts", std::process::id()));
        std::fs::write(&out_file, &code).unwrap();
        let output = Command::new(tsc)
            .args([
                "--noEmit",
                "--strict",
                "--target",
                "ES2022",
                "--module",
                "commonjs",
                out_file.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        let _ = std::fs::remove_file(&out_file);
        assert!(
            output.status.success(),
            "Generated TypeScript failed tsc --strict:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn test_nullable_param_void_mut_and_type_override() {
    let dir = std::env::temp_dir().join(format!("sqlmod_gen_edge_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let f = dir.join("ops.sqlm");
    std::fs::write(
        &f,
        r#"
        mut archive_users($before timestamptz?) as (
          update users
          set deleted_at = now()
          where $before is null or last_seen_at < $before
        );

        query total_revenue() as (
          from orders
          select sum(total) as rev
        );
        "#,
    )
    .unwrap();

    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();
    let project = resolve_project(&[f], schema).unwrap();
    let compiled = Compiler::new(&project).compile_all().unwrap();

    // Python: nullable param + void mut
    let py = generate(&compiled, &CodegenOptions::new(TargetLang::PythonAsyncpg)).unwrap();
    assert!(
        py.contains("async def archive_users(conn: AsyncConnection, before: datetime | None) -> None:"),
        "{py}"
    );
    assert!(py.contains("await conn.execute(sql, before)"), "{py}");
    assert!(py.contains("rev: Decimal | None"), "{py}");

    // TypeScript with type override numeric -> number
    let mut ts_opts = CodegenOptions::new(TargetLang::TypeScriptPg);
    ts_opts
        .type_overrides
        .insert("numeric".to_string(), "number".to_string());
    let ts = generate(&compiled, &ts_opts).unwrap();
    assert!(
        ts.contains("export async function archiveUsers(db: Queryable, args: { before: Date | null }): Promise<void>"),
        "{ts}"
    );
    assert!(ts.contains("rev: number | null;"), "{ts}");
}
