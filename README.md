<p align="left">
  <a href="https://sqlm.somethingsomething.io">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="assets/wordmark-dark.svg" />
      <source media="(prefers-color-scheme: light)" srcset="assets/wordmark-light.svg" />
      <img alt="sqlm" src="assets/wordmark-light.svg" height="44" />
    </picture>
  </a>
</p>

**Typed, modular SQL with packages.**

Split Postgres queries into reusable, schema-checked modules and share them across projects. Compiles to plain parameterized Postgres SQL, Python (`asyncpg`), or TypeScript (`pg`).

**[Documentation → sqlm.somethingsomething.io](https://sqlm.somethingsomething.io)**

## Install

Install the prebuilt native CLI from PyPI:

```sh
uv tool install sqlm
# or: pip install sqlm
```

Editor support (syntax highlighting, live diagnostics, hover types, completions, auto-imports, go-to-definition, and compiled SQL preview) is available for **VS Code**, **Cursor**, **Antigravity IDE**, and **Open VSX** — search for **`sqlm (Modular SQL)`** or install a `.vsix` from [GitHub Releases](https://github.com/mostlind/sqlm/releases).

For AI coding agents (Antigravity, Claude Code, Codex, Cursor), install the bundled skill from [skills/sqlm/SKILL.md](skills/sqlm/SKILL.md) or point agents at [sqlm.somethingsomething.io/llms.txt](https://sqlm.somethingsomething.io/llms.txt):

```sh
npx skills add mostlind/sqlm
```

## Quick example

Define a reusable, row-polymorphic helper in `sql/filters.sqlm`:

```sql
-- Accepts any table with `deleted_at` and preserves every other column.
export fn active($rows table { deleted_at timestamp?, .. }) as (
  from $rows
  where deleted_at is null
);
```

Import and call it in `sql/users.sqlm`:

```sql
from './filters.sqlm' import active;

-- Fetch a non-deleted user by ID (compiler-verified <= 1 row via PRIMARY KEY).
query one get_user($id text) as (
  from active(users)
  where id = $id
  select id, email
);
```

Type-check against your Postgres schema (`sqlm schema pull` → `.sqlm/schema.sql`) and compile to plain SQL:

```sh
sqlm check
# users.sqlm: get_user($id text) → {id text!, email text?}?

sqlm build
```

```sql
-- get_user: get_user($id text) → {id text!, email text?}?
SELECT id, email
FROM (
  SELECT *
  FROM users
  WHERE deleted_at IS NULL
) AS active
WHERE id = $1::text;
```

See full runnable projects in:
- [examples/issue-tracker](examples/issue-tracker) — Python (`FastAPI` + `asyncpg`) CRUD app with `query one` / `mut one`, row-polymorphic soft-delete helpers, `ON CONFLICT` upserts, and Docker Compose
- [examples/job-queue](examples/job-queue) — TypeScript (`Express` + `pg`) Postgres job queue with `FOR UPDATE SKIP LOCKED`, `pg_notify` / `LISTEN` SSE dashboard, and Docker Compose
- [examples/journaling-app-rolling-average](examples/journaling-app-rolling-average) — window functions & git packages
- [examples/stripe-analytics-app](examples/stripe-analytics-app) — `requires table` & `[table_bindings]`

## Highlights

- **Modules & four definition kinds:**
  - `fn` / `export fn` — reusable read-only table functions callable in `from`, `join`, or `with` (inlined into callers).
  - `expr` / `export expr` — typed reusable scalar and window expressions callable in `select`, `where`, `on`, `having`, and `order by`.
  - `query` / `query one` — read-only top-level entry point emitted by `sqlm build` and `sqlm gen` (`one` verifies ≤ 1 row and infers `Row` vs `Row | None` / `Row | null`).
  - `mut` / `mut one` — data-modifying top-level entry point (`insert` with `values` / `on conflict`, `update`, `delete`, `for update skip locked`, or `pg/unsafe` / DML-CTE `select`).
- **Schema & Postgres 14–19 type checking:** Tracks nullability (`$x text` vs `$x text?`), row-polymorphic table parameters (`table { deleted_at timestamp?, .. }`), schema-qualified tables (`billing.charges`), `CREATE DOMAIN`, explicit `MATERIALIZED` CTEs, and bundled Postgres 14–19 `pg_catalog` overloads — with explicit `from 'pg/unsafe' import ...` opt-in for side-effecting built-ins and custom `extern` declarations.
- **Git & local packages:** Share modules with `sqlm add`, `sync`, `update`, `remove`, and `tree`, pinned to commits and SHA-256 content hashes in `sqlm.lock`. Library authors can declare abstract `requires table` contracts bound by consumers under `[table_bindings]`.
- **Plain SQL + typed codegen:** Compiles to standard parameterized Postgres SQL (`$1::text`), plus optional Python (`asyncpg`) and TypeScript (`pg`) modules via `sqlm gen`.
- **Native LSP & editor support:** Built-in `sqlm lsp` powering live diagnostics, hover types & doc comments, completions, auto-imports, go-to-definition, rename, and side-by-side compiled SQL preview.

## Project config (`sqlm.toml`)

Run `sqlm init` to generate a `sqlm.toml`:

```toml
schema = ".sqlm/schema.sql"
dialect = "postgres"
dialect_version = "17"
database_url_env = "DATABASE_URL"
sources = ["sql"]

[[gen]]
lang = "python"
driver = "asyncpg"
out = "sqlm-out/queries.py"

[[gen]]
lang = "typescript"
driver = "pg"
out = "sqlm-out/queries.ts"

[gen.type_overrides]
numeric = "number"

[dependencies]
sqlm-utils = { git = "https://github.com/mostlind/sqlm-utils", tag = "v0.1.0" }
```

## CLI

```sh
sqlm init                              # Create sqlm.toml (--yes --pull for scripts/CI)
sqlm schema pull                       # Introspect Postgres into .sqlm/schema.sql
sqlm check                             # Type-check all .sqlm files and print signatures
sqlm build [--out-dir dist/]           # Compile queries & mutations to plain Postgres SQL
sqlm gen                               # Generate typed Python (asyncpg) / TypeScript (pg)
sqlm add <name> [--tag <tag>]          # Add a package from sqlm-packages (latest v* tag by default)
sqlm add <git-url> [--tag <tag>]       # Add a git package directly by URL and lock it
sqlm add --path <dir>                  # Add a local path dependency
sqlm sync                              # Fetch missing git packages & verify hashes
sqlm update <name> [--tag <tag>]       # Update a git dependency to latest (or specific) tag
sqlm remove <name>                     # Remove a dependency and prune sqlm.lock
sqlm tree                              # Inspect dependencies, dialects, and required tables
sqlm lsp                               # Start the Language Server Protocol server over stdio
```

Run `sqlm <command> --help` for full flags and examples.

## Building the VS Code extension locally

```sh
# Build a platform .vsix with the release `sqlm` binary bundled (writes dist/sqlm-<target>.vsix)
./scripts/package-vsix.sh

# Build and install directly into Antigravity IDE / VS Code / Cursor
./scripts/package-vsix.sh --install antigravity

# Or build a universal .vsix without bundling the binary (uses `sqlm` from PATH)
./scripts/package-vsix.sh --universal
```

## Repository layout

- `crates/sqlm/` — Production Rust compiler: lossless `rowan` parser, resolver, package manager, type/nullability checker, bundled Postgres 14–19 catalogs, SQL compiler, codegen, CLI, and `tower-lsp-server` LSP.
- `editors/vscode/` — VS Code / Open VSX extension (`vscode-languageclient` + TextMate grammars).
- `packages/sqlm-pg/` — Postgres `pg_catalog` snapshot generator and overrides (`pg` & `pg/unsafe`).
- `packages/sqlm-utils/` — Starter utility package (`exclude_soft_deleted`, `latest_per_key`, `dedupe`, `date_spine`, `rolling_avg`).
- `packages/pypi/` & `packages/npm/sqlm/` — Packaging configs for PyPI wheels (`maturin`) and npm.
- `examples/` — Runnable example apps and libraries (`issue-tracker`, `job-queue`, `journaling-app-rolling-average`, `sqlm-stripe`, `stripe-analytics-app`).
- `website/` — Astro Starlight documentation site ([sqlm.somethingsomething.io](https://sqlm.somethingsomething.io)).
- `assets/` — Brand logos, wordmarks, and favicon.

## Development & testing

```sh
# Rust core, compiler, codegen, packages, LSP, and live Postgres oracle tests
cargo test

# Docs site dev server
cd website && npm install && npm run dev
```
