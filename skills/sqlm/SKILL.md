---
name: sqlm
description: Write, type-check, and compile sqlm modular Postgres SQL (.sqlm files, sqlm.toml, .sqlm/schema.sql) and generate typed Python (asyncpg) or TypeScript (pg) bindings. Use when authoring or refactoring sqlm modules, fn/expr helpers, query/mut entry points, packages, or fixing sqlm check diagnostics.
license: MIT
---

# Writing sqlm (Modular Postgres SQL)

`sqlm` compiles typed, modular `.sqlm` files into plain parameterized Postgres SQL (`$1::type`) and optional Python (`asyncpg`) or TypeScript (`pg`) modules. It checks every query offline against `.sqlm/schema.sql` and bundled Postgres 14–19 function catalogs.

## The loop

1. Ensure `.sqlm/schema.sql` reflects the current Postgres tables (`sqlm schema pull` or edit `.sqlm/schema.sql` directly).
2. Write or edit `.sqlm` modules: put reusable `export fn` / `export expr` helpers in shared files and top-level `query` / `query one` / `mut` / `mut one` entry points in query/mutation files.
3. Run `sqlm check` after every edit. It runs offline in milliseconds, prints inferred signatures (`{...}` for many rows, `{...}!` for guaranteed 1 row, `{...}?` for 0 or 1 row), and gives exact line/column diagnostics with `did you mean?` hints.
4. Run `sqlm gen` (for Python/TypeScript targets in `sqlm.toml`) or `sqlm build` (for plain `.sql` files).
5. Verify the host app type-checks against the regenerated bindings (`py_compile` / `mypy` / `tsc --noEmit`). You are done when `sqlm check` and `sqlm gen` exit 0 and callers compile cleanly.

Never bypass `sqlm check` by embedding raw SQL strings in application code unless a feature is explicitly outside Postgres query syntax (such as persistent `LISTEN` connections).

## A whole project

`sqlm.toml` (created by `sqlm init`):

```toml
schema = ".sqlm/schema.sql"
dialect = "postgres"
dialect_version = "17"
database_url_env = "DATABASE_URL"
sources = ["sqlm"]

[[gen]]
lang = "python"
driver = "asyncpg"
out = "app/db/queries.py"
```

`.sqlm/schema.sql`:

```sql
CREATE TABLE IF NOT EXISTS users (
    id bigserial PRIMARY KEY,
    email text NOT NULL UNIQUE,
    name text NOT NULL,
    deleted_at timestamptz
);

CREATE TABLE IF NOT EXISTS posts (
    id bigserial PRIMARY KEY,
    user_id bigint NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title text NOT NULL,
    created_at timestamptz NOT NULL DEFAULT now(),
    deleted_at timestamptz
);

CREATE INDEX IF NOT EXISTS posts_user_idx ON posts (user_id) WHERE deleted_at IS NULL;
```

`sqlm/helpers.sqlm` (reusable `export fn` and `export expr`; inlined into callers, not emitted by `sqlm gen`):

```sql
-- Row-polymorphic soft-delete filter: works on any table with nullable `deleted_at`
-- and preserves every other column from the caller's table.
export fn active($rows table { deleted_at timestamptz?, .. }) as (
  from $rows
  where deleted_at is null
);

export fn post_counts() as (
  from active(posts)
  group by user_id
  select user_id, count(*) as post_count
);

export expr has_posts($count bigint?) as (
  coalesce($count, 0) > 0
);
```

`sqlm/queries.sqlm`:

```sql
from './helpers.sqlm' import active, has_posts, post_counts;

-- Compiler-verified <= 1 row via PRIMARY KEY + 1:1 LEFT JOIN on GROUP BY key.
-- Inferred as `{id bigint!, email text!, name text!, post_count bigint!, active_author boolean!}?`
query one get_user($id bigint) as (
  from active(users) u
  left join post_counts() pc on pc.user_id = u.id
  where u.id = $id
  select
    u.id,
    u.email,
    u.name,
    coalesce(pc.post_count, 0) as post_count,
    has_posts(pc.post_count) as active_author
);

-- Guaranteed 1 row via ungrouped aggregate (`{total bigint!}!`).
query one count_active_users() as (
  from active(users)
  select count(*) as total
);

-- Many rows with optional nullable search filter and trailing `select`.
query list_users($search text?, $limit integer) as (
  from active(users)
  where $search is null or name ilike '%' || $search || '%'
  order by id asc
  limit $limit
  select id, email, name
);
```

`sqlm/mutations.sqlm`:

```sql
from 'pg/unsafe' import pg_notify;

-- Guaranteed 1 row via single-row VALUES + ON CONFLICT DO UPDATE (no WHERE).
mut one upsert_user($email text, $name text) as (
  insert into users (email, name)
  values ($email, $name)
  on conflict (email) do update
  set name = excluded.name
  returning id, email, name
);

-- 0 or 1 row via PRIMARY KEY in WHERE.
mut one soft_delete_user($id bigint) as (
  update users
  set deleted_at = now()
  where id = $id and deleted_at is null
  returning id, deleted_at
);

-- `mut` may wrap a SELECT calling a `pg/unsafe` function or a data-modifying CTE.
mut one notify_users($payload text) as (
  select pg_notify('user_events', $payload) as notified
);
```

Calling the generated Python (`asyncpg`) module:

```python
from app.db import queries

# Keyword-only args after `conn`; nullable params default to `None`.
user = await queries.get_user(conn, id=42)              # GetUserRow | None
stats = await queries.count_active_users(conn)          # CountActiveUsersRow (non-null)
users = await queries.list_users(conn, limit=20)        # search omitted -> None
saved = await queries.upsert_user(conn, email="a@b.co", name="Alice")  # UpsertUserRow
```

Calling the generated TypeScript (`pg`) module:

```ts
import { getUser, countActiveUsers, listUsers, upsertUser } from './db/queries';

const user = await getUser(pool, { id: '42' });                     // GetUserRow | null
const stats = await countActiveUsers(pool);                         // CountActiveUsersRow
const users = await listUsers(pool, { search: null, limit: 20 });   // ListUsersRow[]
const saved = await upsertUser(pool, { email: 'a@b.co', name: 'Alice' }); // UpsertUserRow
```

## Quick reference

### Definition kinds

| Kind | Exportable | Role | Emitted by `build` / `gen`? |
|---|---|---|---|
| `fn` / `export fn` | Yes | Read-only table function callable in `from`, `join`, `with` | No (inlined) |
| `expr` / `export expr` | Yes | Reusable scalar / predicate / window expression | No (inlined) |
| `query` | No | Top-level read-only query (`list[Row]` / `Row[]`) | Yes |
| `query one` | No | Compiler-verified ≤ 1 row query (`Row` or `Row \| None` / `Row \| null`) | Yes |
| `mut` | No | Top-level `insert`/`update`/`delete`, DML-CTE `select`, or `pg/unsafe` `select` | Yes |
| `mut one` | No | Compiler-verified ≤ 1 row mutation with `returning` | Yes |

### Cardinality proof rules (`query one` / `mut one`)

| Inferred | Return type | Proven when |
|---|---|---|
| **One** (`{...}!`) | `Row` | Ungrouped aggregate without `having`; scalar `select` without `from`/`where`; single-row `insert ... values (...) returning` (including `on conflict do update` without `where`); `insert ... from <One-CTE> select ... returning` |
| **Optional** (`{...}?`) | `Row \| None` / `Row \| null` | `limit 1`; `where` equates all columns of a `PRIMARY KEY` or `UNIQUE` key (including `left join`s whose right side is unique via PK/UNIQUE/`GROUP BY`); `update`/`delete` by PK/UNIQUE with `returning`; single-row `insert ... on conflict do nothing returning`; ungrouped aggregate with `having` |
| **Error** | — | Body may return >1 row, or `mut one` has no `returning` clause |

### CLI commands

| Command | Purpose |
|---|---|
| `sqlm init [--yes] [--sources <dir>] [-l python\|typescript] [-o <file>]` | Create `sqlm.toml`, starter `.sqlm/schema.sql`, and `example.sqlm` |
| `sqlm schema pull` | Introspect `DATABASE_URL` into `.sqlm/schema.sql` (`--pg-schema` repeatable) |
| `sqlm check [<file>...]` | Offline parse, import, type, nullability, and cardinality check |
| `sqlm build [--out-dir <dir>]` | Emit compiled plain Postgres SQL |
| `sqlm gen` | Regenerate all `[[gen]]` targets from `sqlm.toml` |
| `sqlm add <name\|git-url> [--tag <tag>]` / `sqlm add --path <dir>` | Add and lock a package from `sqlm-packages`, git, or local path |
| `sqlm sync` / `sqlm update <name>` / `sqlm remove <name>` / `sqlm tree` | Manage locked package dependencies |

## SQL and `sqlc` habits that fail

- **Missing semicolons:** Every import (`from './a.sqlm' import f;`) and every definition (`query foo() as (...);`) must end with `;`.
- **Imports must come first:** All `from '...' import ...;` and `from '...' export ...;` lines must appear at the top of the file before any `fn`, `expr`, `query`, `mut`, `requires`, or `extern`.
- **Parameter syntax:** Declare parameters as `$name type` (non-null) or `$name type?` (nullable) in the definition header — never `:name`, `@name`, or `$1`. `sqlm` compiles `$name` to `$1::type` automatically.
- **No unnamed output columns:** Expressions like `count(*)`, `coalesce(...)`, or `a + b` in a top-level `select` or `returning` must have an explicit `as <alias>` (otherwise `sqlm check` rejects them so codegen never emits `?column?`). Unnamed expressions are still allowed inside `exists (...)`, scalar subqueries, and `insert ... select`.
- **Nullability is strict:** Passing a nullable column (including any column from a `left join`) to a non-null `expr` parameter `$x text` is a compile error. Either mark the parameter `$x text?` or wrap with `coalesce(...)`.
- **`mut` vs `query`:** `query` and `fn` cannot contain `insert`/`update`/`delete` or DML CTEs. `mut` rejects pure read-only `select` statements unless the query contains a data-modifying CTE or calls a function imported from `'pg/unsafe'`.
- **Side-effecting Postgres built-ins require `'pg/unsafe'`:** Safe Postgres 14–19 built-ins (`now`, `coalesce`, `count`, `string_agg`, `array_agg`, `date_trunc`, etc.) are available globally with no import. Side-effecting functions (`pg_notify`, `nextval`, `setval`, `pg_advisory_lock`, etc.) must be imported explicitly: `from 'pg/unsafe' import pg_notify;`.
- **Python `asyncpg` calls are keyword-only:** Generated Python functions with ≥ 1 parameter have signature `async def f(conn: AsyncConnection, *, a: int, b: str | None = None)`. Pass arguments by keyword (`f(conn, a=1)`), not positionally.
- **TypeScript `pg` uses camelCase and `string` for `bigint`/`numeric`:** Column/parameter names convert to camelCase (`project_id` → `projectId`), and `bigint` / `numeric` map to `string` by default unless overridden under `[gen.type_overrides]`.
- **Explicit `MATERIALIZED` on CTEs:** Bare `with c as (...)` compiles to `AS NOT MATERIALIZED` (except data-modifying CTEs, which Postgres always materializes). Write `with c as materialized (...)` only when you intentionally want a materialization fence.
- **Table params only on `fn`:** `$rows table { col type?, .. }` is valid only on `fn`, not on `query`, `mut`, or `expr`.
- **Unsupported Postgres syntax to know upfront:** The current parser does not yet support `= ANY($arr)` array membership, `ARRAY[...]` constructors/subscripts, JSONB arrow/containment operators (`->`, `->>`, `@>`), `LATERAL` joins, `CREATE TYPE ... AS ENUM`, or `GENERATED ALWAYS AS IDENTITY` in `schema.sql`. Use `text` + check constraints / `bigserial` in `schema.sql`, and avoid those operators inside `.sqlm` until added.

## Packages and `requires table`

Library packages can declare abstract tables in a `requires` module (`sqlm.toml` `[package] requires = "src/requires.sqlm"`):

```sql
requires table billing.charges {
  id text!,
  amount_cents bigint!,
  status text!
};
```

Consuming apps map those abstract names to their real schema tables in `sqlm.toml`:

```toml
[table_bindings]
"billing.charges" = "stripe_raw.charge"
```

## Where to read more

- Common `sqlm check` diagnostics and fixes: [references/errors.md](references/errors.md)
- Full documentation: https://sqlm.somethingsomething.io
- Standard utility package (`date_spine`, `exclude_soft_deleted`, `dedupe`, `rolling_avg`, `latest_per_key`): `sqlm add sqlm-utils`
