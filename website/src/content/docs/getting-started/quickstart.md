---
title: Quickstart
description: Set up a sqlm project, pull your Postgres schema, and compile your first modular queries.
---

This guide walks through creating a `sqlm` project, writing two small `.sqlm` modules, type-checking them against Postgres, and compiling them to plain SQL and typed code.

## 1. Initialize your project

Run `sqlm init` in your repository root:

```sh
sqlm init
```

This creates `sqlm.toml`, a starter `.sqlm/schema.sql`, and an `example.sqlm` file (pass `--yes --pull` to accept defaults and pull your live Postgres schema immediately):

```toml title="sqlm.toml"
schema = ".sqlm/schema.sql"
dialect = "postgres"
database_url_env = "DATABASE_URL"
sources = ["."]
```

## 2. Snapshot your Postgres schema

Pull your current table, column, and domain definitions from a running Postgres database into `.sqlm/schema.sql`:

```sh
sqlm schema pull
```

`sqlm` reads `DATABASE_URL` from your environment or `.env` file (or pass `--database-url` / `--pg-schema`). You can also edit `.sqlm/schema.sql` directly if you want to try `sqlm` without a live database:

```sql title=".sqlm/schema.sql"
create table users (
  id text primary key,
  email text,
  created_at timestamptz not null,
  deleted_at timestamp
);
```

## 3. Write your first two modules

Create a reusable soft-delete helper in `filters.sqlm`:

```sqlm title="filters.sqlm"
-- Accepts any table with `deleted_at` and preserves every other column.
export fn active($rows table { deleted_at timestamp?, .. }) as (
  from $rows
  where deleted_at is null
);
```

Import and use it in `users.sqlm`:

```sqlm title="users.sqlm"
from './filters.sqlm' import active;

-- Fetch a non-deleted user by ID (compiler-verified <= 1 row via PRIMARY KEY).
query one get_user($id text) as (
  from active(users)
  where id = $id
  select id, email
);
```

## 4. Type-check and build

Check all `.sqlm` modules against your schema and print inferred signatures:

```sh
sqlm check
```

```text
users.sqlm: get_user($id text) → {id text!, email text?}?
```

Compile all `query` and `mut` entry points into standalone Postgres SQL:

```sh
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

Pass `--out-dir dist/` to write one `<name>.sql` file per entry point.

## 5. Optional: generate typed client bindings

Add a `[[gen]]` target to `sqlm.toml` for Python (`asyncpg`) or TypeScript (`pg`):

```toml title="sqlm.toml"
[[gen]]
lang = "python"
driver = "asyncpg"
out = "src/db/queries.py"
```

Then run:

```sh
sqlm gen
```

## Next steps

- Learn all four definition kinds in [Modules & Definitions](/language/modules-and-definitions/)
- Explore row-polymorphic tables and nullability in [Types & Tables](/language/types-and-tables/)
- Share reusable SQL across repositories with [Using Packages](/packages/using-packages/)
