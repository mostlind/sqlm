use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;
use sqlm::ast::DefKind;
use sqlm::{Compiler, RowType, TypeChecker, load_schema, normalize_pg_type, resolve_project};

const NULL_SENTINEL: &str = "__SQLM_NULL__";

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

fn find_pg_bin(name: &str) -> Option<PathBuf> {
    if let Ok(out) = Command::new("which").arg(name).output() {
        if out.status.success() {
            let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !p.is_empty() {
                return Some(PathBuf::from(p));
            }
        }
    }
    for dir in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/usr/lib/postgresql/16/bin",
        "/usr/lib/postgresql/15/bin",
        "/usr/lib/postgresql/14/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

enum PgConnection {
    Url {
        psql: PathBuf,
        url: String,
    },
    Ephemeral {
        psql: PathBuf,
        pg_ctl: PathBuf,
        root_dir: PathBuf,
        data_dir: PathBuf,
        sock_dir: PathBuf,
    },
}

struct PgHarness {
    conn: PgConnection,
}

impl PgHarness {
    fn start(label: &str) -> Option<Self> {
        let require_pg = std::env::var("SQLM_REQUIRE_POSTGRES").ok().as_deref() == Some("1");
        let psql = match find_pg_bin("psql") {
            Some(p) => p,
            None => {
                if require_pg {
                    panic!("SQLM_REQUIRE_POSTGRES=1 but 'psql' was not found");
                }
                eprintln!("skipping postgres oracle test: 'psql' not found");
                return None;
            }
        };

        if let Ok(url) = std::env::var("DATABASE_URL") {
            if !url.trim().is_empty() {
                return Some(Self {
                    conn: PgConnection::Url { psql, url },
                });
            }
        }

        let (Some(initdb), Some(pg_ctl)) = (find_pg_bin("initdb"), find_pg_bin("pg_ctl")) else {
            if require_pg {
                panic!("SQLM_REQUIRE_POSTGRES=1 but neither DATABASE_URL nor initdb/pg_ctl found");
            }
            eprintln!("skipping postgres oracle test: neither DATABASE_URL nor local Postgres found");
            return None;
        };

        let root_dir = std::env::temp_dir().join(format!(
            "sqlm_pg_{}_{}",
            label,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root_dir);
        let data_dir = root_dir.join("data");
        let sock_dir = root_dir.join("sock");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&sock_dir).unwrap();

        let init = Command::new(&initdb)
            .args([
                "-D",
                data_dir.to_str().unwrap(),
                "-A",
                "trust",
                "-U",
                "postgres",
                "--no-locale",
                "--encoding=UTF8",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("failed to run initdb");
        assert!(
            init.status.success(),
            "initdb failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );

        let log_file = root_dir.join("pg.log");
        let start = Command::new(&pg_ctl)
            .args([
                "-D",
                data_dir.to_str().unwrap(),
                "-l",
                log_file.to_str().unwrap(),
                "-o",
                &format!("-k {} -h ''", sock_dir.display()),
                "start",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .expect("failed to run pg_ctl start");
        assert!(
            start.status.success(),
            "pg_ctl start failed: {}",
            String::from_utf8_lossy(&start.stderr)
        );

        Some(Self {
            conn: PgConnection::Ephemeral {
                psql,
                pg_ctl,
                root_dir,
                data_dir,
                sock_dir,
            },
        })
    }

    fn database_url(&self) -> String {
        match &self.conn {
            PgConnection::Url { url, .. } => url.clone(),
            PgConnection::Ephemeral { sock_dir, .. } => {
                format!("host={} user=postgres dbname=postgres", sock_dir.display())
            }
        }
    }

    fn run_sql(&self, sql: &str) -> String {
        let mut cmd = match &self.conn {
            PgConnection::Url { psql, url } => {
                let mut c = Command::new(psql);
                c.arg(url);
                c
            }
            PgConnection::Ephemeral { psql, sock_dir, .. } => {
                let mut c = Command::new(psql);
                c.args(["-h", sock_dir.to_str().unwrap(), "-U", "postgres", "-d", "postgres"]);
                c
            }
        };

        cmd.args([
            "-v",
            "ON_ERROR_STOP=1",
            "-X",
            "-q",
            "-t",
            "-A",
            "-F",
            "\t",
            "-P",
            &format!("null={NULL_SENTINEL}"),
        ]);

        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("failed to spawn psql");

        use std::io::Write;
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "psql failed:\n--- SQL ---\n{sql}\n--- STDERR ---\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn reset_with_schema(&self, schema_sql: &str) {
        let setup = format!(
            "DROP SCHEMA IF EXISTS public CASCADE;\n\
             CREATE SCHEMA public;\n\
             {schema_sql}\n"
        );
        self.run_sql(&setup);
    }

    /// Query rows as tab-separated cells with `None` for SQL NULL.
    fn query_rows(&self, sql: &str) -> Vec<Vec<Option<String>>> {
        let out = self.run_sql(sql);
        out.lines()
            .filter(|l| !l.is_empty())
            .map(|line| {
                line.split('\t')
                    .map(|cell| {
                        if cell == NULL_SENTINEL {
                            None
                        } else {
                            Some(cell.to_string())
                        }
                    })
                    .collect()
            })
            .collect()
    }
}

impl Drop for PgHarness {
    fn drop(&mut self) {
        if let PgConnection::Ephemeral {
            pg_ctl,
            root_dir,
            data_dir,
            ..
        } = &self.conn
        {
            let _ = Command::new(pg_ctl)
                .args(["-D", data_dir.to_str().unwrap(), "-m", "fast", "stop"])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let _ = std::fs::remove_dir_all(root_dir);
        }
    }
}

fn pg_describe_query_columns(pg: &PgHarness, sql: &str) -> Vec<(String, String)> {
    let inspect = format!(
        "BEGIN;\n\
         CREATE TEMP VIEW _sqlm_inspect AS\n\
         {sql};\n\
         SELECT attname, format_type(atttypid, -1)\n\
         FROM pg_attribute\n\
         WHERE attrelid = '_sqlm_inspect'::regclass AND attnum > 0 AND NOT attisdropped\n\
         ORDER BY attnum;\n\
         ROLLBACK;\n"
    );
    pg.query_rows(&inspect)
        .into_iter()
        .map(|row| {
            let name = row[0].clone().unwrap();
            let pg_ty = normalize_pg_type(row[1].as_deref().unwrap());
            (name, pg_ty)
        })
        .collect()
}

fn assert_row_types_match_pg(label: &str, inferred: &RowType, pg_cols: &[(String, String)]) {
    let inferred_pairs: Vec<(String, String)> = inferred
        .columns
        .iter()
        .map(|c| (c.name.clone(), normalize_pg_type(&c.pg_type)))
        .collect();
    assert_eq!(
        inferred_pairs, pg_cols,
        "Column names/types mismatch between sqlm and Postgres for '{label}'"
    );
}

fn assert_non_null_soundness(label: &str, inferred: &RowType, rows: &[Vec<Option<String>>]) {
    for (row_idx, row) in rows.iter().enumerate() {
        assert_eq!(
            row.len(),
            inferred.columns.len(),
            "Row {row_idx} column count mismatch for '{label}'"
        );
        for (col_idx, (cell, col)) in row.iter().zip(inferred.columns.iter()).enumerate() {
            if !col.nullable && cell.is_none() {
                panic!(
                    "SOUNDNESS BUG in '{label}': column '{}' (index {col_idx}) was inferred as non-null ({}!) but Postgres returned NULL on row {row_idx}",
                    col.name, col.pg_type
                );
            }
        }
    }
}

fn collect_plan_cte_scans(node: &Value, out: &mut Vec<String>) {
    if let Some(obj) = node.as_object() {
        if obj.get("Node Type").and_then(Value::as_str) == Some("CTE Scan") {
            let name = obj
                .get("CTE Name")
                .and_then(Value::as_str)
                .unwrap_or("<unnamed>")
                .to_string();
            out.push(name);
        }
        if let Some(plans) = obj.get("Plans").and_then(Value::as_array) {
            for child in plans {
                collect_plan_cte_scans(child, out);
            }
        }
    }
}

#[test]
fn test_oracle_prepare_and_column_types() {
    let Some(pg) = PgHarness::start("prepare_types") else {
        return;
    };

    let schema_sql = std::fs::read_to_string(fixtures_dir().join("schema.sql")).unwrap();
    pg.reset_with_schema(&schema_sql);

    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();
    let entries = vec![
        fixtures_dir().join("reports/top_pro_customers.sqlm"),
        fixtures_dir().join("reports/month_over_month.sqlm"),
        fixtures_dir().join("reports/spend_share_auto.sqlm"),
        fixtures_dir().join("reports/spend_share_report.sqlm"),
        fixtures_dir().join("ops/upgrade_top_spenders.sqlm"),
    ];
    let project = resolve_project(&entries, schema).unwrap();
    let compiled = Compiler::new(&project).compile_all().unwrap();

    for entry in &compiled {
        // 1. Postgres PREPARE must accept every compiled query/mut + all explicit $n::type casts
        let prep_sql = format!(
            "BEGIN;\n\
             PREPARE _sqlm_stmt AS\n\
             {};\n\
             SELECT parameter_types::text FROM pg_prepared_statements WHERE name = '_sqlm_stmt';\n\
             DEALLOCATE _sqlm_stmt;\n\
             ROLLBACK;\n",
            entry.sql
        );
        let rows = pg.query_rows(&prep_sql);
        assert_eq!(rows.len(), 1, "PREPARE failed for {}", entry.name);

        let expected_params: Vec<String> = entry
            .signature
            .params
            .iter()
            .map(|p| normalize_pg_type(&p.type_sql))
            .collect();
        let raw_pg_params = rows[0][0].as_deref().unwrap_or("{}");
        let trimmed = raw_pg_params.trim_matches(|c| c == '{' || c == '}');
        let pg_params: Vec<String> = if trimmed.is_empty() {
            Vec::new()
        } else {
            trimmed
                .split(',')
                .map(|s| normalize_pg_type(s.trim_matches('"')))
                .collect()
        };
        assert_eq!(
            pg_params, expected_params,
            "PREPARE parameter_types mismatch for '{}'",
            entry.name
        );

        // 2. For parameterless SELECT queries, verify exact column names, order, and Postgres types
        if entry.kind == DefKind::Query && entry.signature.params.is_empty() {
            let pg_cols = pg_describe_query_columns(&pg, &entry.sql);
            let inferred = entry.signature.returns.as_ref().unwrap();
            assert_row_types_match_pg(&entry.name, inferred, &pg_cols);
        }
    }
}

#[test]
fn test_oracle_execution_equivalence_and_nullability_soundness() {
    let Some(pg) = PgHarness::start("exec_soundness") else {
        return;
    };

    let schema_sql = std::fs::read_to_string(fixtures_dir().join("schema.sql")).unwrap();
    pg.reset_with_schema(&schema_sql);

    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();
    let entries = vec![
        fixtures_dir().join("reports/top_pro_customers.sqlm"),
        fixtures_dir().join("reports/month_over_month.sqlm"),
        fixtures_dir().join("reports/spend_share_auto.sqlm"),
        fixtures_dir().join("reports/spend_share_report.sqlm"),
        fixtures_dir().join("ops/upgrade_top_spenders.sqlm"),
    ];
    let project = resolve_project(&entries, schema.clone()).unwrap();
    let compiled = Compiler::new(&project).compile_all().unwrap();

    // Also compile adversarial nullability queries (ungrouped aggs, FILTER, outer joins, CASE)
    let edge_dir = std::env::temp_dir().join(format!("sqlm_pg_edge_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&edge_dir);
    std::fs::create_dir_all(&edge_dir).unwrap();
    let edge_file = edge_dir.join("edge.sqlm");
    std::fs::write(
        &edge_file,
        r#"
        query ungrouped_aggs() as (
          from orders
          select sum(total) as s, avg(total) as a, min(total) as mn, max(total) as mx, count(*) as c
        );

        query filtered_aggs() as (
          from orders
          group by user_id
          select user_id,
                 sum(total) as all_spend,
                 sum(total) filter (where status = 'refunded') as refunded_spend,
                 count(*) filter (where status = 'refunded') as refunded_count
        );

        query outer_joins() as (
          from users u
          full outer join orders o on o.user_id = u.id
          select u.email, o.total, coalesce(o.total, 0) as safe_total
        );

        query case_exprs() as (
          from users
          select id,
                 case when plan = 'pro' then 1 end as no_else,
                 case when plan = 'pro' then 1 else 0 end as with_else
        );
        "#,
    )
    .unwrap();
    let edge_proj = resolve_project(&[edge_file], schema).unwrap();
    let edge_compiled = Compiler::new(&edge_proj).compile_all().unwrap();

    // --- Phase A: Empty tables ---
    for entry in compiled.iter().chain(edge_compiled.iter()) {
        if entry.kind == DefKind::Query && entry.signature.params.is_empty() {
            let rows = pg.query_rows(&format!("{};", entry.sql));
            let inferred = entry.signature.returns.as_ref().unwrap();
            assert_non_null_soundness(&format!("empty:{}", entry.name), inferred, &rows);
            if entry.name == "ungrouped_aggs" {
                assert_eq!(rows.len(), 1);
                // sum/avg/min/max are NULL on empty table, count(*) is 0
                assert_eq!(rows[0][0], None);
                assert_eq!(rows[0][1], None);
                assert_eq!(rows[0][2], None);
                assert_eq!(rows[0][3], None);
                assert_eq!(rows[0][4].as_deref(), Some("0"));
            }
        }
    }

    // --- Phase B: Adversarial populated dataset ---
    pg.run_sql(
        r#"
        INSERT INTO users (id, email, plan, last_seen_at, deleted_at) VALUES
          (1, 'alice@example.com',   'pro',  now() - interval '2 days',  NULL),
          (2, 'bob@example.com',     'pro',  now() - interval '5 days',  NULL),
          (3, 'carol@example.com',   'free', now() - interval '1 day',   NULL),
          (4, 'deleted@example.com', 'pro',  now() - interval '1 day',   now() - interval '1 hour'),
          (5, 'stale@example.com',   'pro',  now() - interval '90 days', NULL),
          (6, 'noorders@example.com','free', now() - interval '3 days',  NULL);

        INSERT INTO orders (id, user_id, status, total, placed_at) VALUES
          (101, 1, 'paid',    100.00, '2026-11-10T12:00:00Z'),
          (102, 1, 'paid',     50.00, '2026-11-20T12:00:00Z'),
          (103, 1, 'paid',     40.00, '2026-10-15T12:00:00Z'),
          (104, 2, 'paid',    200.00, '2026-11-05T12:00:00Z'),
          (105, 2, 'pending', 999.00, '2026-11-12T12:00:00Z'),
          (106, 3, 'paid',    300.00, '2026-11-15T12:00:00Z'),
          (107, 4, 'paid',    500.00, '2026-11-18T12:00:00Z'),
          (108, 5, 'paid',    400.00, '2026-11-19T12:00:00Z');
        "#,
    );

    // Verify non-nullability soundness + Postgres column types on all edge queries
    for entry in &edge_compiled {
        let pg_cols = pg_describe_query_columns(&pg, &entry.sql);
        let inferred = entry.signature.returns.as_ref().unwrap();
        assert_row_types_match_pg(&entry.name, inferred, &pg_cols);
        let rows = pg.query_rows(&format!("{};", entry.sql));
        assert_non_null_soundness(&format!("populated:{}", entry.name), inferred, &rows);
    }

    // Verify exact row equivalence for each worked example
    let by_name = |n: &str| compiled.iter().find(|c| c.name == n).unwrap();

    // Example 1: top_pro_customers -> only Bob (200) and Alice (150); excludes Carol (free),
    // deleted (deleted_at not null), stale (last_seen_at > 30d), and pending order 105.
    let top_rows = pg.query_rows(&format!("{};", by_name("top_pro_customers").sql));
    assert_non_null_soundness(
        "top_pro_customers",
        by_name("top_pro_customers").signature.returns.as_ref().unwrap(),
        &top_rows,
    );
    assert_eq!(
        top_rows,
        vec![
            vec![
                Some("bob@example.com".to_string()),
                Some("200.00".to_string()),
                Some("1".to_string()),
            ],
            vec![
                Some("alice@example.com".to_string()),
                Some("150.00".to_string()),
                Some("2".to_string()),
            ],
        ]
    );

    // Example 2: month_over_month -> Alice has Oct 40 & Nov 150 (delta 110); others have prev_spend 0
    let mom_rows = pg.query_rows(&format!("{};", by_name("month_over_month").sql));
    assert_non_null_soundness(
        "month_over_month",
        by_name("month_over_month").signature.returns.as_ref().unwrap(),
        &mom_rows,
    );
    let alice_mom = mom_rows
        .iter()
        .find(|r| r[0].as_deref() == Some("1"))
        .expect("Alice row");
    assert_eq!(alice_mom[1].as_deref(), Some("150.00"));
    assert_eq!(alice_mom[2].as_deref(), Some("40.00"));
    assert_eq!(alice_mom[3].as_deref(), Some("110.00"));

    // Example 3 & Example 4: spend_share_auto vs hand-written reference SQL
    let share_auto_rows = pg.query_rows(&format!("{};", by_name("spend_share_auto").sql));
    let share_ref_rows = pg.query_rows(
        r#"
        WITH s AS (
          SELECT user_id, sum(total) AS spend
          FROM orders
          WHERE status = 'paid' AND placed_at >= DATE '2026-11-01' AND placed_at < DATE '2026-12-01'
          GROUP BY user_id
        )
        SELECT s.user_id, s.spend / t.total AS share
        FROM s
        CROSS JOIN (SELECT sum(spend) AS total FROM s) t
        ORDER BY share DESC;
        "#,
    );
    assert_eq!(share_auto_rows, share_ref_rows);

    // Example 5: upgrade_top_spenders (mut with RETURNING) inside rolled-back transaction
    let mut_entry = by_name("upgrade_top_spenders");
    let mut_exec = format!(
        "BEGIN;\n\
         PREPARE _upd AS\n\
         {};\n\
         EXECUTE _upd('2026-11-01', '2026-12-01', 250);\n\
         DEALLOCATE _upd;\n\
         ROLLBACK;\n",
        mut_entry.sql
    );
    let mut_rows = pg.query_rows(&mut_exec);
    assert_non_null_soundness(
        "upgrade_top_spenders",
        mut_entry.signature.returns.as_ref().unwrap(),
        &mut_rows,
    );
    // Only Carol (id=3, plan='free', Nov spend=300 >= 250) should be upgraded and returned
    assert_eq!(
        mut_rows,
        vec![vec![
            Some("3".to_string()),
            Some("carol@example.com".to_string()),
        ]]
    );

    let _ = std::fs::remove_dir_all(&edge_dir);
}

#[test]
fn test_oracle_explain_materialization_plans() {
    let Some(pg) = PgHarness::start("explain_plans") else {
        return;
    };

    let schema_sql = std::fs::read_to_string(fixtures_dir().join("schema.sql")).unwrap();
    pg.reset_with_schema(&schema_sql);
    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();

    // 1. Example 3 (spend_share_auto): lifted CTE is NOT MATERIALIZED -> Postgres inlines it (no CTE Scan)
    let ex3_path = fixtures_dir().join("reports/spend_share_auto.sqlm");
    let ex3_proj = resolve_project(&[ex3_path.clone()], schema.clone()).unwrap();
    let ex3 = Compiler::new(&ex3_proj)
        .compile_definition(&ex3_path, "spend_share_auto")
        .unwrap();
    let ex3_plan_json = pg.run_sql(&format!("EXPLAIN (FORMAT JSON) {};", ex3.sql));
    let ex3_val: Value = serde_json::from_str(ex3_plan_json.trim()).unwrap();
    let mut ex3_ctes = Vec::new();
    collect_plan_cte_scans(&ex3_val[0]["Plan"], &mut ex3_ctes);
    assert!(
        ex3_ctes.is_empty(),
        "Expected NOT MATERIALIZED CTE to be inlined (no CTE Scan), got: {ex3_ctes:?}"
    );

    // 2. Example 4 (spend_share_report): inner `WITH s AS MATERIALIZED` -> CTE Scan on `s`
    let ex4_path = fixtures_dir().join("reports/spend_share_report.sqlm");
    let ex4_proj = resolve_project(&[ex4_path.clone()], schema.clone()).unwrap();
    let ex4 = Compiler::new(&ex4_proj)
        .compile_definition(&ex4_path, "spend_share_report")
        .unwrap();
    let ex4_plan_json = pg.run_sql(&format!("EXPLAIN (FORMAT JSON) {};", ex4.sql));
    let ex4_val: Value = serde_json::from_str(ex4_plan_json.trim()).unwrap();
    let mut ex4_ctes = Vec::new();
    collect_plan_cte_scans(&ex4_val[0]["Plan"], &mut ex4_ctes);
    assert!(
        ex4_ctes.iter().any(|c| c == "s"),
        "Expected MATERIALIZED CTE Scan on 's', got: {ex4_ctes:?}"
    );

    // 3. Lift rule: calling spend_share twice lifts `spend_share_1 AS MATERIALIZED` -> CTE Scan on `spend_share_1`
    let dir = std::env::temp_dir().join(format!("sqlm_pg_lift_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let reports = fixtures_dir().join("lib/reports.sqlm").canonicalize().unwrap();
    let qfile = dir.join("double_share.sqlm");
    std::fs::write(
        &qfile,
        format!(
            "from '{}' import spend_share;\n\
             query double_share() as (\n\
               from spend_share('2026-11-01', '2026-12-01') a\n\
               join spend_share('2026-11-01', '2026-12-01') b on b.user_id = a.user_id\n\
               select a.user_id, a.share, b.share as share_b\n\
             );\n",
            reports.display()
        ),
    )
    .unwrap();
    let lift_proj = resolve_project(&[qfile.clone()], schema).unwrap();
    let lift = Compiler::new(&lift_proj)
        .compile_definition(&qfile, "double_share")
        .unwrap();
    let lift_plan_json = pg.run_sql(&format!("EXPLAIN (FORMAT JSON) {};", lift.sql));
    let lift_val: Value = serde_json::from_str(lift_plan_json.trim()).unwrap();
    let mut lift_ctes = Vec::new();
    collect_plan_cte_scans(&lift_val[0]["Plan"], &mut lift_ctes);
    let cte_set: HashSet<&str> = lift_ctes.iter().map(String::as_str).collect();
    assert!(
        cte_set.contains("spend_share_1"),
        "Expected lift-rule MATERIALIZED CTE Scan on 'spend_share_1', got: {lift_ctes:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_oracle_analytics_syntax() {
    let Some(pg) = PgHarness::start("analytics") else {
        return;
    };

    let schema_sql = std::fs::read_to_string(fixtures_dir().join("schema.sql")).unwrap();
    pg.reset_with_schema(&schema_sql);
    pg.run_sql(
        r#"
        INSERT INTO users (id, email, plan, last_seen_at, deleted_at) VALUES
          (1, 'alice@example.com', 'pro',  '2026-11-25T10:00:00Z', NULL),
          (2, 'bob@example.com',   'free', '2026-11-20T10:00:00Z', NULL),
          (3, 'carol@example.com', 'pro',  '2026-11-10T10:00:00Z', '2026-11-15T00:00:00Z');

        INSERT INTO orders (id, user_id, status, total, placed_at) VALUES
          (101, 1, 'paid', 100.00, '2026-10-10T12:00:00Z'),
          (102, 1, 'paid', 150.00, '2026-11-05T12:00:00Z'),
          (103, 1, 'paid',  50.00, '2026-11-20T12:00:00Z'),
          (104, 2, 'paid', 200.00, '2026-11-12T12:00:00Z');
        "#,
    );

    let dir = std::env::temp_dir().join(format!("sqlm_analytics_files_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let orders_lib = fixtures_dir().join("lib/orders.sqlm").canonicalize().unwrap();
    let analytics_file = dir.join("analytics.sqlm");
    std::fs::write(
        &analytics_file,
        format!(
            r#"
            from '{}' import paid_orders;

            query order_windows() as (
              from orders
              select id,
                     user_id,
                     row_number() over (partition by user_id order by placed_at) as rn,
                     rank() over (order by total desc) as rnk,
                     lag(total) over (partition by user_id order by placed_at) as prev_total,
                     lag(total, 1, 0) over (partition by user_id order by placed_at) as prev_total_safe,
                     sum(total) over (partition by user_id order by placed_at rows between unbounded preceding and current row) as running_total,
                     date_trunc('month', placed_at) as order_month,
                     extract(month from placed_at) as month_num
              order by id
            );

            query latest_order_per_user() as (
              select distinct on (user_id) user_id, id, total
              from orders
              order by user_id, placed_at desc
            );

            query combined_windows() as (
              from paid_orders('2026-10-01', '2026-11-01')
              select 'oct' as bucket, user_id, total
              union all
              from paid_orders('2026-11-01', '2026-12-01')
              select 'nov' as bucket, user_id, total
              order by bucket, user_id
            );

            query between_and_exists() as (
              from users u
              where exists (
                from orders o
                where o.user_id = u.id
                  and o.total between 100 and 200
                select 1
              )
              select u.id, u.email
              order by u.id
            );
            "#,
            orders_lib.display()
        ),
    )
    .unwrap();

    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();
    let project = resolve_project(&[analytics_file.clone()], schema).unwrap();
    let compiled = Compiler::new(&project).compile_all().unwrap();

    for entry in &compiled {
        // 1. Verify Postgres column names, order, and types match sqlm's inference
        let pg_cols = pg_describe_query_columns(&pg, &entry.sql);
        let inferred = entry.signature.returns.as_ref().unwrap();
        assert_row_types_match_pg(&entry.name, inferred, &pg_cols);

        // 2. Execute against Postgres and verify non-nullability soundness
        let rows = pg.query_rows(&format!("{};", entry.sql));
        assert_non_null_soundness(&entry.name, inferred, &rows);
        assert!(!rows.is_empty(), "Expected rows for '{}'", entry.name);
    }

    let by_name = |n: &str| compiled.iter().find(|c| c.name == n).unwrap();

    // Check window function signatures specifically
    assert_eq!(
        by_name("order_windows").signature.format(),
        "order_windows() → {id bigint!, user_id bigint!, rn bigint!, rnk bigint!, prev_total numeric?, prev_total_safe numeric!, running_total numeric?, order_month timestamptz!, month_num numeric!}"
    );

    // Check DISTINCT ON returned 1 row per user (users 1 and 2)
    let latest_rows = pg.query_rows(&format!("{};", by_name("latest_order_per_user").sql));
    assert_eq!(latest_rows.len(), 2);
    assert_eq!(latest_rows[0][1].as_deref(), Some("103")); // Alice's latest order
    assert_eq!(latest_rows[1][1].as_deref(), Some("104")); // Bob's latest order

    // Check UNION ALL returned all 4 orders (1 in oct + 3 in nov)
    let union_rows = pg.query_rows(&format!("{};", by_name("combined_windows").sql));
    assert_eq!(union_rows.len(), 4);

    // Check BETWEEN + EXISTS returned Alice and Bob (excludes Carol who has no orders)
    let be_rows = pg.query_rows(&format!("{};", by_name("between_and_exists").sql));
    assert_eq!(be_rows.len(), 2);
    assert_eq!(be_rows[0][1].as_deref(), Some("alice@example.com"));
    assert_eq!(be_rows[1][1].as_deref(), Some("bob@example.com"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_oracle_init_and_schema_pull() {
    let Some(pg) = PgHarness::start("schema_pull") else {
        return;
    };

    pg.reset_with_schema(
        r#"
        CREATE TABLE accounts (
            id bigint PRIMARY KEY,
            email character varying(120) NOT NULL,
            bio text,
            balance numeric(10, 2) NOT NULL DEFAULT 0,
            tags text[] NOT NULL DEFAULT '{}',
            meta jsonb,
            created_at timestamp with time zone NOT NULL DEFAULT now()
        );

        CREATE TABLE memberships (
            org_id bigint NOT NULL,
            account_id bigint NOT NULL REFERENCES accounts(id),
            role text NOT NULL,
            PRIMARY KEY (org_id, account_id)
        );

        CREATE VIEW active_accounts AS
        SELECT id, email, balance FROM accounts WHERE bio IS NOT NULL;
        "#,
    );

    let proj_dir =
        std::env::temp_dir().join(format!("sqlm_pull_proj_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&proj_dir);
    std::fs::create_dir_all(proj_dir.join("sql")).unwrap();

    // Put the connection string in .env (not sqlm.toml)
    std::fs::write(
        proj_dir.join(".env"),
        format!("DATABASE_URL=\"{}\"\n", pg.database_url()),
    )
    .unwrap();

    let bin = env!("CARGO_BIN_EXE_sqlm");

    // 1. `sqlm init --yes --pull` writes sqlm.toml and pulls .sqlm/schema.sql
    let init_out = Command::new(bin)
        .args(["init", "--yes", "--pull", "--lang", "none"])
        .current_dir(&proj_dir)
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    assert!(
        init_out.status.success(),
        "sqlm init --yes --pull failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&init_out.stdout),
        String::from_utf8_lossy(&init_out.stderr)
    );

    let pulled_path = proj_dir.join(".sqlm/schema.sql");
    assert!(pulled_path.is_file(), "expected .sqlm/schema.sql to exist");
    let pulled_ddl = std::fs::read_to_string(&pulled_path).unwrap();
    assert!(pulled_ddl.contains("create table accounts"), "{pulled_ddl}");
    assert!(pulled_ddl.contains("id bigint primary key"), "{pulled_ddl}");
    assert!(pulled_ddl.contains("email varchar(120) not null"), "{pulled_ddl}");
    assert!(pulled_ddl.contains("tags text[] not null"), "{pulled_ddl}");
    assert!(pulled_ddl.contains("created_at timestamptz not null"), "{pulled_ddl}");
    assert!(pulled_ddl.contains("primary key (org_id, account_id)"), "{pulled_ddl}");
    assert!(pulled_ddl.contains("create table active_accounts"), "{pulled_ddl}");

    // 2. Write a .sqlm query referencing the pulled schema and run `sqlm check`
    std::fs::write(
        proj_dir.join("sql/accounts.sqlm"),
        r#"
        query account_summary() as (
            from accounts a
            join memberships m on m.account_id = a.id
            select a.id, a.email, a.bio, a.balance, m.role
        );
        "#,
    )
    .unwrap();

    let check_out = Command::new(bin)
        .arg("check")
        .current_dir(&proj_dir)
        .output()
        .unwrap();
    assert!(
        check_out.status.success(),
        "sqlm check against pulled schema failed: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains(
            "account_summary() → {id bigint!, email text!, bio text?, balance numeric!, role text!}"
        ),
        "{check_stdout}"
    );

    // 3. Standalone `sqlm schema pull` also works via sqlm.toml + .env
    let pull_out = Command::new(bin)
        .args(["schema", "pull"])
        .current_dir(&proj_dir)
        .env_remove("DATABASE_URL")
        .output()
        .unwrap();
    assert!(
        pull_out.status.success(),
        "sqlm schema pull failed: {}",
        String::from_utf8_lossy(&pull_out.stderr)
    );

    let _ = std::fs::remove_dir_all(&proj_dir);
}

#[test]
fn test_oracle_row_polymorphic_table_params() {
    let Some(pg) = PgHarness::start("poly_table_params") else {
        return;
    };

    let schema_sql = r#"
        CREATE TABLE users (
            id bigint PRIMARY KEY,
            org_id bigint NOT NULL,
            email text NOT NULL,
            deleted boolean NOT NULL DEFAULT false
        );
        CREATE TABLE posts (
            id bigint PRIMARY KEY,
            org_id bigint NOT NULL,
            title text NOT NULL,
            deleted boolean NOT NULL DEFAULT false
        );
    "#;
    pg.reset_with_schema(schema_sql);
    pg.run_sql(
        r#"
        INSERT INTO users (id, org_id, email, deleted) VALUES
            (1, 10, 'alice@example.com', false),
            (2, 10, 'bob@example.com', true),
            (3, 20, 'carol@example.com', false);
        INSERT INTO posts (id, org_id, title, deleted) VALUES
            (100, 10, 'Hello', false),
            (101, 10, 'Draft', true);
        "#,
    );

    let dir = std::env::temp_dir().join(format!("sqlm_poly_pg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let schema_path = dir.join("schema.sql");
    std::fs::write(&schema_path, schema_sql).unwrap();

    let filters = dir.join("filters.sqlm");
    std::fs::write(
        &filters,
        r#"
        export fn exclude_soft_deleted($rows table { deleted bool!, .. }) as (
          from $rows
          where not deleted
        );

        export fn active_for_org($rows table { deleted bool!, org_id bigint!, .. }, $org_id bigint) as (
          from exclude_soft_deleted($rows)
          where org_id = $org_id
        );
        "#,
    )
    .unwrap();

    let queries = dir.join("queries.sqlm");
    std::fs::write(
        &queries,
        r#"
        from './filters.sqlm' import exclude_soft_deleted, active_for_org;

        query active_users() as (
          from exclude_soft_deleted(users)
          order by id
        );

        query org10_posts() as (
          from active_for_org(posts, 10)
          order by id
        );
        "#,
    )
    .unwrap();

    let schema = load_schema(&schema_path).unwrap();
    let project = resolve_project(&[queries.clone()], schema).unwrap();
    let compiled = Compiler::new(&project).compile_all().unwrap();

    for entry in &compiled {
        let pg_cols = pg_describe_query_columns(&pg, &entry.sql);
        let inferred = entry.signature.returns.as_ref().unwrap();
        assert_row_types_match_pg(&entry.name, inferred, &pg_cols);
        let rows = pg.query_rows(&format!("{};", entry.sql));
        assert_non_null_soundness(&entry.name, inferred, &rows);
    }

    let by_name = |n: &str| compiled.iter().find(|c| c.name == n).unwrap();
    let user_rows = pg.query_rows(&format!("{};", by_name("active_users").sql));
    assert_eq!(user_rows.len(), 2);
    assert_eq!(user_rows[0][2].as_deref(), Some("alice@example.com"));
    assert_eq!(user_rows[1][2].as_deref(), Some("carol@example.com"));

    let post_rows = pg.query_rows(&format!("{};", by_name("org10_posts").sql));
    assert_eq!(post_rows.len(), 1);
    assert_eq!(post_rows[0][2].as_deref(), Some("Hello"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_oracle_window_frame_param_substitution() {
    let Some(pg) = PgHarness::start("window_frame_param") else {
        return;
    };

    let schema_sql = r#"
        CREATE TABLE entries (
            id bigint PRIMARY KEY,
            user_id text NOT NULL,
            created_at timestamp NOT NULL,
            sentiment_score double precision NOT NULL
        );
    "#;
    pg.reset_with_schema(schema_sql);
    pg.run_sql(
        r#"
        INSERT INTO entries (id, user_id, created_at, sentiment_score) VALUES
            (1, 'u1', '2026-11-01 00:00:00', 2.0),
            (2, 'u1', '2026-11-05 00:00:00', 4.0),
            (3, 'u1', '2026-11-20 00:00:00', 10.0);
        "#,
    );

    let dir = std::env::temp_dir().join(format!("sqlm_win_param_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema_path = dir.join("schema.sql");
    std::fs::write(&schema_path, schema_sql).unwrap();

    let file = dir.join("sentiment.sqlm");
    std::fs::write(
        &file,
        r#"
        export fn entries_by_user($id text) as (
            from entries
            where user_id = $id
            select *
        );

        export fn rolling_average_sentiment($interval interval) as (
            from entries_by_user('u1') entry
            select
                created_at,
                sentiment_score,
                AVG(sentiment_score) OVER (
                    ORDER BY created_at
                    RANGE BETWEEN $interval PRECEDING AND CURRENT ROW
                ) AS rolling_7d_avg
        );

        query seven_day_rolling_average_sentiment() as (
            from rolling_average_sentiment('7 days')
            order by created_at
        );

        query custom_rolling_average_sentiment($win interval) as (
            from rolling_average_sentiment($win)
            order by created_at
        );
        "#,
    )
    .unwrap();

    let schema = load_schema(&schema_path).unwrap();
    let project = resolve_project(&[file.clone()], schema).unwrap();
    let compiled = Compiler::new(&project)
        .compile_definition(&file, "seven_day_rolling_average_sentiment")
        .unwrap();

    assert!(
        compiled
            .sql
            .contains("RANGE BETWEEN INTERVAL '7 days' PRECEDING AND CURRENT ROW"),
        "expected $interval to be substituted as INTERVAL '7 days':\n{}",
        compiled.sql
    );
    assert!(!compiled.sql.contains("$interval"), "{}", compiled.sql);

    let rows = pg.query_rows(&format!("{};", compiled.sql));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0][2].as_deref(), Some("2"));
    assert_eq!(rows[1][2].as_deref(), Some("3")); // avg(2, 4) within 7 days
    assert_eq!(rows[2][2].as_deref(), Some("10")); // >7 days later

    // Also verify runtime `query($win interval)` compiles to `$1::interval` and runs in Postgres
    let compiled_param = Compiler::new(&project)
        .compile_definition(&file, "custom_rolling_average_sentiment")
        .unwrap();
    assert!(
        compiled_param
            .sql
            .contains("RANGE BETWEEN $1::interval PRECEDING AND CURRENT ROW"),
        "{}",
        compiled_param.sql
    );
    let param_rows = pg.query_rows(&format!(
        "PREPARE _roll AS {};\nEXECUTE _roll('7 days'::interval);\nDEALLOCATE _roll;",
        compiled_param.sql
    ));
    assert_eq!(param_rows, rows);

    // Also verify `export expr rolling_avg(...)` computing 7d & 30d in a single scan
    let expr_file = dir.join("rolling_expr.sqlm");
    std::fs::write(
        &expr_file,
        r#"
        export fn entries_by_user($id text) as (
            from entries
            where user_id = $id
        );

        export expr rolling_avg(
            $val double precision?,
            $order_by timestamp?,
            $interval interval
        ) as (
            AVG($val) OVER (
                ORDER BY $order_by
                RANGE BETWEEN $interval PRECEDING AND CURRENT ROW
            )
        );

        query multi_window_sentiment() as (
            from entries_by_user('u1')
            select
                created_at,
                rolling_avg(sentiment_score, created_at, '7 days') as avg_7d,
                rolling_avg(sentiment_score, created_at, '30 days') as avg_30d
            order by created_at
        );
        "#,
    )
    .unwrap();
    let expr_schema = load_schema(&schema_path).unwrap();
    let expr_proj = resolve_project(&[expr_file.clone()], expr_schema).unwrap();
    let expr_compiled = Compiler::new(&expr_proj)
        .compile_definition(&expr_file, "multi_window_sentiment")
        .unwrap();
    let pg_cols = pg_describe_query_columns(&pg, &expr_compiled.sql);
    assert_row_types_match_pg(
        "multi_window_sentiment",
        expr_compiled.signature.returns.as_ref().unwrap(),
        &pg_cols,
    );
    let expr_rows = pg.query_rows(&format!("{};", expr_compiled.sql));
    assert_eq!(expr_rows.len(), 3);
    // Row 3 (Nov 20): 7d window only sees 10.0; 30d window sees (2 + 4 + 10) / 3 = 5.333...
    assert_eq!(expr_rows[2][1].as_deref(), Some("10"));
    let avg_30d: f64 = expr_rows[2][2].as_deref().unwrap().parse().unwrap();
    assert!((avg_30d - (16.0 / 3.0)).abs() < 1e-6, "got {avg_30d}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_oracle_dedupe_poly_expr_hygiene_and_dml_cte() {
    let Some(pg) = PgHarness::start("edge_cases_3") else {
        return;
    };

    let schema_sql = r#"
        CREATE TABLE users (
            id bigint PRIMARY KEY,
            email text NOT NULL,
            deleted_at timestamp
        );
        CREATE TABLE posts (
            id bigint PRIMARY KEY,
            user_id bigint NOT NULL,
            title text NOT NULL,
            score double precision NOT NULL,
            created_at timestamp NOT NULL,
            deleted_at timestamp
        );
    "#;
    pg.reset_with_schema(schema_sql);
    pg.run_sql(
        r#"
        INSERT INTO users (id, email, deleted_at) VALUES
            (1, 'alice@example.com', NULL),
            (2, 'bob@example.com', '2026-11-01 00:00:00');
        INSERT INTO posts (id, user_id, title, score, created_at, deleted_at) VALUES
            (10, 1, 'First', 2.0, '2026-11-01 00:00:00', NULL),
            (11, 1, 'Second', 6.0, '2026-11-03 00:00:00', NULL),
            (12, 2, 'Deleted', 100.0, '2026-11-02 00:00:00', '2026-11-05 00:00:00');
        "#,
    );

    let dir = std::env::temp_dir().join(format!("sqlm_edge3_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema_path = dir.join("schema.sql");
    std::fs::write(&schema_path, schema_sql).unwrap();

    let file = dir.join("edges.sqlm");
    std::fs::write(
        &file,
        r#"
        export fn live($rows table { deleted_at timestamp?, .. }) as (
            from $rows
            where deleted_at is null
        );

        -- Parameter names intentionally collide with caller column/alias names (`val`, `order_by`)
        export expr rolling_avg($val double precision?, $order_by timestamp?, $interval interval) as (
            AVG($val) OVER (
                ORDER BY $order_by
                RANGE BETWEEN $interval PRECEDING AND CURRENT ROW
            )
        );

        -- 1a. Two calls to `live` with different tables must NOT be merged
        query live_users_and_posts() as (
            from live(users) u
            join live(posts) p on p.user_id = u.id
            select u.email, p.title
            order by p.id
        );

        -- 1b. Two calls to `live` passing a top-level CTE `base` ARE deduped AFTER `base`
        query dedup_cte_arg() as (
            with base as (from posts select id, user_id, title, deleted_at)
            from live(base) a
            join live(base) b on b.id = a.id
            select a.id, b.title
            order by a.id
        );

        -- 1c. Outer `live(users)` and inner subquery shadowing `users` with a different CTE must NOT be merged
        query shadowed_cte_not_merged() as (
            from live(users) u
            join (
                with users as (from posts select id, user_id, title, deleted_at)
                from live(users) p
                select p.user_id, p.title
            ) sub on sub.user_id = u.id
            select u.email, sub.title
            order by sub.title
        );

        -- 2. `expr` hygiene: caller has column/alias named `val` and outer ORDER BY
        query expr_hygiene() as (
            with src as (from posts where deleted_at is null select id, score as val, created_at)
            from src
            select
                id,
                val,
                rolling_avg(val, created_at, '7 days') as order_by
            order by id desc
        );

        -- 3. `mut` with bare `with` DML CTE does not emit misleading `NOT MATERIALIZED`
        mut purge_deleted_posts() as (
            with removed as (
                delete from posts where deleted_at is not null returning id
            )
            delete from users
            using removed
            where users.id = removed.id
            returning users.id
        );
        "#,
    )
    .unwrap();

    let schema = load_schema(&schema_path).unwrap();
    let project = resolve_project(&[file.clone()], schema).unwrap();
    let compiled = Compiler::new(&project).compile_all().unwrap();
    let by_name = |n: &str| compiled.iter().find(|c| c.name == n).unwrap();

    // 1a: different tables not merged
    let q1a = by_name("live_users_and_posts");
    assert!(!q1a.sql.contains("WITH "), "{}", q1a.sql);
    let r1a = pg.query_rows(&format!("{};", q1a.sql));
    assert_eq!(r1a.len(), 2);

    // 1b: top-level CTE arg deduped AFTER `base` in WITH
    let q1b = by_name("dedup_cte_arg");
    let base_pos = q1b.sql.find("base AS").expect("base CTE");
    let lifted_pos = q1b.sql.find("live_1 AS").expect("lifted live_1 CTE");
    assert!(
        base_pos < lifted_pos,
        "lifted CTE must appear after 'base':\n{}",
        q1b.sql
    );
    let r1b = pg.query_rows(&format!("{};", q1b.sql));
    assert_eq!(r1b.len(), 2);

    // 1c: shadowed CTE not merged with outer schema table
    let q1c = by_name("shadowed_cte_not_merged");
    assert!(!q1c.sql.contains("live_1"), "must not merge shadowed CTE:\n{}", q1c.sql);
    let r1c = pg.query_rows(&format!("{};", q1c.sql));
    assert_eq!(r1c.len(), 2);
    assert_eq!(r1c[0][1].as_deref(), Some("First"));
    assert_eq!(r1c[1][1].as_deref(), Some("Second"));

    // 2: expr hygiene with colliding names and outer ORDER BY
    let q2 = by_name("expr_hygiene");
    let r2 = pg.query_rows(&format!("{};", q2.sql));
    assert_eq!(r2.len(), 2);
    assert_eq!(r2[0][0].as_deref(), Some("11")); // id DESC -> 11 first, avg(2, 6) = 4
    assert_eq!(r2[0][2].as_deref(), Some("4"));
    assert_eq!(r2[1][0].as_deref(), Some("10"));
    assert_eq!(r2[1][2].as_deref(), Some("2"));

    // 3: DML CTE emits plain `WITH removed AS (` without `NOT MATERIALIZED` and executes in Postgres
    let m3 = by_name("purge_deleted_posts");
    assert!(
        m3.sql.contains("WITH removed AS (\n"),
        "expected plain `WITH removed AS (` without NOT MATERIALIZED:\n{}",
        m3.sql
    );
    assert!(
        !m3.sql.contains("NOT MATERIALIZED"),
        "DML CTE should not emit NOT MATERIALIZED:\n{}",
        m3.sql
    );
    pg.run_sql(&format!("BEGIN;\n{};\nROLLBACK;", m3.sql));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_oracle_unused_type_checker_smoke() {
    // Keep TypeChecker imported for future differential oracle checks
    let schema = load_schema(&fixtures_dir().join("schema.sql")).unwrap();
    let entry = fixtures_dir().join("lib/orders.sqlm");
    let project = resolve_project(&[entry.clone()], schema).unwrap();
    let sig = TypeChecker::new(&project)
        .infer_definition(&entry, "spend_by_user")
        .unwrap();
    assert_eq!(sig.name, "spend_by_user");
}

#[test]
fn test_oracle_generated_pg_stubs_and_overload_resolution() {
    let Some(pg) = PgHarness::start("pg_stubs_oracle") else {
        return;
    };

    let major_rows = pg.query_rows("SELECT (current_setting('server_version_num')::int / 10000)::text;");
    let server_major = major_rows[0][0].as_deref().unwrap();
    let snap = sqlm::select_bundled_pg(Some(server_major))
        .unwrap_or_else(|_| sqlm::default_bundled_pg());
    let dialect = sqlm::Dialect::builtin_pg();

    // 1. Sweep generated non-polymorphic scalar `extern expr` signatures from the bundled `pg`
    //    snapshot and compare sqlm's resolved return type against real Postgres (`CREATE TEMP VIEW`
    //    + `pg_attribute`, which runs Postgres's exact parser & overload resolver without executing
    //    the function body).
    //
    //    Pick types with clean typed-null literal syntax in Postgres.
    let supported_test_types: HashSet<&str> = [
        "smallint",
        "integer",
        "bigint",
        "numeric",
        "real",
        "double precision",
        "text",
        "boolean",
        "date",
        "timestamp",
        "timestamptz",
        "time",
        "timetz",
        "interval",
        "uuid",
        "json",
        "jsonb",
        "bytea",
        "inet",
        "cidr",
        "macaddr",
        "oid",
        "bit",
        "varbit",
        "point",
        "box",
        "circle",
        "path",
        "polygon",
        "tsvector",
        "tsquery",
    ]
    .into_iter()
    .collect();

    // SQL reserved keywords that cannot be called as bare `name(...)` in Postgres SQL
    let reserved_call_names: HashSet<&str> = [
        "all", "analyse", "analyze", "and", "any", "array", "as", "asc", "asymmetric", "both",
        "case", "cast", "check", "collate", "column", "constraint", "create", "current_catalog",
        "current_date", "current_role", "current_time", "current_timestamp", "current_user",
        "default", "deferrable", "desc", "distinct", "do", "else", "end", "except", "false",
        "fetch", "for", "foreign", "from", "grant", "group", "having", "in", "initially",
        "intersect", "into", "lateral", "leading", "limit", "localtime", "localtimestamp", "not",
        "null", "offset", "on", "only", "or", "order", "placing", "primary", "references",
        "returning", "select", "session_user", "some", "symmetric", "table", "then", "to",
        "trailing", "true", "union", "unique", "user", "using", "variadic", "when", "where",
        "window", "with", "overlay", "position", "substring", "trim", "extract", "treat",
        "xmlexists", "xmlparse", "xmlpi", "xmlroot", "xmlserialize", "xmlconcat", "xmlforest",
        "xmlelement", "xmlagg", "normalize", "collation",
    ]
    .into_iter()
    .collect();

    let mut cases: Vec<(String, String, String)> = Vec::new(); // (label, sql_expr, expected_pg_type)
    let mut seen_exprs: HashSet<String> = HashSet::new();

    let mut names: Vec<&String> = snap.safe_by_name.keys().collect();
    names.sort();

    for fn_name in names {
        if reserved_call_names.contains(fn_name.as_str()) {
            continue;
        }
        let overloads = &snap.safe_by_name[fn_name];
        for decl in overloads {
            if decl.kind != sqlm::ExternKind::Expr || !decl.type_params.is_empty() {
                continue;
            }
            if decl.params.iter().any(|p| p.variadic) {
                continue;
            }
            let mut param_types = Vec::new();
            let mut all_ok = true;
            for p in &decl.params {
                match &p.ty {
                    sqlm::TypeExpr::Concrete(t) if supported_test_types.contains(t.as_str()) => {
                        param_types.push(t.clone());
                    }
                    _ => {
                        all_ok = false;
                        break;
                    }
                }
            }
            if !all_ok {
                continue;
            }
            let arg_infos: Vec<sqlm::CallArgInfo> = param_types
                .iter()
                .map(|t| sqlm::CallArgInfo {
                    pg_type: t.clone(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                })
                .collect();
            let Ok(resolved) = dialect.resolve_overload(
                fn_name,
                overloads,
                &arg_infos,
                sqlm::CallPosition::Scalar {
                    has_group_by: false,
                    has_filter: false,
                },
            ) else {
                continue;
            };
            let Some(ret_vt) = resolved.return_value else {
                continue;
            };
            if ret_vt.pg_type == "void" || ret_vt.pg_type == "unknown" {
                continue;
            }
            let sql_args = param_types
                .iter()
                .map(|t| format!("NULL::{t}"))
                .collect::<Vec<_>>()
                .join(", ");
            let sql_expr = format!("pg_catalog.{fn_name}({sql_args})");
            if seen_exprs.insert(sql_expr.clone()) {
                cases.push((
                    format!("{fn_name}({})", param_types.join(", ")),
                    sql_expr,
                    ret_vt.pg_type,
                ));
            }
        }
    }

    assert!(
        cases.len() >= 500,
        "expected >= 500 generated non-polymorphic signatures to oracle-check, got {}",
        cases.len()
    );

    // 2. Explicit untyped-literal & widened-input overload resolution checks against real Postgres!
    let overload_probes: &[(&str, &str, Vec<sqlm::CallArgInfo>)] = &[
        // Untyped integer & numeric literals against overloaded functions
        (
            "abs",
            "abs(1)",
            vec![sqlm::CallArgInfo {
                pg_type: "integer".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "abs",
            "abs(1.5)",
            vec![sqlm::CallArgInfo {
                pg_type: "numeric".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "round",
            "round(1.5)",
            vec![sqlm::CallArgInfo {
                pg_type: "numeric".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "round",
            "round(1)",
            vec![sqlm::CallArgInfo {
                pg_type: "integer".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "sqrt",
            "sqrt(1)",
            vec![sqlm::CallArgInfo {
                pg_type: "integer".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "sqrt",
            "sqrt(1.5)",
            vec![sqlm::CallArgInfo {
                pg_type: "numeric".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "power",
            "power(2, 3)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "integer".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "integer".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        // Untyped string literals ('foo') and date widening
        (
            "length",
            "length('foo')",
            vec![sqlm::CallArgInfo {
                pg_type: "unknown".into(),
                nullable: false,
                is_string_literal: true,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "left",
            "left('hello', 2)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "integer".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "date_trunc",
            "date_trunc('day', NULL::date)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "date".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "date_trunc",
            "date_trunc('day', NULL::timestamp)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "timestamp".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "date_trunc",
            "date_trunc('day', NULL::timestamptz)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "timestamptz".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "date_trunc",
            "date_trunc('day', NULL::interval)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "interval".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "age",
            "age(NULL::date)",
            vec![sqlm::CallArgInfo {
                pg_type: "date".into(),
                nullable: false,
                is_string_literal: false,
                is_null_literal: false,
                is_star: false,
            }],
        ),
        (
            "replace",
            "replace('abc', 'a', 'b')",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "split_part",
            "split_part('a,b,c', ',', 2)",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "integer".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "lower",
            "lower(NULL)",
            vec![sqlm::CallArgInfo {
                pg_type: "unknown".into(),
                nullable: true,
                is_string_literal: false,
                is_null_literal: true,
                is_star: false,
            }],
        ),
        (
            "to_char",
            "to_char(NULL::timestamptz, 'YYYY-MM-DD')",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "timestamptz".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
        (
            "to_char",
            "to_char(1, '999')",
            vec![
                sqlm::CallArgInfo {
                    pg_type: "integer".into(),
                    nullable: false,
                    is_string_literal: false,
                    is_null_literal: false,
                    is_star: false,
                },
                sqlm::CallArgInfo {
                    pg_type: "unknown".into(),
                    nullable: false,
                    is_string_literal: true,
                    is_null_literal: false,
                    is_star: false,
                },
            ],
        ),
    ];

    for (fn_name, sql_expr, arg_infos) in overload_probes {
        let overloads = snap
            .safe_by_name
            .get(*fn_name)
            .unwrap_or_else(|| panic!("missing '{fn_name}' in bundled pg snapshot"));
        let resolved = dialect
            .resolve_overload(
                fn_name,
                overloads,
                arg_infos,
                sqlm::CallPosition::Scalar {
                    has_group_by: false,
                    has_filter: false,
                },
            )
            .unwrap_or_else(|e| panic!("sqlm failed to resolve probe '{sql_expr}': {e}"));
        let expected = resolved.return_value.unwrap().pg_type;
        cases.push((format!("probe:{sql_expr}"), (*sql_expr).to_string(), expected));
    }

    // Batch-check every single case in ONE Postgres query using CREATE TEMP VIEW + pg_attribute!
    let mut script = String::from(
        "CREATE TEMP TABLE _oracle_results (idx int, pg_type text, err text);\nDO $$\nBEGIN\n",
    );
    for (idx, (_, sql_expr, _)) in cases.iter().enumerate() {
        let escaped = sql_expr.replace('\'', "''");
        script.push_str(&format!(
            "  BEGIN\n    EXECUTE 'DROP VIEW IF EXISTS _v';\n    EXECUTE 'CREATE TEMP VIEW _v AS SELECT {escaped} AS r';\n    INSERT INTO _oracle_results SELECT {idx}, format_type(a.atttypid, NULL), NULL FROM pg_attribute a WHERE a.attrelid = '_v'::regclass AND a.attnum = 1;\n  EXCEPTION WHEN OTHERS THEN\n    INSERT INTO _oracle_results VALUES ({idx}, NULL, SQLERRM);\n  END;\n"
        ));
    }
    script.push_str("END $$;\nSELECT idx, pg_type, err FROM _oracle_results ORDER BY idx;\n");

    let rows = pg.query_rows(&script);
    assert_eq!(rows.len(), cases.len(), "expected one oracle row per test case");

    let mut checked = 0usize;
    let mut mismatches = Vec::new();
    for (row, (label, sql_expr, sqlm_ty)) in rows.iter().zip(cases.iter()) {
        let pg_raw = row[1].as_deref();
        let pg_err = row[2].as_deref();
        if let Some(err) = pg_err {
            // Overload probes must NEVER fail in Postgres; generated catalog rows should also succeed.
            mismatches.push(format!("{label} ({sql_expr}): Postgres error '{err}' (sqlm expected '{sqlm_ty}')"));
            continue;
        }
        let pg_norm = normalize_pg_type(pg_raw.unwrap());
        let sqlm_norm = normalize_pg_type(sqlm_ty);
        checked += 1;
        if pg_norm != sqlm_norm {
            mismatches.push(format!(
                "{label} ({sql_expr}): sqlm='{sqlm_norm}' vs postgres='{pg_norm}' (raw: '{}')",
                pg_raw.unwrap()
            ));
        }
    }

    assert!(
        mismatches.is_empty(),
        "Postgres type oracle found {} mismatch(es) out of {} cases:\n{}",
        mismatches.len(),
        cases.len(),
        mismatches.join("\n")
    );
    eprintln!(
        "Postgres type oracle verified {checked}/{} generated + overload-probe signatures with 100% agreement!",
        cases.len()
    );
}
