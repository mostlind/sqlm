---
title: Postgres Built-ins
description: Bundled Postgres 14-19 function catalogs, overload resolution, pg/unsafe opt-in, and extern declarations.
---

`sqlm` bundles complete, version-aware `pg_catalog` function signatures for **Postgres 14 through 19**, so built-in functions work in the global namespace without manual imports or boilerplate.

## Choosing your Postgres version

By default, `sqlm` uses the latest bundled catalog (**Postgres 19**). Pin your project to your production server's major version in `sqlm.toml`:

```toml title="sqlm.toml"
dialect = "postgres"
dialect_version = "16"
```

When `dialect_version = "16"` is set, functions introduced in Postgres 17 or later are rejected at compile time instead of failing at runtime in production.

## Overload resolution and strict nullability

Built-in signatures are generated from live Postgres `pg_catalog` metadata plus curated overrides:

- **Overload resolution** matches Postgres's own candidate rules, including implicit coercions and ambiguous-overload detection (for example, `date_trunc('day', '2026-01-01')` flags the same ambiguity Postgres raises when you omit a cast).
- **Strict nullability:** functions marked `strict` return nullable when any argument is nullable and non-null when all arguments are non-null (except functions like `regexp_match` or `jsonb_extract_path` that can still return `NULL` on non-null input).
- **Unknown function diagnostics:** calling a misspelled or nonexistent function is a compile error with Damerau-Levenshtein *"did you mean ...?"* suggestions.

## Opt-in `pg/unsafe`

Functions that have side effects outside the query (such as `pg_terminate_backend`, `pg_sleep`, `set_config`, `pg_notify`, `pg_advisory_lock`, `nextval`, and `setval`) are excluded from the default global namespace.

If you explicitly need one, import it from `'pg/unsafe'`:

```sqlm
from 'pg/unsafe' import pg_notify;

mut emit_event($channel text, $payload text) as (
  select pg_notify($channel, $payload)
);
```

This keeps side-effecting calls visible in code review and prevents third-party packages from invoking them silently.

## Custom `extern` declarations

To type-check Postgres extensions (such as `pg_trgm`, `postgis`, or `pgvector`) or custom SQL functions in your database, declare them with `extern`:

```sqlm title="sql/extensions.sqlm"
-- Declare a custom or extension scalar function
export extern strict immutable expr similarity($a text, $b text) returns real!;

-- Declare an aggregate or window function
export extern immutable agg my_count($x any) returns bigint!;

-- Declare a set-returning function (callable in FROM)
export extern stable setof fn my_series($n integer) returns integer!;
```

Supported modifiers:
- Volatility: `immutable`, `stable`, `volatile`
- Null propagation: `strict`
- Call kind: `expr` (scalar), `agg` (aggregate), `window` (window), `setof fn` (set-returning)
- Variadic parameters: `...$args text`
- Return nullability: `!` (non-null) or `?` (nullable)
