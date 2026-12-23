---
title: Types & Tables
description: Parameter nullability, row-polymorphic table parameters, from-first queries, schema-qualified tables, domains, and CTE materialization.
---

`sqlm` tracks Postgres types and nullability through every table, join, expression, and function call using your `.sqlm/schema.sql` snapshot.

## Parameter types and nullability

Parameters start with `$` and are **non-null by default**. Append `?` to make a parameter nullable (or `!` to mark non-null explicitly):

```sqlm
-- $id is non-null text; $cursor is nullable timestamptz
export fn page_after(
  $rows table { created_at timestamptz, .. },
  $cursor timestamptz?,
  $limit int
) as (
  from $rows
  where $cursor is null or created_at < $cursor
  order by created_at desc
  limit $limit
);
```

In compiled Postgres SQL, entry-point parameters become explicitly cast bind parameters (`$1::text`, `$2::timestamptz`, `$3::int4`).

Nullability is also propagated through expressions and joins:
- Columns marked `NOT NULL` in `schema.sql` are non-null unless introduced via a `LEFT JOIN`, `RIGHT JOIN`, or `FULL JOIN`.
- `COALESCE(nullable_col, 'fallback')` narrows back to non-null.
- `WHERE col IS NOT NULL` is tracked where applicable, and strict Postgres built-ins propagate argument nullability accurately.

## Row-polymorphic table parameters

Functions can accept **any table or `fn` result** that has a required set of columns using `table { ..., .. }`:

```sqlm
export fn for_org($rows table { org_id text, .. }, $org_id text) as (
  from $rows
  where org_id = $org_id
);
```

- Every required column (like `org_id text`) is checked at each call site.
- The `..` row tail preserves all remaining columns from the caller's table — so `for_org(invoices, $org_id)` still exposes `invoices.amount_cents`, `invoices.customer_id`, and every other column on `invoices`.
- Passing a table that lacks `org_id` (or has an incompatible type) is a compile-time error.

## `from`-first syntax & implicit `select *`

`sqlm` supports standard SQL (`select ... from ...`) as well as `from`-first ordering — with `select` either before or after `order by` / `limit` / locking clauses:

```sqlm
export fn active_users() as (
  from users
  where deleted_at is null
);

query recent_users($limit integer) as (
  from active_users()
  order by created_at desc
  limit $limit
  select id, email, created_at
);
```

- Putting `from` first lets editor autocomplete know every table and column in scope before you write `select`.
- Omitting `select` in a `from`-first query implies `select *`.
- Output columns must have a deterministic name: computed expressions like `count(*)` or `a + b` require an explicit `as <alias>` so generated code never produces `?column?`.
- Aggregate calls support inline `order by`, such as `string_agg(name, ', ' order by name asc)` and `array_agg(tag order by tag)`.

## Schema snapshots & `schema.sql`

Hand-written or pulled `.sqlm/schema.sql` files support `CREATE TABLE [IF NOT EXISTS]`, `PRIMARY KEY` / `UNIQUE` constraints (used to verify `query one` / `mut one`), `CREATE DOMAIN`, Postgres `serial` / `bigserial` / `smallserial` types, and ignore auxiliary DDL like `CREATE [UNIQUE] INDEX`.

## Schema-qualified tables

Tables outside `public` can be referenced directly with dotted names when present in `.sqlm/schema.sql`:

```sqlm
query recent_charges() as (
  from billing.charges c
  where c.status = 'succeeded'
  select c.id, c.amount
);
```

Pull multiple Postgres schemas with repeatable `--pg-schema` flags:

```sh
sqlm schema pull --pg-schema public --pg-schema billing
```

## Postgres domains (`CREATE DOMAIN`)

`CREATE DOMAIN` definitions in `.sqlm/schema.sql` (including `NOT NULL` domain constraints) are recognized as nominal types during type-checking and resolve to their underlying Postgres base type for operator and built-in checks.

## Explicit CTE materialization

In `WITH` clauses, bare CTEs default to `NOT MATERIALIZED` so Postgres can push predicates into them. When you intentionally want a subquery computed once, write `materialized`:

```sqlm
query top_spenders($since timestamptz) as (
  with totals as materialized (
    from orders
    where created_at >= $since
    group by user_id
    select user_id, sum(amount_cents) as total
  )
  from totals
  order by total desc
  limit 10
);
```
