# sqlm

SQL with modules and typed functions

## Quick example

Build complex queries out of small, reusable modules — type-checked against your schema and compiled to plain Postgres SQL. (Full runnable project in [examples/journaling-app-rolling-average](examples/journaling-app-rolling-average).)

Pull your schema snapshot once with `sqlm schema pull` (into `.sqlm/schema.sql`):

```sql
create table users (
  id text primary key,
  username text,
  email text,
  timezone text,
  created_at timestamp,
  deleted_at timestamp
);

create table entries (
  id text primary key,
  title text,
  created_at timestamp,
  user_id text,
  summary text,
  sentiment_score double precision,
  deleted_at timestamp
);
```

Start with a reusable, row-polymorphic soft-delete filter in `sqlm/filters.sqlm` (with implicit `select *`):

```sql
-- Accepts any table or fn with `deleted_at timestamp?` and preserves all of its other columns.
export fn exclude_soft_deleted($rows table { deleted_at timestamp?, .. }) as (
  from $rows
  where deleted_at is null
);
```

Reuse it across tables in `sqlm/user.sqlm` and `sqlm/entries.sqlm`:

```sql
-- sqlm/user.sqlm
from './filters.sqlm' import exclude_soft_deleted;

-- Fetch a non-deleted user by ID.
export fn get_user($id text) as (
  from exclude_soft_deleted(users) u
  where u.id = $id
);
```

```sql
-- sqlm/entries.sqlm
from './filters.sqlm' import exclude_soft_deleted;
from './user.sqlm' import get_user;

-- All non-deleted journal entries belonging to an active user.
export fn entries_by_user($id text) as (
  from get_user($id) u
  join exclude_soft_deleted(entries) e
    on u.id = e.user_id
  select e.*
);
```

Define a reusable window expression in `sqlm/analytics.sqlm`:

```sql
-- Rolling average of $val over a time-based window ordered by $order_by.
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
```

Combine them in `sqlm/reports.sqlm` to compute 7-, 30-, and 90-day rolling averages:

```sql
from './entries.sqlm' import entries_by_user;
from './analytics.sqlm' import rolling_avg;

-- 7-day, 30-day, and 90-day rolling sentiment averages for a user.
query rolling_average_sentiment($user_id text) as (
  from entries_by_user($user_id)
  select
    created_at,
    rolling_avg(sentiment_score, created_at, '7 days') as rolling_7d_avg,
    rolling_avg(sentiment_score, created_at, '30 days') as rolling_30d_avg,
    rolling_avg(sentiment_score, created_at, '90 days') as rolling_90d_avg
  order by created_at
);
```

Inferred signature (`sqlm check`):

```
rolling_average_sentiment($user_id text) → {created_at timestamp?, rolling_7d_avg double precision?, rolling_30d_avg double precision?, rolling_90d_avg double precision?}
```

Compiled SQL (`sqlm build`):

```sql
SELECT created_at,
       AVG(sentiment_score) OVER (ORDER BY created_at RANGE BETWEEN INTERVAL '7 days' PRECEDING AND CURRENT ROW) AS rolling_7d_avg,
       AVG(sentiment_score) OVER (ORDER BY created_at RANGE BETWEEN INTERVAL '30 days' PRECEDING AND CURRENT ROW) AS rolling_30d_avg,
       AVG(sentiment_score) OVER (ORDER BY created_at RANGE BETWEEN INTERVAL '90 days' PRECEDING AND CURRENT ROW) AS rolling_90d_avg
FROM (
  SELECT e.*
  FROM (
    SELECT *
    FROM (
      SELECT *
      FROM users
      WHERE deleted_at IS NULL
    ) AS u
    WHERE u.id = $1::text
  ) AS u
  JOIN (
    SELECT *
    FROM entries
    WHERE deleted_at IS NULL
  ) AS e ON u.id = e.user_id
) AS entries_by_user
ORDER BY created_at;
```

## Language overview

- **Modules & imports:** Every `.sqlm` file is a module. Import exported functions and expressions with `from './entries.sqlm' import entries_by_user;` (supports `as` aliases). Import cycles are a compile error.
- **Four definition kinds:**
  - `fn` / `export fn` — read-only reusable table functions, callable in `from`, `join`, or `with`. Inlined into callers; do not generate code on their own.
  - `expr` / `export expr` — reusable scalar and window expressions, callable in `select`, `where`, `on`, `having`, and `order by`.
  - `query` — read-only top-level entry point emitted by `sqlm build` and `sqlm gen`.
  - `mut` — data-modifying top-level entry point (`insert`, `update`, `delete`, with optional `returning` and data-modifying CTEs). Can call any read-only `fn` or `expr`.
- **Parameters & row-polymorphic tables:** Scalar parameters use `$` and are non-null by default (`$since timestamptz`), opting into nullable with `?` (`$val double precision?`). Functions can also accept structural table parameters (`$rows table { deleted bool!, .. }`) that type-check required columns and preserve all remaining columns at each call site. Entry-point parameters compile to explicitly cast bind parameters (`$1::text`, `$2::interval`).
- **From-first ordering & implicit `select *`:** Both standard (`select ... from ...`) and `from`-first (`from ... where ... select ...` or `from ... select ... where ...`) are accepted; omitting `select` in a `from`-first query implies `select *`.
- **Explicit materialization:** `with s as materialized spend_by_user($start, $stop)` computes once; bare `with` defaults to `NOT MATERIALIZED`.
- **Doc comments:** Contiguous `--` line comments or `/* ... */` block comments directly above a definition attach as Markdown documentation shown in editor hover across files.

## Project config (`sqlm.toml`)

Run `sqlm init` to generate a `sqlm.toml` interactively:

```toml
schema = ".sqlm/schema.sql"
dialect = "postgres"
database_url_env = "DATABASE_URL"
sources = ["sqlm"]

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
```

With `sqlm.toml` in your project root, `sqlm schema pull`, `sqlm check`, `sqlm build`, and `sqlm gen` run with zero arguments.

## CLI

```sh
# Initialize a new sqlm.toml (interactive; pass --yes --pull for CI/scripts)
sqlm init

# Introspect a running Postgres DB (via DATABASE_URL or .env) into .sqlm/schema.sql
sqlm schema pull

# Type-check all .sqlm files and print inferred signatures
sqlm check

# Compile all query and mut entry points to plain Postgres SQL
sqlm build

# Generate typed Python (asyncpg) and/or TypeScript (pg) functions
sqlm gen

# Run the LSP language server over stdio
sqlm lsp
```

Run `sqlm <command> --help` for detailed flags and examples.

## Editor support (VS Code, Antigravity IDE, Cursor, Open VSX)

The extension in [editors/vscode](editors/vscode) works in VS Code, Antigravity IDE, Cursor, Windsurf, VSCodium, and any other VS Code-compatible editor. It provides:

- TextMate syntax highlighting for `.sqlm`
- Live diagnostics (parse, resolve, type, and nullability errors)
- Hover with inferred row types, materialization info, and doc comments
- Go to definition (across `.sqlm` modules and into `schema.sql`)
- **sqlm: Show Compiled SQL** command (opens compiled SQL side-by-side)
- Context-aware completion (`alias.`, `$params`, tables/functions, keywords, file import paths, and exported function names)
- Signature help, workspace-wide find references, and rename

### Installing from a release `.vsix` or Open VSX

Each tagged release (`v*`) publishes platform-specific `.vsix` packages (with the `sqlm` binary bundled) to GitHub Releases, the VS Code Marketplace, and Open VSX (when `OVSX_PAT` is configured), plus a universal `sqlm.vsix` fallback on GitHub Releases.

To install a downloaded `.vsix` manually in **Antigravity IDE**, **VS Code**, or **Cursor**:

1. Open the Extensions view (`Cmd+Shift+X` / `Ctrl+Shift+X`).
2. Click the **`...`** menu in the top-right corner and choose **Install from VSIX...**.
3. Select the `.vsix` file (for example `sqlm-darwin-arm64.vsix` on Apple Silicon macOS).

Or install from the command line:

```sh
antigravity --install-extension sqlm-darwin-arm64.vsix
# or: code --install-extension sqlm-darwin-arm64.vsix
```

### Building a `.vsix` locally

```sh
# Build a platform .vsix with the release `sqlm` binary bundled (writes dist/sqlm-<target>.vsix)
./scripts/package-vsix.sh

# Build and install directly into Antigravity IDE / VS Code / Cursor
./scripts/package-vsix.sh --install antigravity

# Or build a universal .vsix without bundling the binary (syntax highlighting + `sqlm` from PATH)
./scripts/package-vsix.sh --universal
```

### Local VS Code dev setup

```sh
# 1. Build the Rust binary
cargo build

# 2. Compile the VS Code extension
cd editors/vscode && npm install && npm run compile

# 3. Symlink into VS Code extensions
ln -s "$PWD" ~/.vscode/extensions/sqlm-0.1.0
```

Set `"sqlm.serverPath": "/path/to/target/debug/sqlm"` in `.vscode/settings.json` and reload the editor.

## Repository layout

- `crates/sqlm/` — Production Rust core: lossless `rowan` parser, resolver, type/nullability checker, compiler, codegen, `sqlm.toml` config, CLI, and `tower-lsp-server` LSP.
- `editors/vscode/` — VS Code extension (`vscode-languageclient` + TextMate grammar).
- `packages/npm/sqlm/` — npm binary wrapper package (`@sqlm/*` optional dependencies).
- `packages/pypi/` — `maturin` PyPI binary wheel config.
- `src/sqlm/` & `tests/` — Phase 0–1 Python + `sqlglot` reference prototype and shared `.sqlm` fixtures.
- [Modular SQL Language and Tooling Spec.md](Modular%20SQL%20Language%20and%20Tooling%20Spec.md) — Full language & tooling design spec.

## Development & testing

```sh
# Rust core, compiler, codegen, config, and LSP tests
cargo test

# Python prototype tests
uv sync
uv run pytest
```
