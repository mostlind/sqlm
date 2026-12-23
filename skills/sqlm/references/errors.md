# Common `sqlm check` Diagnostics & Fixes

## Syntax & module structure

| Error | Cause | Fix |
|---|---|---|
| `Expected ';'` | Missing semicolon at the end of an import or `fn`/`expr`/`query`/`mut` definition | Add `;` after the closing `)` of every definition and after every `from '...' import ...;` |
| `from ... import/export statements must appear before definitions` | An import appears after a `fn`, `expr`, `query`, or `mut` | Move all `from ... import ...;` lines to the top of the file |
| `'export' is only valid on 'fn' or 'expr'` | Wrote `export query` or `export mut` | Remove `export`; `query` and `mut` are entry points and cannot be imported |
| `Table parameter '$rows' is only valid on 'fn' definitions` | Used `$t table { ... }` on `query`, `mut`, or `expr` | Move the row-polymorphic logic into an `export fn` and call it from your `query` / `mut` |
| `Expected CREATE TABLE or CREATE DOMAIN statement` | Unsupported DDL in `.sqlm/schema.sql` (e.g. `CREATE TYPE ... AS ENUM`, `ALTER TABLE`, `CREATE VIEW`) | Keep `.sqlm/schema.sql` to `CREATE TABLE [IF NOT EXISTS]`, `CREATE DOMAIN`, and `CREATE [UNIQUE] INDEX` (or regenerate with `sqlm schema pull`) |

## Names, types & nullability

| Error | Cause | Fix |
|---|---|---|
| `Output column ... has no name` | Computed expression (`count(*)`, `coalesce(...)`, `a + b`, `case ... end`) in top-level `select` or `returning` without an alias | Add `as <alias>` (e.g. `count(*) as total`) |
| `Nullable argument passed to non-null parameter '$x' of 'foo'` | Passing a nullable column (often from a `LEFT JOIN`) or `$param?` to a non-null parameter `$x type` | Either make the parameter nullable (`$x type?`) or narrow the argument with `coalesce(col, default)` |
| `Unknown function 'pg_notify'` / `'pg_notify' requires import from 'pg/unsafe'` | Side-effecting Postgres built-in used without explicit opt-in | Add `from 'pg/unsafe' import pg_notify;` at the top of the file |
| `Relation passed to '$rows' of 'foo' is missing required column 'col type'` | Table passed to a row-polymorphic `fn` lacks a required column or has incompatible type/nullability | Pass a table with that column, or relax the requirement to `col type?` if null values are handled |
| `Column 'x' is ambiguous` | Unqualified column exists on multiple joined tables | Qualify with table aliases (`u.id`, `o.id`) |

## Read-only, DML & single-row cardinality

| Error | Cause | Fix |
|---|---|---|
| `query 'foo' must be a read-only SELECT query` | Put `insert`/`update`/`delete` inside a `query` or `fn` | Change `query` to `mut` (or `mut one`) |
| `mut 'foo' must be an INSERT, UPDATE, DELETE, or a SELECT calling a 'pg/unsafe' function or data-modifying CTE` | Pure read-only `select` inside `mut` | Change `mut` to `query` / `query one`, or import the side-effecting function from `'pg/unsafe'` |
| `Data-modifying CTE 'c' cannot be marked NOT MATERIALIZED` | Wrote `with c as not materialized (update ...)` | Remove `not materialized` (Postgres always materializes DML CTEs) |
| `mut one 'foo' requires a RETURNING clause` | Used `mut one` on an `insert`/`update`/`delete` without `returning` | Add `returning ...` or change `mut one` to `mut` (returns `None` / `void`) |
| `Cannot prove query one 'foo' returns at most one row` | `query one` / `mut one` filters on a non-unique column, has a fan-out join, or inserts multiple rows | Add `limit 1`, filter by all columns of a `PRIMARY KEY` / `UNIQUE` constraint, ensure joined right-hand tables are equated on a unique/`GROUP BY` key, or change to `query` / `mut` |

## Packages & `requires table`

| Error | Cause | Fix |
|---|---|---|
| `Table 'x' is not declared via 'requires table'` | A package references a schema table without declaring a `requires table` contract | Add `requires table x { ... };` to the package's `requires` file |
| `Missing [table_bindings] entry for '...'` | Consumer imports a package with `requires table` and hasn't bound it | Add `"pkg.table" = "your_schema_table"` under `[table_bindings]` in `sqlm.toml` |
| `Incompatible column ... for required table` | Bound table's column type or nullability doesn't satisfy the package's `requires table` contract | Fix the binding or update the table/column types |
