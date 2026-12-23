---
title: CLI & sqlm.toml Reference
description: Complete reference of all sqlm CLI commands, flags, and sqlm.toml configuration keys.
---

When run inside a directory containing `sqlm.toml` (or any subdirectory), `sqlm` auto-discovers your config so most commands work with zero arguments.

## CLI Commands

| Command | Description |
| :--- | :--- |
| `sqlm init` | Initialize `sqlm.toml`, starter `.sqlm/schema.sql`, and `example.sqlm` in the current directory (interactive by default; pass `--yes --pull` for scripts/CI) |
| `sqlm schema pull` | Introspect Postgres via `pg_catalog` and write DDL to `.sqlm/schema.sql` |
| `sqlm check [<file>...]` | Parse, resolve imports, and type/nullability-check `.sqlm` files; prints inferred signatures |
| `sqlm build [<file>...]` | Compile `query` and `mut` entry points into plain Postgres SQL (`--out-dir <dir>` writes one `.sql` per entry point) |
| `sqlm gen [<file>...]` | Generate typed Python (`asyncpg`) or TypeScript (`pg`) modules |
| `sqlm add <name> [--tag <tag>]` | Resolve `<name>` from [sqlm-packages](https://github.com/mostlind/sqlm-packages) (override with `--registry` / `SQLM_REGISTRY_URL`), pick the requested or latest `v*` tag, and lock it |
| `sqlm add <url> [--tag <tag>]` | Add a git dependency directly by URL, fetch it, and update `sqlm.lock` |
| `sqlm add --path <dir>` | Add a local path dependency to `sqlm.toml` |
| `sqlm remove <name>` | Remove a dependency from `sqlm.toml` and prune unused entries from `sqlm.lock` |
| `sqlm update <name> [--tag <tag>]` | Update a git dependency to the latest (or specified) `v*` tag and relock `sqlm.lock` |
| `sqlm sync` | Fetch missing git dependencies into the local cache and verify SHA-256 hashes against `sqlm.lock` |
| `sqlm tree` | Display the dependency graph, versions, dialects, and required tables |
| `sqlm lsp` | Start the Language Server Protocol server over stdio |

Run `sqlm <command> --help` for full flags on any subcommand.

### Common flags

- `-c, --config <sqlm.toml>` — explicit path to `sqlm.toml` (overrides auto-discovery)
- `-s, --schema <path>` — override the schema file path for `check`, `build`, `gen`, or `tree`
- `-u, --database-url <url>` / `-e, --env <VAR>` — Postgres connection URL or env var for `schema pull`
- `--pg-schema <name>` — Postgres schema to introspect in `schema pull` (repeatable; defaults to `public`)
- `-o, --out <file>` / `-o, --out-dir <dir>` — output path for `schema pull`, `gen`, or `build`
- `-l, --lang <python|typescript>` & `-d, --driver <asyncpg|pg>` — override `[[gen]]` targets
- `--type-override <pg=target>` — override a Postgres type mapping in `sqlm gen` (repeatable)

---

## `sqlm.toml` Reference

### Application project

```toml title="sqlm.toml"
# Path to your Postgres DDL snapshot (default: .sqlm/schema.sql)
schema = ".sqlm/schema.sql"

# SQL dialect and optional major version (bundled Postgres catalogs: 14–19; default: 19)
dialect = "postgres"
dialect_version = "17"

# Language edition (default: "2026")
edition = "2026"

# Environment variable read by `sqlm schema pull` (default: DATABASE_URL)
database_url_env = "DATABASE_URL"

# Directories or files containing .sqlm source modules (default from `sqlm init`: ["."])
sources = ["."]

# Optional default output directory for `sqlm build`
out_dir = "dist/sql"

# Optional typed codegen targets (repeatable)
[[gen]]
lang = "python"
driver = "asyncpg"
out = "src/db/queries.py"

[[gen]]
lang = "typescript"
driver = "pg"
out = "src/db/queries.ts"

[gen.type_overrides]
numeric = "number"

# Dependencies (git tags or local paths)
[dependencies]
sqlm-utils = { git = "https://github.com/mostlind/sqlm-utils", tag = "v0.1.0" }
sqlm-stripe = { path = "../sqlm-stripe" }

# Map abstract `requires table` names from packages to your schema tables
[table_bindings]
"stripe.charges" = "fivetran_stripe.charge"
"stripe.customers" = "fivetran_stripe.customer"
```

### Reusable package

```toml title="sqlm.toml"
[package]
name = "sqlm-stripe"
version = "0.1.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
requires = "src/requires.sqlm"

[package.min_versions]
postgres = "15"

[package.exports]
"." = "src/lib.sqlm"
"revenue" = "src/revenue.sqlm"
```
