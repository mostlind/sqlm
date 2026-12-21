use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use crate::ast::{Module, lower_module};
use crate::dialect::ExternDecl;
use crate::parser::parse_sqlm;

/// A tagged Postgres `pg` package snapshot embedded in the `sqlm` binary as an
/// offline default. Projects select one via `dialect_version` in `sqlm.toml`
/// (defaulting to the newest bundled major version) or override it by adding
/// `pg` to `[dependencies]`.
#[derive(Debug, Clone, Copy)]
pub struct BundledPgSnapshot {
    pub major: u32,
    pub version: &'static str,
    pub safe_source: &'static str,
    pub unsafe_source: &'static str,
}

/// Embedded snapshots sorted from oldest to newest major version.
pub const BUNDLED_PG_SNAPSHOTS: &[BundledPgSnapshot] = &[
    BundledPgSnapshot {
        major: 14,
        version: "14.0.0",
        safe_source: include_str!("../pg-snapshots/14/pg.sqlm"),
        unsafe_source: include_str!("../pg-snapshots/14/unsafe.sqlm"),
    },
    BundledPgSnapshot {
        major: 15,
        version: "15.0.0",
        safe_source: include_str!("../pg-snapshots/15/pg.sqlm"),
        unsafe_source: include_str!("../pg-snapshots/15/unsafe.sqlm"),
    },
    BundledPgSnapshot {
        major: 16,
        version: "16.0.0",
        safe_source: include_str!("../pg-snapshots/16/pg.sqlm"),
        unsafe_source: include_str!("../pg-snapshots/16/unsafe.sqlm"),
    },
    BundledPgSnapshot {
        major: 17,
        version: "17.0.0",
        safe_source: include_str!("../pg-snapshots/17/pg.sqlm"),
        unsafe_source: include_str!("../pg-snapshots/17/unsafe.sqlm"),
    },
    BundledPgSnapshot {
        major: 18,
        version: "18.0.0",
        safe_source: include_str!("../pg-snapshots/18/pg.sqlm"),
        unsafe_source: include_str!("../pg-snapshots/18/unsafe.sqlm"),
    },
    BundledPgSnapshot {
        major: 19,
        version: "19.0.0",
        safe_source: include_str!("../pg-snapshots/19/pg.sqlm"),
        unsafe_source: include_str!("../pg-snapshots/19/unsafe.sqlm"),
    },
];

/// In-memory parsed form of a bundled `pg` snapshot, cached once per process via
/// `OnceLock` so neither the CLI nor the LSP ever re-parses the ~4,500-line stubs.
#[derive(Debug)]
pub struct ParsedPgSnapshot {
    pub major: u32,
    pub version: &'static str,
    pub safe_path: PathBuf,
    pub unsafe_path: PathBuf,
    pub safe_module: Module,
    pub unsafe_module: Module,
    pub safe_by_name: HashMap<String, Vec<ExternDecl>>,
    pub unsafe_by_name: HashMap<String, Vec<ExternDecl>>,
}

static PARSED_CACHE: [OnceLock<ParsedPgSnapshot>; BUNDLED_PG_SNAPSHOTS.len()] =
    [const { OnceLock::new() }; BUNDLED_PG_SNAPSHOTS.len()];

pub fn bundled_pg_versions() -> Vec<u32> {
    BUNDLED_PG_SNAPSHOTS.iter().map(|s| s.major).collect()
}

pub fn parse_major_version(raw: &str) -> Option<u32> {
    let trimmed = raw.trim().trim_start_matches('v');
    let first = trimmed.split('.').next()?;
    first.parse::<u32>().ok()
}

pub fn default_bundled_pg() -> &'static ParsedPgSnapshot {
    let idx = BUNDLED_PG_SNAPSHOTS.len() - 1;
    load_snapshot_at(idx)
}

pub fn select_bundled_pg(dialect_version: Option<&str>) -> Result<&'static ParsedPgSnapshot, String> {
    let Some(raw) = dialect_version else {
        return Ok(default_bundled_pg());
    };
    let Some(major) = parse_major_version(raw) else {
        return Err(format!(
            "Invalid dialect_version '{raw}' (expected a Postgres major version such as '14' or '16')"
        ));
    };
    if let Some(idx) = BUNDLED_PG_SNAPSHOTS.iter().position(|s| s.major == major) {
        return Ok(load_snapshot_at(idx));
    }
    let available: Vec<String> = BUNDLED_PG_SNAPSHOTS
        .iter()
        .map(|s| s.major.to_string())
        .collect();
    Err(format!(
        "Bundled pg snapshot for Postgres {major} is not available in this sqlm binary (bundled: {}); override 'pg' in [dependencies] to use a different version",
        available.join(", ")
    ))
}

fn load_snapshot_at(idx: usize) -> &'static ParsedPgSnapshot {
    PARSED_CACHE[idx].get_or_init(|| {
        let snap = &BUNDLED_PG_SNAPSHOTS[idx];
        let safe_path = PathBuf::from(format!("<bundled:pg/{}/pg.sqlm>", snap.major));
        let unsafe_path = PathBuf::from(format!("<bundled:pg/{}/unsafe.sqlm>", snap.major));

        let safe_parsed = parse_sqlm(snap.safe_source);
        debug_assert!(
            safe_parsed.errors.is_empty(),
            "bundled pg/{}/pg.sqlm had parse errors: {:?}",
            snap.major,
            safe_parsed.errors
        );
        let (safe_module, safe_lower_errs) = lower_module(
            &safe_parsed.syntax,
            safe_path.clone(),
            snap.safe_source.to_string(),
        );
        debug_assert!(
            safe_lower_errs.is_empty(),
            "bundled pg/{}/pg.sqlm had lowering errors: {:?}",
            snap.major,
            safe_lower_errs
        );

        let unsafe_parsed = parse_sqlm(snap.unsafe_source);
        debug_assert!(
            unsafe_parsed.errors.is_empty(),
            "bundled pg/{}/unsafe.sqlm had parse errors: {:?}",
            snap.major,
            unsafe_parsed.errors
        );
        let (unsafe_module, unsafe_lower_errs) = lower_module(
            &unsafe_parsed.syntax,
            unsafe_path.clone(),
            snap.unsafe_source.to_string(),
        );
        debug_assert!(
            unsafe_lower_errs.is_empty(),
            "bundled pg/{}/unsafe.sqlm had lowering errors: {:?}",
            snap.major,
            unsafe_lower_errs
        );

        let mut safe_by_name: HashMap<String, Vec<ExternDecl>> = HashMap::new();
        for ext in &safe_module.externs {
            safe_by_name
                .entry(ext.name.clone())
                .or_default()
                .push(ext.clone());
        }

        let mut unsafe_by_name: HashMap<String, Vec<ExternDecl>> = HashMap::new();
        for ext in &unsafe_module.externs {
            unsafe_by_name
                .entry(ext.name.clone())
                .or_default()
                .push(ext.clone());
        }

        ParsedPgSnapshot {
            major: snap.major,
            version: snap.version,
            safe_path,
            unsafe_path,
            safe_module,
            unsafe_module,
            safe_by_name,
            unsafe_by_name,
        }
    })
}
