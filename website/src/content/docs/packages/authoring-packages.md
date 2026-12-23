---
title: Authoring Packages
description: Publish reusable sqlm packages with [package] manifests, subpath exports, and requires table contracts.
---

Any git repository (or local directory) with a `[package]` section in `sqlm.toml` can be imported as a `sqlm` package.

## Package manifest (`sqlm.toml`)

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

Key fields:
- **`name`** — lowercase identifier (letters, digits, hyphens).
- **`dialects`** — list of supported dialects (currently `["postgres"]`).
- **`[package.min_versions]`** — optional minimum Postgres major version required by the package; checked against each consuming app's `dialect_version`.
- **`[package.exports]`** — maps `"."` (the root import `'sqlm-stripe'`) and any subpaths (`'sqlm-stripe/revenue'`) to `.sqlm` files.
- **`requires`** — optional path to a `.sqlm` file declaring `requires table` contracts.

Re-export your public API from `src/lib.sqlm`:

```sqlm title="src/lib.sqlm"
from './revenue.sqlm' export succeeded_charges, revenue_by_day, revenue_by_customer;
```

## Required tables (`requires table`)

Sometimes a reusable library targets a well-known domain schema (like Stripe, Shopify, or Fivetran tables), even though every app names or namespaces those tables differently.

Declare the minimum table shape your package expects in `src/requires.sqlm`:

```sqlm title="src/requires.sqlm"
requires table stripe.charges {
  id text,
  customer text?,
  amount bigint,
  currency text,
  status text,
  created timestamptz
};

requires table stripe.customers {
  id text,
  email text?
};
```

Write your package functions directly against those declared tables:

```sqlm title="src/revenue.sqlm"
export fn succeeded_charges() as (
  from stripe.charges
  where status = 'succeeded'
  select *
);

export fn revenue_by_day($since date) as (
  from succeeded_charges() c
  where c.created >= $since
  group by c.created::date, c.currency
  select
    c.created::date as day,
    c.currency,
    sum(c.amount) as gross_amount,
    count(*) as charge_count
);
```

### Column encapsulation

Inside `sqlm-stripe`, `select *` from `stripe.charges` projects **only the columns declared in `requires.sqlm`** — even if the consumer's physical table has 40 extra columns. That prevents accidental column collisions when compiled SQL is inlined.

## Binding required tables in a consuming app

In the app that depends on `sqlm-stripe`, map each required table to the real table name in `.sqlm/schema.sql` under `[table_bindings]`:

```toml title="app/sqlm.toml"
schema = ".sqlm/schema.sql"
dialect = "postgres"
sources = ["src"]

[dependencies]
sqlm-stripe = { git = "https://github.com/your-org/sqlm-stripe", tag = "v0.1.0" }

[table_bindings]
"stripe.charges" = "fivetran_stripe.charge"
"stripe.customers" = "fivetran_stripe.customer"
```

If a consumer already has a table with the exact name `stripe.charges` in `.sqlm/schema.sql`, no binding entry is needed. `sqlm check` verifies that every bound table exists and contains every required column with a compatible type and nullability.

## Versioning & publishing

Tag releases in git (`git tag v0.1.0 && git push --tags`). Consumers can install directly by git URL (`sqlm add <url> --tag v0.1.0`), or by short name (`sqlm add my-package`) once you submit your package to the registry — see [Publishing to the Registry](/packages/publishing-to-the-registry/).
