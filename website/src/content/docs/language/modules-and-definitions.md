---
title: Modules & Definitions
description: Organize SQL into .sqlm files with fn, expr, query, mut, imports, and re-exports.
---

Every `.sqlm` file is a module. Definitions are private to their file unless marked with `export`, and import cycles are a compile-time error.

## Four definition kinds

`sqlm` separates reusable building blocks from executable entry points:

| Kind | Exportable | Purpose | Emitted by `build` / `gen`? |
| :--- | :--- | :--- | :--- |
| `fn` | Yes (`export fn`) | Reusable read-only table functions callable in `from`, `join`, or `with` | No (inlined into callers) |
| `expr` | Yes (`export expr`) | Reusable scalar and window expressions callable in `select`, `where`, `on`, `having`, `order by` | No (inlined into callers) |
| `query` | No (entry point) | Top-level read-only query (`query` for many rows, `query one` for ≤ 1 row) | Yes |
| `mut` | No (entry point) | Top-level data-modifying statement (`mut` or `mut one` with `insert`, `update`, `delete`, `on conflict`, or `pg/unsafe` / DML-CTE `select`) | Yes |

### Table functions (`fn`)

`fn` defines a parameterized, read-only query fragment that produces a relation. Call it anywhere Postgres accepts a table or subquery:

```sqlm title="sql/entries.sqlm"
from './filters.sqlm' import active;

export fn entries_by_user($user_id text) as (
  from active(entries) e
  where e.user_id = $user_id
  select e.*
);
```

### Expressions (`expr`)

`expr` encapsulates scalar formulas, predicates, and window expressions so business rules live in one place:

```sqlm title="sql/analytics.sqlm"
export expr rolling_avg(
  $val double precision?,
  $order_by timestamp?,
  $interval interval
) as (
  avg($val) over (
    order by $order_by
    range between $interval preceding and current row
  )
);
```

### Queries (`query` and `query one`)

`query` is a read-only entry point compiled by `sqlm build` and `sqlm gen`:

```sqlm title="sql/reports.sqlm"
from './entries.sqlm' import entries_by_user;
from './analytics.sqlm' import rolling_avg;

query rolling_sentiment($user_id text) as (
  from entries_by_user($user_id)
  select
    created_at,
    rolling_avg(sentiment_score, created_at, '7 days') as avg_7d,
    rolling_avg(sentiment_score, created_at, '30 days') as avg_30d
  order by created_at
);
```

Add `one` (`query one` / `mut one`) to opt into **single-row cardinality**. The compiler verifies the body returns at most one row — rejecting queries that might fan out — and automatically infers whether the row is guaranteed (`!` → `Row`) or optional (`?` → `Row | None` / `Row | null`):

- **Guaranteed 1 row (`{...}!`):** ungrouped aggregates without `having` (`count(*)`, `sum(...)`), scalar `select` without `from`/`where`, single-row `insert ... values (...) returning` (including `on conflict do update` without `where`), and `insert ... from <one-cte> select ... returning`.
- **0 or 1 row (`{...}?`):** `limit 1`, `where` equating a `primary key` or `unique` column set (even with 1:1 `left join`s on `group by` or unique keys), `update`/`delete` by primary/unique key with `returning`, and `insert ... on conflict do nothing returning`.

```sqlm title="sql/users.sqlm"
from './filters.sqlm' import active;

-- Inferred as `{id bigint!, email text?}?` (0 or 1 row via PRIMARY KEY)
query one get_user($id bigint) as (
  from active(users)
  where id = $id
  select id, email
);

-- Inferred as `{total bigint!}!` (guaranteed 1 row via ungrouped aggregate)
query one active_user_count() as (
  from active(users)
  select count(*) as total
);
```

### Mutations (`mut` and `mut one`)

`mut` defines top-level `insert` (with `values` or `select`, optional `on conflict ... do nothing | do update set ...`), `update`, `delete`, or a `select` that calls a `pg/unsafe` built-in (such as `pg_notify`) or contains a data-modifying CTE. Row locking clauses (`for update [skip locked | nowait]`, `for share`) are supported inside mutations and queries alike.

```sqlm title="sql/users.sqlm"
-- Upsert with type-checked `excluded.*` row scope (guaranteed 1 row)
mut one upsert_label($project_id bigint, $name text, $color text) as (
  insert into labels (project_id, name, color)
  values ($project_id, $name, $color)
  on conflict (project_id, name) do update
  set color = excluded.color
  returning id, project_id, name, color
);

-- Soft-delete by primary key (0 or 1 row)
mut one soft_delete_user($id text) as (
  update users
  set deleted_at = now()
  where id = $id and deleted_at is null
  returning id, deleted_at
);
```

## Imports and re-exports

Import definitions from relative `.sqlm` files or installed packages:

```sqlm
from './filters.sqlm' import active;
from './analytics.sqlm' import rolling_avg as moving_avg;
from 'sqlm-utils' import exclude_soft_deleted, date_spine;
```

An entrypoint module (such as a package's `src/lib.sqlm`) can re-export symbols from internal files so callers can import everything from one place:

```sqlm title="src/lib.sqlm"
from './filters.sqlm' export exclude_soft_deleted;
from './dates.sqlm' export date_spine;
```

## Doc comments

Contiguous `--` line comments or `/* ... */` block comments immediately above a definition attach as Markdown documentation. They appear on hover in the editor across files and are preserved as docstrings / JSDoc in `sqlm gen` output.
