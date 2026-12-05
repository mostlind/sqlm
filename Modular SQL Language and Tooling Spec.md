# Modular SQL: Language and Tooling Spec

Dec 4, 2026 · @M

## Overview

This is a small superset of Postgres SQL that adds parameterized functions and file-based modules. It is type-checked against a schema file and compiles to plain, readable SQL. The core use case: put a `with` query in its own file, give it parameters, import it anywhere, and get editor-grade type checking across files. The working name in this spec is `sqlmod` (still open); source files use the `.sqlm` extension.

Guiding principles:

- **The output is plain SQL.** A DBA can read and debug compiled queries without knowing the tool exists.
- **Keep SQL's own syntax.** `select`, `from` and `with` stay; there are no pipes. Additions are as few as possible: `import`, `fn` / `export fn`, `query`, `mut`, `$params`, optional from-first ordering, and a call allowed as the body of a `with`.
- **The schema is the type system.** A `schema.sql` file of DDL is the single source of truth for every type.
- **The compiler only does safe rewrites.** Inlining and non-materialized deduplication are automatic. Anything that changes performance characteristics, such as materialization, is the author's explicit choice.
- **Postgres first.** Other dialects come later, if at all.

The tool ships as one binary that type-checks, compiles, generates typed Python and TypeScript functions, and runs a language server for editors.

## Decisions so far

These are settled unless revisited. Open items are listed under Open questions.

| Area                | Decision                                                                                                                                               | Why                                                                                                       |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------- |
| File extension      | `.sqlm` for source modules; `.sql` stays plain SQL (`schema.sql` and compiled output)                                                                  | Keeps existing SQL formatters, linters, migration tools and IDE plugins from choking on `import` / `fn`   |
| Types               | `schema.sql` (DDL) is the ground truth for all types                                                                                                   | One source of truth; no hand-written type declarations                                                    |
| Syntax base         | Standard `select` and `with`; no pipe syntax                                                                                                           | Pipes were judged ugly; stay close to SQL                                                                 |
| Clause order        | `from`-first is optional; `select` may appear right after `from` / `join`s or after `having`                                                           | Lets the editor complete columns, since tables are in scope first                                         |
| Modules             | One file = one module; `from 'path' import name`; `export fn` for reusable SQL functions                                                               | Main goal: put a `with` query in another file; source-first lets editors autocomplete exported names      |
| Entry points        | `query` (read-only) and `mut` (data-modifying) are top-level entry points for `build` and `gen`; `fn` is read-only and composable                      | Cleanly separates SQL reuse from app-level codegen, and keeps `fn` safe to inline and deduplicate         |
| Functions           | `fn name($p type, ...) as ( query )`; parameters use a `$` sigil, non-null by default (`$p type?` for nullable)                                        | The sigil prevents parameters from colliding with column names; explicit nullability keeps types accurate |
| Compilation         | Deduplicate identical calls into `not materialized` CTEs, then inline calls as subqueries                                                              | Less duplicated SQL and no optimizer fences                                                               |
| Deduplication       | Identical calls (same normalized arguments, no volatile functions) are lifted into one `with ... as not materialized` CTE                              | Less duplicated SQL without changing the plan                                                             |
| Materialization     | `not materialized` by default; the author writes `with x as materialized <call or query>` to compute once                                              | Materialization changes performance, so it must be explicit                                               |
| Call as `with` body | `with nov as materialized spend_by_user(...)` is allowed                                                                                               | Reuses Postgres's existing keyword position; no new binding construct                                     |
| Binding scope       | Bindings exist only inside one statement or one function body                                                                                          | Avoids temp-table semantics; file-level bindings are deferred                                             |
| Lift rule           | If dedupe lifts a call whose body contains a materialized binding, it lifts it as `materialized`                                                       | Keeps the author's compute-once intent                                                                    |
| Dialect             | Postgres first; error clearly on targets that lack `materialized`                                                                                      | Don't silently drop semantics                                                                             |
| Prototype           | Python + sqlglot                                                                                                                                       | Fastest way to validate inlining, dedupe and type inference                                               |
| Production          | Rust, with its own lossless parser (rowan) that recovers from errors                                                                                   | One parser serves both the compiler and the editor                                                        |
| Distribution        | One binary via npm, PyPI, Homebrew and GitHub releases; a thin VS Code extension                                                                       | The Ruff, Biome and esbuild model                                                                         |
| Codegen             | Typed functions per driver, in Python and TypeScript, generated from `query` and `mut`; parameters become explicitly cast bind parameters (`$1::type`) | sqlc-style safety and types without Postgres parameter-type inference failures                            |

## Language spec

The language is Postgres SQL plus six additions: imports, functions (`fn`), entry points (`query` and `mut`), `$` parameters, optional from-first ordering, and a call as the body of a `with`.

### Project layout

```
project/
  sqlmod.toml          # schema path, dialect, source dirs, codegen targets
  schema.sql           # ground-truth DDL
  lib/users.sqlm       # modules exporting reusable functions
  lib/orders.sqlm
  reports/revenue.sqlm # query / mut entry points
```

### Schema

- `schema.sql` holds `create table` statements. Version 1 understands column types, `not null`, `primary key` and `references`.
- One file. Replaying a migrations folder is out of scope for v1; generate it with `pg_dump --schema-only` if needed.
- Later: `create type` (enums), views, and composite types.

### Files and modules

- Every `.sqlm` source file is a module.
- A file holds `from ... import ...;` lines first, then any number of `fn` / `export fn`, `query`, and `mut` definitions.
- `from './lib/x.sqlm' import a, b;` brings in exported functions. `from './lib/x.sqlm' import a as b;` renames one to avoid a clash. Paths are relative to the importing file.
- A function without `export` is private to its file.
- `fn`, `query`, and `mut` share a single namespace per file (duplicate names in one file are a compile error). Across a codegen target, `query` and `mut` names must be unique (or namespaced by module path) so generated function names don't collide.
- Import cycles are a compile error.

### Functions and entry points

```
fn_def    := ['export'] 'fn' ident '(' [param (',' param)*] ')' 'as' '(' select_query ')' ';'
query_def := 'query' ident '(' [param (',' param)*] ')' 'as' '(' select_query ')' ';'
mut_def   := 'mut' ident '(' [param (',' param)*] ')' 'as' '(' dml_query ')' ';'
param     := '$' ident type ['?']
call      := ident '(' [expr (',' expr)*] ')'      -- anywhere a table can appear
```

- **`fn` / `export fn`** are read-only reusable building blocks. Their body is a single read-only `select` query (which may start with `with`). They are inlined into callers and do not generate code on their own.
- **`query`** is a read-only top-level entry point. Its body is a single `select` query (which may start with `with`). It is emitted by `sqlmod build` and generates typed code in `sqlmod gen`, and cannot be called from other SQL definitions.
- **`mut`** is a data-modifying top-level entry point. Its body is an `insert`, `update`, or `delete` statement (with optional `returning` and optional top-level `with`, including data-modifying CTEs). It can call any read-only `fn` in its `from`, `using`, `select`, or `with` clauses. It is emitted by `sqlmod build` and generates typed code in `sqlmod gen`, and cannot be called from other SQL definitions.
- Parameters are referenced as `$name` inside the body. Parameters are **non-null by default** (`$since timestamptz`); append `?` to allow `null` (`$since timestamptz?`). Zero-parameter definitions are allowed: `active()`.
- A `fn` call can appear wherever a table can: `from`, `join`, or as the source of a subquery. Its default alias is the function name.
- A call in table position resolves to a local or imported `fn` first; if not found, known Postgres set-returning built-ins (`unnest`, `generate_series`, `jsonb_each`, etc.) pass through as standard SQL, while unknown names are a compile error. A `fn` with the same name as a schema table is a compile error.
- Arguments are scalar expressions. Whether they may reference columns of the enclosing query (which compiles to `join lateral`) is an open question; v1 rejects it.
- **Doc comments:** contiguous `--` line comments or a `/* ... */` block comment immediately above a `fn`, `query`, or `mut` (with no blank line in between) attach as Markdown documentation for that item and appear in editor hover across files.

### From-first ordering

- Both standard (`select ... from ...`) and from-first (`from ...`) orders are accepted.
- In a from-first statement or subquery, `select` may appear either right after `from` / `join`s (`from users u select u.email where u.id = 1`) or after `where` / `group by` / `having` (evaluation order).
- Subqueries can be from-first: `(from nov select sum(spend) as total)`.
- Alias scoping follows standard SQL for now: a `select` alias is usable in `order by` but not in `where` or `having`. A DuckDB-style extension is an open question.
- A formatter may later enforce one order per project.

### Bindings and materialization

- `with name as [materialized | not materialized] ( query )` works as in Postgres.
- Extension: the body may be a bare call: `with nov as materialized spend_by_user('2026-11-01', '2026-12-01')`.
- A `with` without a keyword means **not materialized**. The compiler always emits the keyword explicitly, so the output doesn't depend on Postgres's default (which materializes a CTE referenced more than once).
- Bindings are allowed at the start of a function body or of a top-level statement. They are scoped to that statement only.
- Materializing a binding used only once is allowed. It's a legitimate way to force an optimizer fence; the editor may show a hint, not an error.

## Compilation semantics

Compilation is common-subexpression elimination followed by macro expansion: lift repeated identical calls into CTEs, then inline calls as subqueries.

1. **Resolve.** Build the module graph from imports and reject cycles. Resolve every call to its `fn` definition.
2. **Type-check.** Check each `fn`, `query`, and `mut` body against the schema and infer its row type (see Type system). Check every call's arguments against the declared parameter types and nullability.
3. **Deduplicate.** Within one `query` or `mut` entry point, calls to the same `fn` with structurally equal normalized arguments are lifted into a single CTE, emitted as `with <name> as not materialized (...)`.
   - Not eligible: arguments containing volatile functions (`random()`, `nextval()`, `clock_timestamp()`; use Postgres's immutable / stable / volatile classification). `now()` is stable within a transaction, so it is eligible.
   - Not eligible: arguments that reference columns of an enclosing query.
   - Repeat deduplication as calls expand (or track origin on expanded subqueries) so identical nested calls across different functions are also caught.
4. **Expand.** Replace each remaining call with its body as an aliased subquery, substituting arguments on the AST, never as text.
   - A literal argument is inlined and coerced to the parameter's type: `'2026-11-01'` passed to a `date` parameter becomes `date '2026-11-01'`.
   - When a `query` or `mut` is compiled for generated code, its parameters become explicitly cast bind parameters (`$1::date`, or `cast($1 as date)`), so Postgres never fails to infer parameter types in ambiguous contexts like `select $1` or `coalesce($1, ...)`. A parameter used twice maps to the same `$n`. Values are never interpolated into SQL text.
   - A `fn` body's own `with` stays inside its inlined subquery. Because `fn` bodies are strictly read-only, Postgres allows `with` inside subqueries, so nothing needs hoisting. Data-modifying CTEs are only allowed in top-level `mut` bodies, where Postgres permits them.
5. **Apply the lift rule.** If a lifted call's body contains a `materialized` binding, emit the lifted CTE as `materialized` too. Otherwise Postgres would inline the non-materialized CTE at each use and compute the inner materialized binding more than once.
6. **Emit** formatted Postgres SQL.

**Hygiene.** Parameters carry the `$` sigil so they can't collide with column names. Compiler-generated CTE names (`spend_by_user_1`) and internal aliases are renamed if they would collide with user names in the same scope.

**Duplicate calls next to a binding.** If a statement has a binding `nov` and also calls the same function with the same arguments elsewhere, the compiler does not merge them silently. The editor suggests using `nov`.

**Dialects.** Postgres 12+ and SQLite 3.35+ support `materialized` and `not materialized`. SQL Server never materializes CTEs, so a lifted CTE there only improves readability. For targets without the keyword, the compiler errors instead of dropping it.

## Type system

Every `fn`, `query`, and `mut` return type is inferred from the schema; only parameter types are declared.

- **Base types** come from the DDL. A column is non-null if it is `not null` or a primary key.
- **Parameters** are non-null by default (`$p type`). Appending `?` (`$p type?`) makes a parameter nullable; passing a nullable expression to a non-null parameter is a type error.
- **Signature:** declared parameter types → an inferred row type, an ordered list of (name, type, nullability). The return type depends on parameter types, never on their values, so it's fixed per definition. A `mut` with `returning` produces an inferred row type like `query`; a `mut` without `returning` returns `void` (no rows).
- **Notation** used in hover and errors: `{id bigint!, email text!, deleted_at timestamptz?}`, where `!` means non-null and `?` means nullable.
- **`select *`** is expanded at compile time into explicit columns.
- **Duplicate output column names** in a definition body are an error, since the row type needs unique names.

Nullability rules (the hardest part, and what generated code depends on):

| Construct                                          | Result                                                                                                                                        |
| -------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| Right side of a `left join`                        | All its columns become nullable                                                                                                               |
| `right join` / `full join`                         | Left side, or both sides, become nullable                                                                                                     |
| `coalesce(a, b, ...)`                              | Non-null if any argument is non-null                                                                                                          |
| Arithmetic, comparison, most functions             | Nullable if any operand is nullable                                                                                                           |
| `count(...)`                                       | Always non-null                                                                                                                               |
| `sum` / `avg` / `min` / `max` of a non-null column | Non-null in a grouped query without `filter (where ...)`; nullable without `group by` or with `filter (where ...)` (empty input returns null) |
| `case` without `else`                              | Nullable                                                                                                                                      |
| A `where x is not null` filter                     | Narrows `x` to non-null afterwards (nice to have; can come later)                                                                             |

Errors reported: unknown table or column, ambiguous column, wrong argument count or type, unknown function, duplicate output names, import cycles.

For the prototype, sqlglot's `qualify` and `annotate_types` give column resolution and expression types. Nullability tracking has to be written, because sqlglot's types don't carry it.

## Worked examples

These examples are the reference test cases: each compiled output is the expected result.

### schema.sql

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

### lib/users.sqlm

```sql
export fn active_users($since timestamptz) as (
  from users
  where deleted_at is null
    and last_seen_at >= $since
  select id, email, plan
);
```

### lib/orders.sqlm (one function built on another)

```sql
export fn paid_orders($start date, $stop date) as (
  from orders
  where status = 'paid'
    and placed_at >= $start
    and placed_at < $stop
  select id, user_id, total
);

export fn spend_by_user($start date, $stop date) as (
  from paid_orders($start, $stop) o
  group by o.user_id
  select o.user_id,
         sum(o.total) as spend,
         count(*) as order_count
);
```

Inferred: `spend_by_user($start date, $stop date) → {user_id bigint!, spend numeric!, order_count bigint!}`.

### Example 1: nested inlining (reports/top_pro_customers.sqlm)

```sql
from '../lib/users.sqlm' import active_users;
from '../lib/orders.sqlm' import spend_by_user;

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

Compiled:

```sql
select u.email, s.spend, s.order_count
from (
  select o.user_id,
         sum(o.total) as spend,
         count(*) as order_count
  from (
    select id, user_id, total
    from orders
    where status = 'paid'
      and placed_at >= date '2026-11-01'
      and placed_at < date '2026-12-01'
  ) o
  group by o.user_id
) s
join (
  select id, email, plan
  from users
  where deleted_at is null
    and last_seen_at >= now() - interval '30 days'
) u on u.id = s.user_id
where u.plan = 'pro'
order by s.spend desc
limit 20;
```

### Example 2: same function, different arguments, no CTE (reports/month_over_month.sqlm)

```sql
from '../lib/orders.sqlm' import spend_by_user;

query month_over_month() as (
  from spend_by_user('2026-11-01', '2026-12-01') cur
  left join spend_by_user('2026-10-01', '2026-11-01') prev
    on prev.user_id = cur.user_id
  select cur.user_id,
         cur.spend,
         coalesce(prev.spend, 0) as prev_spend,
         cur.spend - coalesce(prev.spend, 0) as delta
  order by delta desc
);
```

The two calls compile to two separate inline subqueries. Hover types: `prev.spend` is `numeric?` because of the left join; `prev_spend` is `numeric!` because of `coalesce`.

### Example 3: same call twice, lifted to a CTE (reports/spend_share_auto.sqlm)

```sql
from '../lib/orders.sqlm' import spend_by_user;

query spend_share_auto() as (
  from spend_by_user('2026-11-01', '2026-12-01') s
  cross join (
    from spend_by_user('2026-11-01', '2026-12-01')
    select sum(spend) as total
  ) t
  select s.user_id, s.spend / t.total as share
  order by share desc
);
```

Compiled:

```sql
with spend_by_user_1 as not materialized (
  select o.user_id,
         sum(o.total) as spend,
         count(*) as order_count
  from (/* paid_orders, inlined */) o
  group by o.user_id
)
select s.user_id, s.spend / t.total as share
from spend_by_user_1 s
cross join (
  select sum(spend) as total
  from spend_by_user_1
) t
order by share desc;
```

### Example 4: explicit materialization inside a function (lib/reports.sqlm)

```sql
from './orders.sqlm' import spend_by_user;

export fn spend_share($start date, $stop date) as (
  with s as materialized spend_by_user($start, $stop)
  from s
  cross join (from s select sum(spend) as total) t
  select s.user_id, s.spend / t.total as share
);
```

Called from a query as `join spend_share('2026-11-01', '2026-12-01') x on ...`, it compiles to:

```sql
join (
  with s as materialized (
    select o.user_id, sum(o.total) as spend, count(*) as order_count
    from (/* paid_orders, inlined */) o
    group by o.user_id
  )
  select s.user_id, s.spend / t.total as share
  from s
  cross join (select sum(spend) as total from s) t
) x on ...
```

The aggregate is computed once and scanned twice. If that same `spend_share(...)` call appeared twice in one statement, the lift rule would emit the lifted CTE as `materialized`.

### Example 5: data modification calling a function (ops/upgrade_top_spenders.sqlm)

```sql
from '../lib/orders.sqlm' import spend_by_user;

mut upgrade_top_spenders($start date, $stop date, $min_spend numeric) as (
  update users u
  set plan = 'pro'
  from spend_by_user($start, $stop) s
  where u.id = s.user_id
    and u.plan <> 'pro'
    and s.spend >= $min_spend
  returning u.id, u.email
);
```

Inferred: `upgrade_top_spenders($start date, $stop date, $min_spend numeric) → {id bigint!, email text!}`. Compiled for codegen, the parameters become `$1::date`, `$2::date`, and `$3::numeric`, with `spend_by_user` inlined into the `from` clause.

## Tooling

One analysis engine serves every front end. The CLI, the language server and codegen are thin layers over the same parse, resolve and type-check pipeline.

&#91;embedded content: compiler pipeline · 4 stages, 3 outputs\]

Type-checking is shared: the language server stops after it, while `build` and `gen` continue through expansion and deduplication.

### CLI

| Command        | Does                                                                              |
| -------------- | --------------------------------------------------------------------------------- |
| `sqlmod check` | Type-checks the project and prints diagnostics                                    |
| `sqlmod build` | Writes compiled `.sql` for every `query` and `mut`                                |
| `sqlmod gen`   | Generates typed Python and TypeScript functions for `query` and `mut` definitions |
| `sqlmod lsp`   | Runs the language server over stdio                                               |

### Language server features, in priority order

1. **Diagnostics:** unknown columns, wrong argument types, missing imports, ambiguous names., plus any doc comment above the definition (and "materializes: s" for a function using a materialized binding).
2. **Go to definition:** from a call into the function's file, and from a table name into `schema.sql`.
3. **Show compiled SQL:** a custom command that opens the expanded output beside the source.
4. **Completion and signature help:** columns after `u.`, `$params`, module paths and exported functions in `from '...' import ...`, keywords, and expanded output beside the source.
5. **Completion and signature help:** columns after `u.`, functions with their parameter lists.
6. **Find references and rename.**

Version 1 of the language server ships features 1–4. Completion comes in version 2.

### Architecture requirements

- **Error-tolerant parsing.** While someone is typing, the file is broken most of the time. The parser must recover and still produce a tree, and diagnostics must be collected, not thrown, so ten errors can be reported at once.
- **Spans on every node** from day one. Diagnostics, hover and go-to-definition all depend on them, and they're painful to add later.
- **Incremental recomputation.** Cache per file: parse, then resolve imports, then type-check. Only redo the files downstream of an edit. rust-analyzer's Salsa is the reference design; a dependency graph with per-file caches is enough at this scale.
- **Completion in `select` before `from`.** In standard order, the tables come after the cursor. Parse the whole statement tolerantly and resolve names from `from` even when it's after the cursor or incomplete. With no `from` at all, suggest every column, qualified by table. From-first ordering avoids the problem.

### Stack

- **Prototype: Python + sqlglot.** sqlglot parses SQL into an AST, prints it back in many dialects, and includes optimizer passes: `qualify` resolves every column to its table against a schema and expands `select *`; `annotate_types` infers expression types; rules like `merge_subqueries` and `eliminate_ctes` are close to the inlining logic. Missing: nullability, error recovery for an editor, and speed on large projects.
- **Production: Rust.**
  - Parser: write our own in the rust-analyzer style, a lossless syntax tree with the `rowan` crate, with error recovery built in. One parser then serves both the compiler and the editor.
  - Alternatives considered: tree-sitter (a fork of tree-sitter-sql) for the editor plus sqlparser-rs for compiling. sqlparser-rs is mature and extensible through custom dialects, but its source spans are still incomplete, it stops at the first error, it has no semantic analysis, and its AST has breaking changes between releases. Two parsers would mean two grammars to keep in sync.
  - LSP framework: `tower-lsp-server` (the maintained community fork of the unmaintained `tower-lsp`; Oxc and Biome use it). It's async and low on boilerplate, but concurrent handlers mean document state needs locks and careful ordering. Alternative: `lsp-server` from rust-analyzer, a synchronous loop with more boilerplate where you control ordering and cancellation. Either is a few hundred lines of glue.

## Codegen

Each `query` and `mut` becomes a typed function in Python or TypeScript: parameters become arguments and the inferred row type becomes the return type (or `None` / `void` for a `mut` without `returning`). Reusable `fn` / `export fn` definitions are SQL-only building blocks and do not generate code. This is the sqlc model.

```python
@dataclass(frozen=True)
class SpendByUserRow:
    user_id: int
    spend: Decimal
    order_count: int

async def spend_by_user(
    conn: AsyncConnection, start: date, stop: date
) -> list[SpendByUserRow]: ...
```

```ts
export interface SpendByUserRow {
  userId: string; // int8 comes back as string from pg
  spend: string; // numeric too, to keep precision
  orderCount: string;
}
export async function spendByUser(
  db: Queryable,
  args: { start: Date; stop: Date },
): Promise<SpendByUserRow[]>;
```

Rules:

- **Explicitly cast bind parameters only.** A `query` or `mut`'s parameters become `$1::type..$n::type` placeholders (or driver-specific equivalents) in the emitted SQL, never interpolated text. Explicit casts ensure Postgres always resolves parameter types. Literals written inside calls in SQL source may still be inlined.
- **Code is generated per driver, not per language.** asyncpg and node-postgres use `$1`; psycopg uses `%s`. Start with one driver per language.
- **Nullable columns and parameters** (`$p type?`) become `Optional[...]` / `T | None` in Python and `T | null` in TypeScript. Wrong nullability inference makes the generated types lie, which is worse than no types.
- **Naming:** keep `snake_case` in Python; offer `camelCase` conversion in TypeScript.
- **Which definitions:** `query` and `mut` definitions generate code; `fn` / `export fn` definitions do not.

Default type mapping (users can override per type in `sqlmod.toml`, e.g. `numeric → number` if they accept losing precision):

| Postgres      | Python              | TypeScript (node-postgres defaults) |
| ------------- | ------------------- | ----------------------------------- |
| `bigint`      | `int`               | `string`                            |
| `integer`     | `int`               | `number`                            |
| `numeric`     | `Decimal`           | `string`                            |
| `text`        | `str`               | `string`                            |
| `boolean`     | `bool`              | `boolean`                           |
| `date`        | `datetime.date`     | `Date`                              |
| `timestamptz` | `datetime.datetime` | `Date`                              |
| `jsonb`       | `Any`               | `unknown`                           |

## Testing and correctness

Correctness is defined by four contracts:

1. **Postgres validity and semantic equivalence.** Every compiled `query` and `mut` must be accepted by Postgres against `schema.sql` and produce the exact same rows/side-effects as equivalent hand-written SQL. Rewrites must never lift volatile calls or correlated arguments, and the lift rule must preserve compute-once behavior for `materialized` bindings.
2. **Type and nullability soundness.** Inferred column names, order, and types must match what Postgres reports via `PREPARE` / `RowDescription` metadata. Non-nullability is a soundness guarantee: if `sqlmod` infers `T!`, Postgres must never return `NULL` for that column under any valid database state (conservative `T?` is acceptable; a false `T!` is a bug).
3. **Diagnostic accuracy and parser resilience.** Invalid `.sqlm` programs must produce accurate errors and spans; incomplete or malformed files must parse without panicking and preserve lossless text (`cst.text() == input`).
4. **End-to-end codegen fidelity.** Generated Python and TypeScript code must pass strict static type-checking (`pyright`/`mypy`, `tsc --strict`) and match actual runtime values returned by Postgres drivers.

Test suite layers:

- **Golden / snapshot tests (no DB):** Compilation snapshots (starting with Examples 1–5), type/signature and diagnostic-span snapshots, and malformed-input CST recovery snapshots (`pytest` in Phases 0–1; `insta` in Rust for Phase 2+).
- **Real Postgres oracle tests (CI):** Load `schema.sql` into a real Postgres instance and verify every compiled fixture via `PREPARE` (checking column/parameter OIDs and explicit casts), execute against adversarial datasets (empty tables, all-null rows, unmatched outer joins, `FILTER (WHERE ...)`) to assert result equivalence and the non-nullability invariant, and inspect `EXPLAIN (FORMAT JSON)` to verify `materialized` vs `not materialized` CTE plans.
- **Differential testing (Phase 0–1 → Phase 2):** Run the same fixture corpus through both the Python prototype and the Rust compiler, asserting identical compiled SQL, inferred signatures, and diagnostics.
- **Property / fuzz tests:** Fuzz the `rowan` parser (`cargo-fuzz` / `proptest`) for zero panics and lossless round-tripping; generate join/aggregate/expression combinations against Postgres to stress-test nullability soundness.
- **Codegen and LSP integration tests (Phases 3–4):** Type-check and execute generated Python/TS functions against Postgres; drive `sqlmod lsp` over stdio with JSON-RPC fixtures for diagnostics, hover, go-to-definition, and "show compiled SQL".

## Packaging and distribution

Ship one binary with several jobs; every other package wraps it. This is how Ruff, Biome and esbuild are distributed, and the main reason to write the core in Rust.

- **Binary:** `sqlmod` with `check`, `build`, `gen` and `lsp` subcommands.
- **npm:** platform-specific optional dependencies (the esbuild and Biome pattern), so TypeScript users run `npm i -D sqlmod`.
- **PyPI:** wheels built with `maturin` (the Ruff and uv pattern), so Python users run `pip install sqlmod`.
- **GitHub releases and Homebrew,** automated with `cargo-dist`.
- **VS Code extension:** a small TypeScript client using `vscode-languageclient` that launches `sqlmod lsp`, plus a TextMate grammar for highlighting (VS Code doesn't use tree-sitter). Build one package per platform with the binary bundled (`vsce package --target`). Publish to the VS Code Marketplace and to Open VSX, so Cursor and VSCodium users can install it.
- **Other editors:** Neovim, Zed and Helix point at `sqlmod lsp`. A tree-sitter grammar later gives them highlighting.
- **Project file:** `sqlmod.toml` with the schema path, dialect, source folders, codegen targets (language, driver, output path) and type overrides.

## Open questions and deferred ideas

Open:

- [ ] **Name.** The working name is `sqlmod` (file extension is settled as `.sqlm`).
- [ ] **Outer-scope arguments.** Should `active_users(o.placed_at)` be allowed? It compiles to `join lateral` and can never be lifted into a CTE. v1 rejects it.
- [ ] **Alias scoping.** Standard SQL (a `select` alias isn't visible in `where`) with a clear error, or DuckDB-style aliases everywhere, expanded by the compiler.
- [ ] **Declared return types.** Optional `fn f(...) returns {id bigint!, ...}` for documentation and stability checks, or inference only.
- [ ] **A materialization annotation at the call site,** e.g. `spend_by_user(...) materialized`, as an alternative to binding with `with`.
- [ ] **Schema sources** beyond one `schema.sql`: a migrations folder, or introspecting a live database.
- [ ] **Formatter.** Enforce one clause order per project.

Deferred ideas (discussed, not in v1):

- **File-level bindings.** `let nov = materialized ...;` at file scope, shared by every export in the file and materialized once per compiled statement. Rules worked out: a binding can't reference function parameters; within one statement it's merged by definition; names get a per-file prefix (`november__nov`); unused bindings aren't emitted; bindings are private by default. If added, use `let` rather than `with`, so it can't be confused with a statement-level `with`.
- **Relation-polymorphic functions** that take a table argument with a required shape, e.g. `fn latest(t: table{id, updated_at})`. Very useful, but computing return types for generic inputs is a type-systems project.
- **Pipe syntax** (`from |> where |> select`). Rejected on taste; from-first ordering covers the main benefit, completion.

## Roadmap

Validate the semantics cheaply in Python first, then rebuild for real in Rust. Each phase ends at a concrete check.

1. **Phase 0: Python prototype.** Use a two-layer parser: a small outer parser for module declarations (`import`, `[export] fn`, `query`, `mut`), passing inner query bodies to an extended `sqlglot` parser (for `$params`, from-first ordering, and `with ... as <call>`). Load `schema.sql`, resolve imports, dedupe, inline calls, apply the lift rule, and emit Postgres SQL.
   - Done when: all five worked examples compile to their expected output, and `qualify` errors on a misspelled column.
2. **Phase 1: types and nullability.** Infer row types with the nullability rules, and print signatures in the `{col type!}` notation.
   - Done when: Example 2 shows `prev.spend` as `numeric?` and `prev_spend` as `numeric!`.
3. **Phase 2: Rust core.** A lossless `rowan` parser with error recovery and spans; port resolution, type checking and the compiler; the CLI's `check` and `build`.
   - Done when: the examples' outputs match the prototype's, and a half-typed file still yields diagnostics.
4. **Phase 3: language server v1.** Diagnostics, hover, go-to-definition and "show compiled SQL" on `tower-lsp-server`; the VS Code extension.
5. **Phase 4: codegen.** `sqlmod gen` for one Python driver (asyncpg or psycopg) and one TypeScript driver (node-postgres).
6. **Phase 5: distribution.** npm, PyPI, Homebrew and the Marketplace / Open VSX.
7. **Phase 6: language server v2.** Completion, signature help, find references, rename.

## Prior art

No existing tool combines typed modules with guaranteed inlining and plain-SQL output, but each of these covers a piece.

| Project                                                                      | What to take from it                                                       |
| ---------------------------------------------------------------------------- | -------------------------------------------------------------------------- |
| [sqlc](https://github.com/sqlc-dev/sqlc)                                     | `schema.sql` as ground truth; inferred result types; codegen plugins       |
| [PgTyped](https://github.com/adelsz/pgtyped)                                 | TypeScript type mapping for Postgres and its edge cases                    |
| [sqlglot](https://github.com/tobymao/sqlglot)                                | Parser, `qualify`, `annotate_types`, optimizer rules; the prototype's base |
| [SQLMesh](https://github.com/TobikoData/sqlmesh)                             | Column-level lineage on parsed SQL                                         |
| [dbt](https://github.com/dbt-labs/dbt-core)                                  | Jinja macros and `ref()`: the "poor man's modules" this replaces           |
| [PRQL](https://github.com/PRQL/prql)                                         | Composable, compiles to SQL (uses pipes)                                   |
| [Malloy](https://github.com/malloydata/malloy)                               | Reusable, composable query models                                          |
| DuckDB                                                                       | Supports from-first `from users select id, email`                          |
| C# LINQ                                                                      | Put `from` first specifically for IntelliSense                             |
| Google pipe syntax (BigQuery)                                                | Closest mainstream engine to composable SQL                                |
| [rust-analyzer](https://github.com/rust-lang/rust-analyzer)                  | `lsp-server`, Salsa, and the lossless-tree architecture                    |
| [rowan](https://github.com/rust-analyzer/rowan)                              | Lossless syntax trees for an error-tolerant parser                         |
| [tower-lsp-server](https://github.com/tower-lsp-community/tower-lsp-server)  | Maintained fork of `tower-lsp`                                             |
| [datafusion-sqlparser-rs](https://github.com/apache/datafusion-sqlparser-rs) | Mature Rust SQL parser (considered, not chosen)                            |

## Appendix: conversation transcript

The full design conversation between M and Claude (December 4, 2026) that produced this spec, in order. The spec above wins where they differ; later turns revised earlier ideas (pipes were dropped, file-level bindings were deferred).

### 1. Functions and modules in SQL

**M:** What do you think sql with functions and modules would look like?

**Claude:** Probably less like a new language and more like SQL that finally treats queries as values. The main change: functions can take tables and return tables, and modules give you namespaces and imports, the way a codebase has them instead of a pile of views. Here's a rough sketch:

```sql
module billing;

import core.users (active_users);

-- a function that takes a table: works on any
-- table that has these columns (structural typing)
fn latest(t: table{id, updated_at}) -> table =
  from t
  |> qualify row_number() over
       (partition by id order by updated_at desc) = 1;

export fn revenue(start date, stop date) -> table =
  from latest(orders)
  |> where placed_at between start and stop
  |> join active_users() using (user_id)
  |> aggregate sum(total) as revenue
     group by region;
```

Then someone else's code would just call it:

```sql
import billing (revenue);
select * from revenue('2026-01-01', '2026-12-01');
```

What I think matters most:

- **Functions get inlined like macros, not run as black boxes.** That's the catch. In Postgres, PL/pgSQL functions are optimizer fences. Plain SQL-language functions can be inlined, but only sometimes. For this to work, the planner has to see through every function call, or composing them hurts performance.
- **Relation-polymorphic functions.** `latest(t)` working on any table with `id` and `updated_at` is the real win. Today you'd copy and paste that window-function pattern into every query.
- **Pipe syntax.** Writing top-to-bottom (`from |> where |> join`) makes it much easier to pull out a piece of a query as its own function. Standard SQL's `SELECT`-first order fights you on this.
- **Code lives in files, not in the catalog.** Modules would be versioned in git and resolved at compile time. Today, functions are database objects you manage with migrations, which is why most people avoid them.

A lot of this already exists in pieces. dbt is the poor man's version: Jinja macros and `ref()` stand in for functions and imports. PRQL and Malloy both compile down to SQL and have real functions and composition. Google's pipe syntax in BigQuery is the closest thing in a mainstream engine. Nobody has put together a typed module system that also guarantees inlining, though. The hard part is deciding what a function's return schema is when its input is generic. That's where it turns into a type-systems problem instead of a syntax problem.

### 2. Schema as ground truth, keep select, CTEs in other files

**M:** What if I start with a ground truth schema and that feeds into the type system. I want to keep the select syntax. I think pipes are ugly. Really I just want to be able to put a with statement in a different file, I think

**Claude:** That's a much smaller, more buildable idea, and I think it's the right size. Your schema DDL is the type system. Each file exports named CTEs. A compiler stitches them into one plain SQL query, so the database never knows modules existed.

```sql
-- schema.sql (ground truth)
create table users (
  id bigint primary key,
  email text not null,
  deleted_at timestamptz
);
create table orders (
  id bigint primary key,
  user_id bigint not null references users,
  total numeric not null
);
```

```sql
-- lib/users.sql
export with active_users as (
  select id, email from users
  where deleted_at is null
);
```

```sql
-- reports/revenue.sql
import active_users from '../lib/users.sql';

select u.email, sum(o.total) as revenue
from orders o
join active_users u on u.id = o.user_id
group by u.email;
```

The compiler resolves imports, puts `with active_users as (...)` at the top, and outputs standard SQL. Because it knows the schema, it can infer that `active_users` is `{id bigint not null, email text not null}`. So a typo like `u.emial` in the report is caught at compile time, and an editor could autocomplete through imports.

What you'd have to work out:

- **Transitive imports.** If `active_users` imports another CTE, you need a dependency graph, topological ordering, deduplication when two imports share a dependency, and `import x as y` for name clashes.
- **Nullability inference.** This is the hardest part of the types. A left join makes the right side's columns nullable, and `coalesce` makes them non-null again. If you skip it, your types are only half right.
- **Materialization.** Postgres 12+ inlines a CTE only when it's referenced once and has no side effects. If imported CTEs get reused a lot, emit `not materialized` (or subqueries) so they don't turn into optimizer fences.
- **Parameters.** Sooner or later you'll want `active_users(since date)`. That's the point where you've added functions, so decide early whether you want that.

Prior art worth looking at: sqlc already treats `schema.sql` as ground truth and infers query result types, though it generates app code rather than composing queries. SQLMesh does column-level lineage on real parsed SQL. Both use parsers you could borrow. sqlglot (Python) would make a prototype of this a weekend project: parse the DDL, resolve imports, qualify columns, and type the output.

Want me to sketch that prototype?

### 3. Parameterized functions, nested queries unless repeated

**M:** Okay, say I want to parameterize active users, that's still ultimately inlineable. What if they don't actually output with statements, but instead nested queries, unless they're referenced multiple times (with the same inputs).

**Claude:** Yes, that works, and it's basically macro expansion with common subexpression elimination. Each call site gets its arguments substituted and is expanded inline as a subquery. If the same call appears twice with structurally identical arguments, you lift it into a CTE.

```sql
-- lib/users.sql
export fn active_users(since timestamptz) as (
  select id, email from users
  where deleted_at is null
    and last_seen_at >= $since
);
```

```sql
-- call site
select u.email, sum(o.total)
from orders o
join active_users(now() - interval '30 days') u
  on u.id = o.user_id
group by u.email;
```

```sql
-- compiled output
select u.email, sum(o.total)
from orders o
join (
  select id, email from users
  where deleted_at is null
    and last_seen_at >= now() - interval '30 days'
) u on u.id = o.user_id
group by u.email;
```

Where it gets tricky:

- **Hygiene.** Substitute on the AST, not as text, and give parameters a sigil (`$since`). Otherwise a parameter called `since` collides with a column called `since`, the same name-capture bug C macros have.
- **What counts as "same inputs."** Comparing normalized ASTs works for literals and bind parameters. Volatile functions break it: two calls that each use `random()` can't share a result. Your compiler needs a list of which functions are volatile. Postgres already sorts functions into immutable, stable and volatile, so you can borrow that.
- **Outer-scope arguments.** If someone passes a column from the enclosing query, `active_users(o.placed_at)`, it's no longer a plain subquery. It becomes `join lateral`, and it can't be lifted into a CTE because it depends on each row. You can ban that or support it, but decide on purpose.
- **Lifting isn't always a win.** In Postgres 12+, a CTE referenced twice is materialized by default. Materializing stops the planner from pushing each call site's filters down into it, so two inline copies are sometimes faster. SQL Server never materializes CTEs, so lifting there only makes the output easier to read. My take: lift for deduplication and readability, but emit `not materialized` by default, and let the author write `materialized` when they actually want it computed once.

Typing stays simple. The output columns depend on the parameter types, not their values, so you check arguments against declared types at the call site and the return type is fixed. The schema still drives all of it.

The nice part is that the compiled output is plain, readable SQL that a DBA could debug without ever seeing your tool. That's a real advantage over dbt.

### 4. A language server

**M:** What about writing a language server?

**Claude:** A language server is where this idea starts to beat dbt. Since the schema is your type system, the editor can know the shape of every row, through imports and function calls. The compiler logic is the same either way; the LSP is a thin layer on top of it, as long as you design the compiler for it from day one.

Features, in order of value:

1. **Diagnostics:** unknown columns, wrong argument types, missing imports, ambiguous names.
2. **Hover:** show the inferred row type, e.g. `active_users(since timestamptz) → {id bigint!, email text!}`.
3. **Go to definition:** jump from a call site into the function's file, and from a table name into `schema.sql`.
4. **"Show compiled SQL":** a custom command that opens the expanded output in a side panel. For a macro system this is the feature people use most, because it shows exactly what will run.
5. **Completion and signature help:** columns after `u.`, functions with their parameter lists.
6. **Find references and rename:** easy once symbol resolution exists.

Where the hard parts are:

- **Error-tolerant parsing.** While you're typing, the SQL is almost always broken (`select u. from ...`), and a strict parser gives up on the whole file. I'd fork tree-sitter-sql and add `import`, `export fn` and `$params`. You get incremental parsing that keeps going past errors, plus free syntax highlighting in Neovim, Zed and Helix. sqlglot is good for the compiler but recovers poorly from errors.
- **Completing columns in `select`.** The cursor is in the `select` list but the tables come later, in `from`, so you have to parse the whole statement and resolve names from `from`, even when it's after the cursor or half-written. If there's no `from` yet, fall back to suggesting every column, qualified by table. (This is the one real argument for pipes. You can work around it, though.)
- **Incremental recomputation.** Cache per file: parse, then resolve imports, then type-check, and only redo the files downstream of an edit. rust-analyzer's Salsa design is the reference, but a dependency graph plus per-file caching is enough for this scale.
- **Spans everywhere.** Every AST node needs source positions, and errors must be collected, not thrown, so you can report ten diagnostics instead of stopping at the first. This is painful to add later, so put it in the compiler from the start.

Stack options:

- **TypeScript** with `vscode-languageserver` is the shortest path to VS Code and works in other editors too.
- **Rust** with `tower-lsp` (plus Salsa if you want it) is faster, and tree-sitter is native to it.
- **Python** with `pygls` and sqlglot gives the fastest prototype, but it gets slow on larger projects.

For a first version I'd ship diagnostics, hover, go to definition and compiled SQL, and leave completion for v2. Those four already make it feel like a real language. Completion is the most work to get right, and you'll understand your name resolution better once the first four are in place.

### 5. From-first ordering

**M:** What if I literally just let your write from first?

**Claude:** Yes, and it's a clean fix. You keep the `select` keyword; it just moves to where it's actually evaluated. Completion works because the tables are in scope before you start typing columns. DuckDB already supports this (`from users select id, email`), and C# LINQ put `from` first for exactly this reason: IntelliSense.

```sql
from orders o
join active_users(now() - interval '30 days') u
  on u.id = o.user_id
where o.total > 0
group by u.email
select u.email, sum(o.total) as revenue
order by revenue desc;
```

The compiler just moves clauses back into standard order, so the output is still plain SQL.

A few choices to make:

- **Allow both orders.** A statement starting with `from` is unambiguous, so existing `select ... from` queries still work. A formatter can enforce one style per project if you want consistency.
- **Put `select` after `having`.** That's SQL's real evaluation order: from, where, group by, having, select, order by, limit. The way it reads then matches how it runs, and `order by revenue` referencing a `select` alias looks natural instead of magic.
- **Scoping stays SQL's.** Reading top-down, people may expect a `select` alias to be usable in a later clause, or in `where` if they put `select` earlier. Standard SQL doesn't allow that. You can match standard SQL and give a clear error message, or go the DuckDB route and allow aliases everywhere, with the compiler expanding them. That's a small extension, but it changes the semantics, so pick one on purpose.

This also makes function bodies read better: `fn active_users($since) as (from users where ... select id, email)` reads source, filter, shape, the same way the data flows.

### 6. Example queries with composition and from-first

**M:** okay show me some example queries, with composition and reordered select <-> from

**Claude:** Here's a small project: a schema, two library files, and three reports. Between them they cover nesting, one function calling another, the same function called with different arguments, and a call repeated with the same arguments. _(The full code from this answer is reproduced in Worked examples above, as examples 1 to 3.)_

Notes from that answer:

- In report 1, the compiler turned the string literals into `date '...'` because the parameters are declared as `date`.
- In report 2 (month over month), hovering `prev.spend` would show `numeric?`, because the left join makes it nullable. Hovering `prev_spend` would show `numeric!`, because `coalesce` makes it non-null again.
- Report 3 (spend share) is the case where the author might actually want `materialized`, since computing the aggregate once and scanning it twice beats running it twice. That's a good argument for allowing an annotation at the call site, something like `spend_by_user(...) materialized`, so the person who knows the data makes that call, not the compiler.

### 7. Not materialized by default, with an explicit binding

**M:** What if it's by default not materialized, but you can create an assignment

something like: `materialized_spend as materialized spend_by_user('2026-11-01', '2026-12-01')`

open to suggestions on syntax

**Claude:** I like it. Then the compiler only ever does safe things (inline, or dedupe as `not materialized`), and computing something once is always the author's explicit choice.

On syntax, I'd extend `with` instead of adding a new keyword. Postgres already puts `materialized` in exactly that spot (`with x as materialized (...)`), so you only need one change: let the body of a `with` be a bare function call.

```sql
import spend_by_user from '../lib/orders.sql';

with nov as materialized spend_by_user('2026-11-01', '2026-12-01')

from nov s
cross join (
  from nov
  select sum(spend) as total
) t
select s.user_id, s.spend / t.total as share
order by share desc;
```

That maps one-to-one onto Postgres:

```sql
with nov as materialized (
  select o.user_id, sum(o.total) as spend, count(*) as order_count
  from (/* paid_orders, inlined */) o
  group by o.user_id
)
select s.user_id, s.spend / t.total as share
from nov s
cross join (select sum(spend) as total from nov) t
order by share desc;
```

What you get from reusing `with`:

- **One binding construct with a modifier.** Plain `with nov as spend_by_user(...)` is just a name and gets inlined. `as materialized` computes it once. CTEs the compiler creates and CTEs the user writes compile to the same thing.
- **No new syntax to learn,** and anyone reading the compiled output sees exactly what they wrote.

If you'd rather bindings look different from CTEs, `let nov = materialized spend_by_user(...)` reads well too. But then you have two ways to name a subquery, and people will ask which one to use.

Semantics to settle:

- **Scope is one statement.** A materialized CTE only lives for one query. If someone wants a binding shared across several statements in a file, that's really a temp table, with transactions and side effects. Keep it out, or make it a separate, explicit construct.
- **Allow materializing a binding used only once.** It looks pointless, but forcing an optimizer fence is a real tool for fixing a bad query plan. At most, show a hint about it, not an error.
- **Duplicate calls next to a binding.** If the query has `nov` and also calls `spend_by_user` again with the same arguments, the LSP should suggest using `nov` instead of the compiler silently merging them. Silent merging would quietly change what gets materialized.
- **Dialects.** Postgres and SQLite (3.35+) support `materialized` directly. SQL Server and others don't, so the compiler should give a clear error for those targets rather than quietly dropping the keyword.

### 8. File-scoped bindings shared across exports

**M:** Yeah, for multiple exports in a file, they share the materialized assignments as if the other exports weren't there. They are scoped to a file. What do you think of that?

**Claude:** I think it's a good rule. Definitions are scoped to the file, but evaluation happens per statement: a binding is materialized inside each compiled query that ends up using it. That gets you module-level sharing without the temp-table problem, since nothing outlives a single query. It works like a module-level constant in JS that gets recomputed for each request.

```sql
-- reports/november.sql
import spend_by_user from '../lib/orders.sql';

with nov as materialized
  spend_by_user('2026-11-01', '2026-12-01');

export fn top_spenders($n int) as (
  from nov
  select user_id, spend
  order by spend desc
  limit $n
);

export fn spend_share() as (
  from nov s
  cross join (from nov select sum(spend) as total) t
  select s.user_id, s.spend / t.total as share
);
```

Rules I'd pin down:

- **Bindings can't reference function parameters.** That keeps them independent of any call, so they can always be moved to the top `with` of the final statement, however deeply the function using them gets inlined. If it needs `$n`, it belongs inside the function.
- **One copy per statement, merged by definition.** "As if the other exports weren't there" should apply across separate queries, not within one. If a query uses both `top_spenders(10)` and `spend_share()`, `nov` is the same binding with the same inputs, so materialize it once. Two copies would be strictly worse.
- **Prefix names by file.** If two files each define their own `nov`, they're different bindings. Emit `november__nov` and `other__nov` so they never collide or get merged by accident.
- **Emit only what's used.** A query that uses only `top_spenders` shouldn't get unrelated bindings from the file.
- **Bindings are private by default.** Exports are functions. If someone wants to share `nov`, they write `export fn nov() as (from nov select *)` and get the same thing explicitly.

Two things to watch:

- **Hidden cost for callers.** Someone importing `spend_share()` doesn't know it creates an optimizer fence, and their filters won't push down into `nov`. Hover in the LSP should show "materializes: nov", and "show compiled SQL" makes it obvious.
- **Two meanings of `with`.** A file-level `with ... ;` and a statement-level `with ... from` look almost the same, and the only difference is a semicolon. That's easy to misread. Requiring file-level bindings to come before any `export`, or giving them their own keyword (`let` makes sense here), would remove the ambiguity.

That second point actually makes the earlier `let` idea look better: `with` for statement-level bindings, which stays standard SQL, and `let` for file-level bindings, which only exist in your language.

### 9. Bindings only inside function bodies (for now)

**M:** Okay, lets not do that for now. maybe they just start with being defined as with statements inside of a fn?

**Claude:** Yes, start there. It's plain SQL scoping and needs no new rules. A function body is just a query, and a query can begin with `with`:

```sql
-- lib/reports.sql
import spend_by_user from './orders.sql';

export fn spend_share($start date, $stop date) as (
  with s as materialized spend_by_user($start, $stop)
  from s
  cross join (from s select sum(spend) as total) t
  select s.user_id, s.spend / t.total as share
);
```

Why this works well:

- **Nothing needs hoisting.** Postgres allows `with` inside a subquery, so when the function is inlined, its CTE goes along with it: `join (with s as materialized (...) select ...) x`. The binding stays local in the compiled SQL too.
- **Bindings can use parameters.** Since they live inside the function, `with s as materialized spend_by_user($start, $stop)` just works. That restriction from the file-level version is gone.
- **Easy to extend later.** If you want sharing across exports, file-level bindings can be added on top without breaking existing code.

One interaction to handle: if the same function call shows up twice with the same arguments and the compiler dedupes it into a `not materialized` CTE, Postgres inlines it into both places, and the inner materialized `s` gets computed twice. A simple rule fixes it: when the compiler lifts a call whose body contains a materialized binding, it lifts it as `materialized` too, so the author's "compute this once" still holds.

### 10. Recap

**M:** makes sense

**Claude:** The design holds together now. Here's what you've settled:

- `schema.sql` is the ground truth for types.
- Files export parameterized `fn`s, and `import` brings them in.
- `from`-first ordering is optional, and `select` sits where it's evaluated.
- Every call is inlined as a subquery, and calls repeated with the same arguments are deduped as `not materialized` CTEs.
- `with ... as materialized` inside a function body is the explicit way to compute something once.

Want me to write this up as a short spec, or build a small sqlglot prototype that compiles the examples above?

### 11. Tradeoffs of sqlparser-rs

**M:** What are the tradeoffs of using the rust library?

**Claude:** I'm assuming you mean sqlparser-rs (now `datafusion-sqlparser-rs`), the main SQL parser for Rust. The short version: it's a solid, fast parser, but it's only a parser. With sqlglot you'd get the semantic layer for free; with sqlparser-rs you'd write it yourself.

What's good about it:

- **Mature and widely used.** It's the parser behind DataFusion, Polars, PRQL, ParadeDB and others, so its handling of Postgres syntax has been tested a lot in practice.
- **Extensible through dialects.** You can write a custom `Dialect` with hooks for parsing statements and expressions. That's a reasonable place to add `import`, `export fn` and `$params` without forking the whole parser.
- **Prints SQL back out.** An AST can be turned back into SQL text with a plain `to_string()`, which covers most of what your compiler needs for output.
- **Fits a Rust LSP.** It works naturally with tower-lsp and tree-sitter in one binary, and exhaustive `match` statements catch cases you forgot when you add new node types.

What's hard:

- **No semantic analysis.** There's no column qualification, scope resolution, schema awareness or type inference. sqlglot's `qualify` and `annotate_types` give you a first version of your type checker; here you'd build all of it. That said, the type checker is the heart of your project, so owning it isn't all bad.
- **Spans are incomplete.** Source spans arrived in 0.53.0, but the README itself warns that the feature is still a work in progress and many nodes report missing or inaccurate spans. For an LSP, spans are what diagnostics, hover and go-to-definition are built on.
- **No error recovery.** `parse_sql` returns a `Result` and stops at the first error. That's fine for a compiler but bad for an editor, where the file is broken most of the time you're typing. You'd probably end up running tree-sitter for the editor and sqlparser-rs for compiling: two grammars for your custom syntax to keep in sync.
- **The API changes a lot.** The AST is large and changes from release to release. The maintainers say some breaking changes are inevitable while spans are being added, so expect your pattern matches to break when you upgrade.
- **Slower to prototype in.** AST rewriting (substitution, inlining, deduping) involves a lot of cloning and taking ownership in Rust, compared with a few lines in Python.

How I'd sequence it: validate the design in sqlglot first. Inlining, dedupe rules and nullability are where your open questions are, and Python lets you change your mind cheaply. If it holds up and you want a real LSP, I'd skip sqlparser-rs and write your own parser in Rust in the rust-analyzer style: a lossless syntax tree (the `rowan` crate) with error recovery built in. Your syntax has drifted far enough from standard SQL that one parser for both the editor and the compiler beats keeping two in sync.

### 12. tower-lsp, and what sqlglot does

**M:** Oh, sorry, I was thinking of the rust lsp that you mentioned earlier, tower-lsp. What does sqlglot do? I don't really know that much about this area of things

**Claude:** No worries. Here are both.

**tower-lsp.** It handles the protocol plumbing: reading JSON-RPC messages over stdin, routing them, and sending responses. You implement a trait with one async method per feature (`hover`, `completion`, `goto_definition`) and return results. It's the least boilerplate option in Rust.

Tradeoffs:

- **The original is unmaintained.** As of October 2025 it had seen no active development, with its last commit in January 2024. A community fork, tower-lsp-server, was created in response, and Oxc and Biome use it. If you go this route, use the fork.
- **Async makes state handling harder.** Requests can be handled at the same time, so a hover can run while an edit is still being applied. Your document state needs locks, and you have to think about ordering.
- **The alternative is `lsp-server`,** the crate rust-analyzer uses. It's a plain synchronous loop where you dispatch each message yourself. That's more boilerplate, but you control ordering and cancellation, and it's easier to reason about.

Honestly, this choice matters least. Either way it's a few hundred lines of glue. The real work is the analysis engine behind it.

**sqlglot.** It's a Python library that understands SQL as a structured tree instead of text. It does four things relevant to you:

1. **Parsing:** SQL text becomes an AST, a tree where `select`, `join`, `where` and each column reference are nodes you can inspect and change.
2. **Generating:** the tree turns back into SQL, in any of a couple dozen dialects. Its best-known use is converting Spark SQL into Postgres or similar.
3. **Optimizer passes,** the part you'd use most:
   - `qualify`: you give it a schema, and it attaches the right table to every column, expands `select *`, resolves aliases, and errors on columns that don't exist. That's your "unknown column" diagnostic.
   - `annotate_types`: infers the type of every expression from the schema. That's your hover types.
   - Rewrite rules like `merge_subqueries` and `eliminate_ctes`, which are close to your inlining logic.
4. **Lineage:** traces which source columns feed each output column.

For your project, the prototype would look like this: extend its parser for `import`, `fn` and `$params`. Load `schema.sql`. Swap each call node for the function's body with arguments substituted. Run `qualify` and `annotate_types` for errors and types. Call `.sql(dialect="postgres")` for output. You'd write the import resolver and the inlining; sqlglot covers most of the rest.

What it won't give you: nullability tracking (its types don't say whether a value can be null), recovery from syntax errors for an editor, or speed on big projects. That's why it's good for proving the design works but not for the final LSP.

### 13. Packaging, distribution and codegen

**M:** Okay, so how would I package and distribute this? Seems like a vscode plugin. I kind of want to be able to generate python or typescript functions directly from these functions, typed inputs and outputs

**Claude:** Think of it as one binary with several jobs, and the VS Code extension as a thin wrapper around it. That's how Ruff, Biome and esbuild are distributed, and it's a strong argument for writing the core in Rust. _(The full answer is captured in the Codegen and Packaging and distribution sections above, including the Python and TypeScript examples.)_

Key points from that answer:

- One CLI binary: `check`, `build`, `gen`, `lsp`. Distributed through npm (platform-specific optional dependencies), PyPI (maturin wheels), GitHub releases and Homebrew (`cargo-dist`).
- A thin VS Code extension using `vscode-languageclient`, with a TextMate grammar, per-platform packages (`vsce package --target`), published to the Marketplace and Open VSX. Neovim, Zed and Helix point at `tool lsp`.
- A project file like `tool.toml` for the schema path, dialect, source folders and codegen targets.
- Codegen like sqlc: exported parameters become bind parameters, never interpolated. Placeholder syntax is per driver (asyncpg and node-postgres use `$1`, psycopg uses `%s`). node-postgres returns `bigint` and `numeric` as strings by default, and Python maps `numeric` to `Decimal`; allow overrides. Nullable columns become `Optional[...]` or `| null`, so wrong inference makes the types lie.
- Prior art to read: sqlc's plugin system and PgTyped.

### 14. This spec

**M:** Can you write out a complete spec for a starting point that I can take else where? Include this whole conversation with the back and forth, I don't really want to lose any context, I just want to continue this conversation on the claude code side

**Claude:** This document.
