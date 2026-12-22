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
| `query` | No (entry point) | Top-level read-only query | Yes |
| `mut` | No (entry point) | Top-level data-modifying statement (`insert`, `update`, `delete`, optional `returning`) | Yes |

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

### Queries (`query`)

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

### Mutations (`mut`)

`mut` defines top-level `insert`, `update`, or `delete` statements (including data-modifying CTEs and `returning`). Mutations can call any read-only `fn` or `expr`, while `fn` and `query` remain strictly read-only:

```sqlm title="sql/users.sqlm"
mut soft_delete_user($id text) as (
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
