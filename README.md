# sqlm

A small superset of Postgres SQL that adds parameterized functions, file-based modules, static type & nullability checking against `schema.sql`, typed Python/TypeScript codegen, and an LSP language server — compiling down to plain, readable Postgres SQL.

## Why sqlm?

- **Plain SQL output.** A DBA can read and debug compiled queries without knowing `sqlm` exists.
- **Stay close to SQL.** Keep `select`, `from`, and `with` — no pipe syntax. Only a few additions: `from '...' import ...;`, `fn` / `export fn`, `query`, `mut`, `$params`, optional `from`-first ordering, and bare calls in `with`.
- **The schema is the type system.** `schema.sql` DDL is the single source of truth for types and nullability (`!` vs `?`).
- **Explicit performance semantics.** Calls are inlined as subqueries; repeated identical calls (with non-volatile args) are lifted into `WITH ... AS NOT MATERIALIZED` CTEs. Materialization is always explicit via `WITH x AS MATERIALIZED ...` (and preserved by the lift rule).

## Quick example

`schema.sql`:

```sql
create table users (
  id bigint primary key,
  email text not null,
  plan text not null,
  last_seen_at timestamptz not null,
  deleted_at timestamptz
);

create table orders (
  id bigint primary key,
  user_id bigint not null references users,
  status text not null,
  total numeric not null,
  placed_at timestamptz not null
);
```

`lib/orders.sqlm`:

```sql
-- Paid orders placed in the half-open window `[$start, $stop)`.
export fn paid_orders($start date, $stop date) as (
  from orders
  where status = 'paid'
    and placed_at >= $start
    and placed_at < $stop
  select id, user_id, total
);

-- Total paid spend and order count per user in `[$start, $stop)`.
export fn spend_by_user($start date, $stop date) as (
  from paid_orders($start, $stop) o
  group by o.user_id
  select o.user_id,
         sum(o.total) as spend,
         count(*) as order_count
);
```

`reports/top_pro_customers.sqlm`:

```sql
from '../lib/users.sqlm' import active_users;
from '../lib/orders.sqlm' import spend_by_user;

-- Top 20 recently active `pro` customers by November spend.
query top_pro_customers() as (
  from spend_by_user('2026-11-01', '2026-12-01') s
  join active_users(now() - interval '30 days') u
    on u.id = s.user_id
  where u.plan = 'pro'
  select u.email, s.spend, s.order_count
  order by s.spend desc
  limit 20
);
```

Inferred signature:

```
top_pro_customers() → {email text!, spend numeric!, order_count bigint!}
```

Compiled SQL (`sqlm build`):

```sql
SELECT u.email, s.spend, s.order_count
FROM (
  SELECT o.user_id, sum(o.total) AS spend, count(*) AS order_count
  FROM (
    SELECT id, user_id, total
    FROM orders
    WHERE status = 'paid' AND placed_at >= DATE '2026-11-01' AND placed_at < DATE '2026-12-01'
  ) AS o
  GROUP BY o.user_id
) AS s
JOIN (
  SELECT id, email, plan
  FROM users
  WHERE deleted_at IS NULL AND last_seen_at >= now() - INTERVAL '30 days'
) AS u ON u.id = s.user_id
WHERE u.plan = 'pro'
ORDER BY s.spend DESC
LIMIT 20;
```

## Language overview

- **Modules & imports:** Every `.sqlm` file is a module. Import exported functions with `from './lib/orders.sqlm' import spend_by_user;` (supports `as` aliases). Import cycles are a compile error.
- **Three definition kinds:**
  - `fn` / `export fn` — read-only reusable building blocks, callable in `from`, `join`, or `with`. Inlined into callers; do not generate code on their own.
  - `query` — read-only top-level entry point emitted by `sqlm build` and `sqlm gen`.
  - `mut` — data-modifying top-level entry point (`insert`, `update`, `delete`, with optional `returning` and data-modifying CTEs). Can call any read-only `fn`.
- **Parameters:** Declared with `$` sigil, non-null by default (`$since timestamptz`), opt into nullable with `?` (`$since timestamptz?`). Entry-point parameters compile to explicitly cast bind parameters (`$1::date`, `$2::numeric`).
- **From-first ordering:** Both standard (`select ... from ...`) and `from`-first (`from ... select ... where ...` or evaluation order `from ... where ... group by ... having ... select ...`) are accepted.
- **Explicit materialization:** `with s as materialized spend_by_user($start, $stop)` computes once; bare `with` defaults to `NOT MATERIALIZED`.
- **Doc comments:** Contiguous `--` line comments or `/* ... */` block comments directly above a definition attach as Markdown documentation shown in editor hover across files.

## Project config (`sqlm.toml`)

```toml
schema = "schema.sql"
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
```

With `sqlm.toml` in your project root, `sqlm check`, `sqlm build`, and `sqlm gen` run with zero arguments.

## CLI

```sh
# Type-check all .sqlm files and print inferred signatures
sqlm check [--config sqlm.toml] [--schema schema.sql] [<files...>]

# Compile all query and mut entry points to plain Postgres SQL
sqlm build [--config sqlm.toml] [--schema schema.sql] [--out-dir dist] [<files...>]

# Generate typed Python (asyncpg) and/or TypeScript (pg) functions
sqlm gen [--config sqlm.toml] [--schema schema.sql] [--lang python|typescript] [--out file] [<files...>]

# Run the LSP language server over stdio
sqlm lsp
```

## Editor support (VS Code)

The VS Code extension in [editors/vscode](editors/vscode) provides:

- TextMate syntax highlighting for `.sqlm`
- Live diagnostics (parse, resolve, type, and nullability errors)
- Hover with inferred row types, materialization info, and doc comments
- Go to definition (across `.sqlm` modules and into `schema.sql`)
- **sqlm: Show Compiled SQL** command (opens compiled SQL side-by-side)
- Context-aware completion (`alias.`, `$params`, tables/functions, keywords, file import paths, and exported function names)
- Signature help, workspace-wide find references, and rename

### Local VS Code dev setup

```sh
# 1. Build the Rust binary
cargo build

# 2. Compile the VS Code extension
cd editors/vscode && npm install && npm run compile

# 3. Symlink into VS Code extensions
ln -s "$PWD" ~/.vscode/extensions/sqlm-0.1.0
```

Set `"sqlm.serverPath": "/path/to/target/debug/sqlm"` in `.vscode/settings.json` and reload VS Code.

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
