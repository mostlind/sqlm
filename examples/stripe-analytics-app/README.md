# `requires table` example (`sqlm-stripe` + `stripe-analytics-app`)

This example pairs a reusable source package (`../sqlm-stripe`) with a consuming app (`stripe-analytics-app`):

- **`examples/sqlm-stripe`**: declares `requires table stripe.charges` and `requires table stripe.customers` in `src/requires.sqlm` and exports typed functions over them without depending on any consumer's `schema.sql`.
- **`examples/stripe-analytics-app`**: has Fivetran-style tables (`fivetran_stripe.charge`, `fivetran_stripe.customer`) with a `currency_code` domain, `varchar` columns, and extra internal columns (`metadata`, `_fivetran_synced`), and binds them via `[table_bindings]` in `sqlm.toml`.

## Try it

Check the library standalone (no `schema.sql` needed):

```bash
cd examples/sqlm-stripe
../../target/debug/sqlm check
```

Check and compile the consuming app:

```bash
cd examples/stripe-analytics-app
../../target/debug/sqlm check
../../target/debug/sqlm build
```

Notice in the compiled SQL that `stripe.charges` is rewritten to a projected subquery over `fivetran_stripe.charge` selecting only the columns declared in `sqlm-stripe/src/requires.sqlm`, keeping `metadata` and `_fivetran_synced` hidden.
