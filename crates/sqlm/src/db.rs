use std::collections::BTreeMap;
use std::str::FromStr;
use std::sync::Arc;

use tokio_postgres::NoTls;
use tokio_postgres::config::SslMode;
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::schema::parse_schema;
use crate::syntax::SyntaxKind;

#[derive(Debug, Clone)]
pub struct PullOptions {
    pub database_url: String,
    pub schemas: Vec<String>,
}

impl PullOptions {
    pub fn new(database_url: impl Into<String>) -> Self {
        Self {
            database_url: database_url.into(),
            schemas: vec!["public".to_string()],
        }
    }
}

#[derive(Debug, Clone)]
pub struct PulledColumn {
    pub name: String,
    pub data_type: String,
    pub not_null: bool,
    pub is_pk: bool,
}

#[derive(Debug, Clone)]
pub struct PulledTable {
    pub schema: String,
    pub name: String,
    pub relkind: String,
    pub columns: Vec<PulledColumn>,
}

#[derive(Debug, Clone)]
pub struct PullResult {
    pub ddl: String,
    pub table_count: usize,
    pub column_count: usize,
}

#[allow(deprecated)]
fn build_rustls_connector() -> Result<MakeRustlsConnect, String> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("Failed to initialize TLS config: {e}"))?
    .with_root_certificates(root_store)
    .with_no_client_auth();
    Ok(MakeRustlsConnect::new(config))
}

async fn connect_pg(url: &str) -> Result<tokio_postgres::Client, String> {
    let pg_cfg = tokio_postgres::Config::from_str(url)
        .map_err(|e| format!("Invalid Postgres connection string: {e}"))?;

    #[cfg(unix)]
    let is_unix_only = !pg_cfg.get_hosts().is_empty()
        && pg_cfg
            .get_hosts()
            .iter()
            .all(|h| matches!(h, tokio_postgres::config::Host::Unix(_)));
    #[cfg(not(unix))]
    let is_unix_only = false;

    match pg_cfg.get_ssl_mode() {
        SslMode::Disable => {
            let (client, connection) = pg_cfg
                .connect(NoTls)
                .await
                .map_err(|e| format!("Failed to connect to Postgres: {e}"))?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
        SslMode::Prefer if is_unix_only => {
            let (client, connection) = pg_cfg
                .connect(NoTls)
                .await
                .map_err(|e| format!("Failed to connect to Postgres: {e}"))?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
        SslMode::Prefer => {
            let tls = build_rustls_connector()?;
            match pg_cfg.connect(tls).await {
                Ok((client, connection)) => {
                    tokio::spawn(async move {
                        let _ = connection.await;
                    });
                    Ok(client)
                }
                Err(_) => {
                    let (client, connection) = pg_cfg
                        .connect(NoTls)
                        .await
                        .map_err(|e| format!("Failed to connect to Postgres: {e}"))?;
                    tokio::spawn(async move {
                        let _ = connection.await;
                    });
                    Ok(client)
                }
            }
        }
        SslMode::Require | _ => {
            let tls = build_rustls_connector()?;
            let (client, connection) = pg_cfg
                .connect(tls)
                .await
                .map_err(|e| format!("Failed to connect to Postgres: {e}"))?;
            tokio::spawn(async move {
                let _ = connection.await;
            });
            Ok(client)
        }
    }
}

const INTROSPECT_SQL: &str = r#"
SELECT
    n.nspname::text AS schema_name,
    c.relname::text AS table_name,
    c.relkind::text AS relkind,
    a.attname::text AS column_name,
    pg_catalog.format_type(a.atttypid, a.atttypmod) AS data_type,
    a.attnotnull AS not_null,
    COALESCE(
        (
            SELECT true
            FROM pg_catalog.pg_constraint con
            WHERE con.conrelid = c.oid
              AND con.contype = 'p'
              AND a.attnum = ANY(con.conkey)
            LIMIT 1
        ),
        false
    ) AS is_pk
FROM pg_catalog.pg_class c
JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
WHERE n.nspname = ANY($1)
  AND c.relkind IN ('r', 'p', 'v', 'm')
  AND a.attnum > 0
  AND NOT a.attisdropped
ORDER BY n.nspname, c.relname, a.attnum
"#;

pub async fn pull_schema_async(opts: &PullOptions) -> Result<PullResult, String> {
    let schemas: Vec<String> = if opts.schemas.is_empty() {
        vec!["public".to_string()]
    } else {
        opts.schemas.clone()
    };

    let client = connect_pg(&opts.database_url).await?;
    let rows = client
        .query(INTROSPECT_SQL, &[&schemas])
        .await
        .map_err(|e| format!("Failed to introspect Postgres schema: {e}"))?;

    let mut tables_map: BTreeMap<(String, String), PulledTable> = BTreeMap::new();
    let mut column_count = 0usize;

    for row in rows {
        let schema: String = row.get(0);
        let name: String = row.get(1);
        let relkind: String = row.get(2);
        let col_name: String = row.get(3);
        let raw_type: String = row.get(4);
        let not_null: bool = row.get(5);
        let is_pk: bool = row.get(6);

        let entry = tables_map
            .entry((schema.clone(), name.clone()))
            .or_insert_with(|| PulledTable {
                schema,
                name,
                relkind,
                columns: Vec::new(),
            });
        entry.columns.push(PulledColumn {
            name: col_name,
            data_type: normalize_pg_format_type(&raw_type),
            not_null,
            is_pk,
        });
        column_count += 1;
    }

    let tables: Vec<PulledTable> = tables_map.into_values().collect();
    let table_count = tables.len();
    let ddl = render_schema_ddl(&tables);

    if let Err(diags) = parse_schema(&ddl) {
        let msgs: Vec<String> = diags.into_iter().map(|d| d.message).collect();
        return Err(format!(
            "Pulled schema failed internal validation ({}):\n{ddl}",
            msgs.join("; ")
        ));
    }

    Ok(PullResult {
        ddl,
        table_count,
        column_count,
    })
}

pub fn pull_schema(opts: &PullOptions) -> Result<PullResult, String> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("Failed to start async runtime: {e}"))?;
    rt.block_on(pull_schema_async(opts))
}

/// Normalize `pg_catalog.format_type()` output into clean Postgres SQL types
/// that `sqlm`'s schema parser accepts.
pub fn normalize_pg_format_type(raw: &str) -> String {
    let mut s = raw.trim().to_string();

    // Peel off trailing array brackets so we can normalize the element type
    let mut array_suffix = String::new();
    while s.ends_with("[]") {
        s.truncate(s.len() - 2);
        array_suffix.push_str("[]");
    }

    let lower = s.to_ascii_lowercase();
    let normalized = if lower.starts_with("timestamp") && lower.ends_with("with time zone") {
        "timestamptz".to_string()
    } else if lower.starts_with("timestamp") && lower.ends_with("without time zone") {
        "timestamp".to_string()
    } else if lower.starts_with("time") && lower.ends_with("with time zone") {
        "timetz".to_string()
    } else if lower.starts_with("time") && lower.ends_with("without time zone") {
        "time".to_string()
    } else if lower == "character varying" {
        "text".to_string()
    } else if let Some(rest) = lower.strip_prefix("character varying") {
        format!("varchar{}", rest.trim())
    } else if let Some(rest) = lower.strip_prefix("character(") {
        format!("char({rest}")
    } else if lower == "character" {
        "char".to_string()
    } else if lower.starts_with("interval") {
        "interval".to_string()
    } else if lower == "user-defined" || s.contains('.') {
        // Schema-qualified custom types / enums (e.g. public.user_role)
        s.rsplit('.').next().unwrap_or(&s).trim_matches('"').to_string()
    } else {
        s
    };

    format!("{normalized}{array_suffix}")
}

fn quote_ident_if_needed(name: &str) -> String {
    let is_simple = !name.is_empty()
        && name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let is_keyword = SyntaxKind::from_keyword(name).is_some();
    if is_simple && !is_keyword {
        name.to_string()
    } else {
        format!("\"{}\"", name.replace('"', "\"\""))
    }
}

pub fn render_schema_ddl(tables: &[PulledTable]) -> String {
    let mut out = String::new();
    out.push_str("-- Generated by `sqlm schema pull` — do not edit by hand.\n");
    out.push_str("-- Re-run `sqlm schema pull` after database migrations.\n");

    let multi_schema = tables.iter().any(|t| t.schema != "public");

    for table in tables {
        out.push('\n');
        if table.relkind == "v" {
            out.push_str("-- view\n");
        } else if table.relkind == "m" {
            out.push_str("-- materialized view\n");
        }
        let table_ident = if multi_schema && table.schema != "public" {
            format!(
                "{}_{}",
                table.schema,
                table.name
            )
        } else {
            table.name.clone()
        };
        out.push_str(&format!(
            "create table {} (\n",
            quote_ident_if_needed(&table_ident)
        ));

        let pk_cols: Vec<&str> = table
            .columns
            .iter()
            .filter(|c| c.is_pk)
            .map(|c| c.name.as_str())
            .collect();
        let single_pk = pk_cols.len() == 1;

        let mut lines: Vec<String> = Vec::new();
        for col in &table.columns {
            let mut line = format!(
                "    {} {}",
                quote_ident_if_needed(&col.name),
                col.data_type
            );
            if single_pk && col.is_pk {
                line.push_str(" primary key");
            } else if col.not_null {
                line.push_str(" not null");
            }
            lines.push(line);
        }

        if pk_cols.len() > 1 {
            let pk_list = pk_cols
                .iter()
                .map(|c| quote_ident_if_needed(c))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("    primary key ({pk_list})"));
        }

        out.push_str(&lines.join(",\n"));
        out.push_str("\n);\n");
    }

    out
}
