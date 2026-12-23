use std::path::PathBuf;
use std::process::Command;

use sqlm::{CodegenOptions, Compiler, TargetLang, generate, load_schema, resolve_project};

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

fn compile_all_fixtures() -> Vec<sqlm::CompiledEntryPoint> {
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
        code.contains("async def upgrade_top_spenders(conn: AsyncConnection, *, start: date, stop: date, min_spend: Decimal) -> list[UpgradeTopSpendersRow]:"),
        "{code}"
    );
    assert!(code.contains("$1::date"), "{code}");
    assert!(code.contains("$3::numeric"), "{code}");

    // Verify generated Python compiles cleanly with Python 3
    let out_file = std::env::temp_dir().join(format!("sqlm_gen_{}.py", std::process::id()));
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
        let out_file = std::env::temp_dir().join(format!("sqlm_gen_{}.ts", std::process::id()));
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
    let dir = std::env::temp_dir().join(format!("sqlm_gen_edge_{}", std::process::id()));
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

    // Python: keyword-only nullable param with `= None` default + void mut
    let py = generate(&compiled, &CodegenOptions::new(TargetLang::PythonAsyncpg)).unwrap();
    assert!(
        py.contains("async def archive_users(conn: AsyncConnection, *, before: datetime | None = None) -> None:"),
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

#[test]
fn test_single_row_cardinality_aggregate_order_by_and_flattening() {
    let dir = std::env::temp_dir().join(format!("sqlm_card_opt_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let schema_file = dir.join("schema.sql");
    std::fs::write(
        &schema_file,
        r#"
        CREATE TABLE projects (
            id bigserial PRIMARY KEY,
            slug text NOT NULL UNIQUE,
            name text NOT NULL,
            deleted_at timestamptz
        );
        CREATE TABLE tasks (
            id bigserial PRIMARY KEY,
            project_id bigint NOT NULL,
            title text NOT NULL,
            deleted_at timestamptz
        );
        "#,
    )
    .unwrap();
    let schema = load_schema(&schema_file).unwrap();

    let ok_file = dir.join("app.sqlm");
    std::fs::write(
        &ok_file,
        r#"
        export fn active($rows table { deleted_at timestamptz? }) as (
            from $rows
            where deleted_at is null
        );

        export fn project_tasks($project_id bigint) as (
            from active(tasks)
            where project_id = $project_id
        );

        export fn task_counts() as (
            from active(tasks)
            group by project_id
            select project_id, count(*) as cnt
        );

        -- Guaranteed One (ungrouped aggregate)
        query one count_tasks($project_id bigint) as (
            from project_tasks($project_id)
            select count(*) as total
        );

        -- Optional (0 or 1 via PK + 1:1 LEFT JOIN on GROUP BY key)
        query one get_project($id bigint) as (
            from active(projects) p
            left join task_counts() tc on tc.project_id = p.id
            where p.id = $id
            select p.id, p.slug, p.name, coalesce(tc.cnt, 0) as task_count
        );

        -- Optional (0 or 1 via UNIQUE column)
        query one get_project_by_slug($slug text) as (
            from projects
            where slug = $slug
            select id, name
        );

        -- Optional (0 or 1 via LIMIT 1)
        query one latest_task($project_id bigint) as (
            from project_tasks($project_id)
            order by id desc
            limit 1
            select id, title
        );

        -- Guaranteed One (single-row INSERT ... VALUES ... ON CONFLICT DO UPDATE RETURNING)
        mut one upsert_project($slug text, $name text) as (
            insert into projects (slug, name)
            values ($slug, $name)
            on conflict (slug) do update
            set name = excluded.name
            returning id, slug, name
        );

        -- Optional (0 or 1 via UPDATE WHERE PK RETURNING)
        mut one rename_project($id bigint, $name text) as (
            update projects
            set name = $name
            where id = $id
            returning id, name
        );

        -- Aggregate ORDER BY + flattened subquery
        query project_task_titles($project_id bigint) as (
            from project_tasks($project_id) t
            select string_agg(t.title, ', ' order by t.title asc) as titles
        );
        "#,
    )
    .unwrap();

    let bad_file = dir.join("bad.sqlm");
    std::fs::write(
        &bad_file,
        r#"
        -- Cannot prove <= 1 row (filters by non-unique project_id with no LIMIT 1)
        query one bad_single($project_id bigint) as (
            from tasks
            where project_id = $project_id
            select id, title
        );
        "#,
    )
    .unwrap();

    let project = resolve_project(&[ok_file.clone()], schema.clone()).unwrap();
    let mut tc = sqlm::TypeChecker::new(&project);
    let active_sig = tc.infer_definition(&ok_file, "active").unwrap();
    assert!(
        active_sig.format().contains("..$rows"),
        "expected row-polymorphic ..$rows in signature: {}",
        active_sig.format()
    );

    let compiled = Compiler::new(&project).compile_all().unwrap();

    // Verify flattened SQL for nested `project_tasks` -> `active(tasks)`
    let titles = compiled
        .iter()
        .find(|e| e.name == "project_task_titles")
        .unwrap();
    assert!(
        titles
            .sql
            .contains("string_agg(t.title, ', ' ORDER BY t.title ASC)"),
        "{}",
        titles.sql
    );
    assert!(
        titles
            .sql
            .contains("FROM tasks\n  WHERE deleted_at IS NULL AND project_id = $1::bigint"),
        "expected flattened subquery:\n{}",
        titles.sql
    );

    // Python codegen checks
    let py = generate(&compiled, &CodegenOptions::new(TargetLang::PythonAsyncpg)).unwrap();
    assert!(
        py.contains("    \"\"\"Guaranteed One (ungrouped aggregate)\"\"\""),
        "{py}"
    );
    assert!(
        py.contains("async def count_tasks(conn: AsyncConnection, *, project_id: int) -> CountTasksRow:"),
        "{py}"
    );
    assert!(
        py.contains("async def get_project(conn: AsyncConnection, *, id: int) -> GetProjectRow | None:"),
        "{py}"
    );
    assert!(
        py.contains("async def get_project_by_slug(conn: AsyncConnection, *, slug: str) -> GetProjectBySlugRow | None:"),
        "{py}"
    );
    assert!(
        py.contains("async def latest_task(conn: AsyncConnection, *, project_id: int) -> LatestTaskRow | None:"),
        "{py}"
    );
    assert!(
        py.contains("async def upsert_project(conn: AsyncConnection, *, slug: str, name: str) -> UpsertProjectRow:"),
        "{py}"
    );
    assert!(
        py.contains("async def rename_project(conn: AsyncConnection, *, id: int, name: str) -> RenameProjectRow | None:"),
        "{py}"
    );

    // TypeScript codegen checks
    let ts = generate(&compiled, &CodegenOptions::new(TargetLang::TypeScriptPg)).unwrap();
    assert!(
        ts.contains("/** Guaranteed One (ungrouped aggregate) */\nexport async function countTasks"),
        "{ts}"
    );
    assert!(ts.contains("Promise<CountTasksRow>"), "{ts}");
    assert!(ts.contains("Promise<GetProjectRow | null>"), "{ts}");
    assert!(ts.contains("Promise<UpsertProjectRow>"), "{ts}");
    assert!(ts.contains("Promise<RenameProjectRow | null>"), "{ts}");

    // Bad `query one` must fail cardinality verification
    let bad_proj = resolve_project(&[bad_file.clone()], schema).unwrap();
    let err = sqlm::TypeChecker::new(&bad_proj)
        .infer_definition(&bad_file, "bad_single")
        .unwrap_err();
    assert!(
        err.iter().any(|d| d.message.contains("at most one row")),
        "expected single-row error, got: {err:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
