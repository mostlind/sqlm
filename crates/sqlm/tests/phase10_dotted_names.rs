use std::collections::HashMap;
use std::path::{Path, PathBuf};

use sqlm::db::{PulledColumn, PulledTable, render_schema_ddl};
use sqlm::{Analysis, Compiler, TypeChecker, load_schema, parse_schema, resolve_project};

fn tmp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sqlm_p10_{label}_{}", std::process::id()));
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
fn test_dotted_table_names_select_dml_polymorphic_and_case_folding() {
    let root = tmp_dir("dotted");
    let schema_file = root.join("schema.sql");
    write_file(
        &schema_file,
        r#"
create table public.users (
    id text primary key,
    email text not null
);

create table stripe.customers (
    id text primary key,
    user_id text not null references public.users(id)
);

create table Stripe.Charges (
    id text primary key,
    customer_id text not null references stripe.customers(id),
    amount bigint not null,
    deleted_at timestamp
);

create table "Analytics"."DailyMetrics" (
    day date primary key,
    "TotalAmount" bigint not null
);
"#,
    );

    let main_sqlm = root.join("main.sqlm");
    let main_src = r#"
export fn active_rows($rows table { deleted_at timestamp?, .. }) as (
    from $rows
    where deleted_at is null
);

query charge_details() as (
    from Stripe.Charges
    join users u on u.id = charges.customer_id
    select
        charges.id,
        stripe.charges.amount,
        u.email
);

query qualified_star_and_quoted() as (
    from stripe.charges
    join "Analytics"."DailyMetrics" dm on true
    select stripe.charges.*, dm."TotalAmount"
);

query active_charges_poly() as (
    from active_rows(stripe.charges) c
    select c.id, c.amount
);

mut archive_charge($id text, $ts timestamp) as (
    update stripe.charges
    set deleted_at = $ts
    where charges.id = $id
    returning id, deleted_at
);

mut purge_charge($id text) as (
    delete from stripe.charges
    where id = $id
    returning id
);

mut copy_metrics() as (
    insert into "Analytics"."DailyMetrics"
    from stripe.charges c
    select c.deleted_at::date as day, c.amount as "TotalAmount"
    returning day
);
"#;
    write_file(&main_sqlm, main_src);

    let schema = load_schema(&schema_file).unwrap();
    assert!(schema.tables.contains_key("stripe.charges"));
    assert!(schema.tables.contains_key("Analytics.DailyMetrics"));
    assert!(schema.get_table("users").is_some());
    assert!(schema.get_table("public.users").is_some());
    assert!(schema.get_table("charges").is_none());

    let project = resolve_project(&[main_sqlm.clone()], schema.clone()).unwrap();
    let mut tc = TypeChecker::new(&project);

    let s1 = tc.infer_definition(&main_sqlm, "charge_details").unwrap();
    assert_eq!(
        s1.format(),
        "charge_details() → {id text!, amount bigint!, email text!}"
    );

    let s2 = tc
        .infer_definition(&main_sqlm, "qualified_star_and_quoted")
        .unwrap();
    assert_eq!(
        s2.format(),
        "qualified_star_and_quoted() → {id text!, customer_id text!, amount bigint!, deleted_at timestamp?, TotalAmount bigint!}"
    );

    let s3 = tc
        .infer_definition(&main_sqlm, "active_charges_poly")
        .unwrap();
    assert_eq!(
        s3.format(),
        "active_charges_poly() → {id text!, amount bigint!}"
    );

    let m1 = tc.infer_definition(&main_sqlm, "archive_charge").unwrap();
    assert_eq!(
        m1.format(),
        "archive_charge($id text, $ts timestamp) → {id text!, deleted_at timestamp?}"
    );

    let m2 = tc.infer_definition(&main_sqlm, "purge_charge").unwrap();
    assert_eq!(m2.format(), "purge_charge($id text) → {id text!}");

    let compiler = Compiler::new(&project);
    let c1 = compiler
        .compile_definition(&main_sqlm, "charge_details")
        .unwrap();
    assert!(c1.sql.contains("FROM stripe.charges"), "{}", c1.sql);
    assert!(c1.sql.contains("stripe.charges.amount"), "{}", c1.sql);

    let c2 = compiler
        .compile_definition(&main_sqlm, "qualified_star_and_quoted")
        .unwrap();
    assert!(
        c2.sql.contains("JOIN \"Analytics\".\"DailyMetrics\" AS dm"),
        "{}",
        c2.sql
    );
    assert!(c2.sql.contains("SELECT stripe.charges.*"), "{}", c2.sql);

    let c3 = compiler
        .compile_definition(&main_sqlm, "active_charges_poly")
        .unwrap();
    assert!(c3.sql.contains("FROM stripe.charges"), "{}", c3.sql);
    assert!(!c3.sql.contains("\"stripe.charges\""), "{}", c3.sql);

    let cm1 = compiler
        .compile_definition(&main_sqlm, "archive_charge")
        .unwrap();
    assert!(cm1.sql.contains("UPDATE stripe.charges"), "{}", cm1.sql);

    let cm2 = compiler
        .compile_definition(&main_sqlm, "purge_charge")
        .unwrap();
    assert!(cm2.sql.contains("DELETE FROM stripe.charges"), "{}", cm2.sql);

    let cm3 = compiler
        .compile_definition(&main_sqlm, "copy_metrics")
        .unwrap();
    assert!(
        cm3.sql
            .contains("INSERT INTO \"Analytics\".\"DailyMetrics\""),
        "{}",
        cm3.sql
    );

    // Aliased dotted table rejects unqualified/qualified original table name with hint
    let bad = root.join("bad.sqlm");
    write_file(
        &bad,
        r#"
query aliased_err() as (
    from stripe.charges c
    select charges.amount
);
query unqualified_non_public() as (
    from charges
    select amount
);
"#,
    );
    let bad_proj = resolve_project(&[bad.clone()], schema).unwrap();
    let mut bad_tc = TypeChecker::new(&bad_proj);
    let e1 = bad_tc.infer_definition(&bad, "aliased_err").unwrap_err();
    assert!(
        e1[0].message.contains("aliased as 'c'"),
        "{e1:?}"
    );
    let e2 = bad_tc
        .infer_definition(&bad, "unqualified_non_public")
        .unwrap_err();
    assert!(
        e2[0].message.contains("Unknown table 'charges'"),
        "{e2:?}"
    );

    // LSP hover, goto-definition, and find-references on dotted table name
    let analysis = Analysis::for_file(&main_sqlm, Some(&schema_file), &HashMap::new());
    let off = main_src.find("Stripe.Charges").unwrap() as u32;
    let hover = analysis.hover(&main_sqlm, off.into()).unwrap();
    assert!(
        hover.contents.starts_with("table stripe.charges → {"),
        "{}",
        hover.contents
    );
    let goto = analysis.goto_definition(&main_sqlm, off.into()).unwrap();
    assert_eq!(goto.path, schema_file.canonicalize().unwrap());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_render_schema_ddl_preserves_schema_qualified_names() {
    let tables = vec![
        PulledTable {
            schema: "public".to_string(),
            name: "users".to_string(),
            relkind: "r".to_string(),
            columns: vec![PulledColumn {
                name: "id".to_string(),
                data_type: "text".to_string(),
                not_null: true,
                is_pk: true,
            }],
        },
        PulledTable {
            schema: "stripe".to_string(),
            name: "charges".to_string(),
            relkind: "r".to_string(),
            columns: vec![PulledColumn {
                name: "id".to_string(),
                data_type: "text".to_string(),
                not_null: true,
                is_pk: true,
            }],
        },
        PulledTable {
            schema: "Analytics".to_string(),
            name: "DailyMetrics".to_string(),
            relkind: "r".to_string(),
            columns: vec![PulledColumn {
                name: "day".to_string(),
                data_type: "date".to_string(),
                not_null: true,
                is_pk: true,
            }],
        },
    ];

    let ddl = render_schema_ddl(&tables);
    assert!(ddl.contains("create table users ("), "{ddl}");
    assert!(ddl.contains("create table stripe.charges ("), "{ddl}");
    assert!(
        ddl.contains("create table \"Analytics\".\"DailyMetrics\" ("),
        "{ddl}"
    );
    assert!(!ddl.contains("stripe_charges"), "{ddl}");

    // Round-trip through parse_schema!
    let parsed = parse_schema(&ddl).unwrap();
    assert!(parsed.get_table("users").is_some());
    assert!(parsed.get_table("stripe.charges").is_some());
    assert!(parsed.get_table("Analytics.DailyMetrics").is_some());
}
