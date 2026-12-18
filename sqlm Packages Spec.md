# sqlm Packages Spec

Dec 6, 2026 · @M · Updated Dec 18, 2026

## Overview

In version 1, a package is a GitHub repository with an `sqlm.toml` at its root, pinned by an exact git tag (any tag name). Your project points at the repo in its own `sqlm.toml`. sqlm fetches that tag, reads the package's manifest, and makes its exported modules importable by package name. There is no version resolution and no registry yet; both come later.

Packages work because of three things sqlm already has:

- **Row-polymorphic table parameters** let a package's functions work on any user table that has the required columns.
- **Inlining at compile time** means nothing gets installed in the database: no `create function`, no extensions, no DBA sign-off. A package is just SQL source.
- **Structural row types** let values pass between packages and package versions without conversion.

The package manager takes its model from npm and uv:

- **From npm:** an `exports` map that defines a package's public API apart from its file layout, and nested dependencies, so two packages can depend on different versions of a third.
- **From uv:** separating a dependency's name from where it comes from (like `[tool.uv.sources]`), git dependencies pinned to a tag, a committed lockfile with hashes, a global cache shared across projects, and the `add` / `remove` / `sync` command set.

The first real package will be `pg`, the Postgres dialect package: typed signatures for every Postgres built-in, generated from the catalog (see the sqlm pg Package Spec). `sqlm_utils` follows, in its own repo.

## Decisions so far

Confirmed:

| Area                        | Decision                                                                                                                                                                                                                                                        |
| --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| What a package is           | A GitHub repo with an `sqlm.toml` at its root                                                                                                                                                                                                                   |
| Where packages come from    | Only `sqlm.toml` names the source (git now, a registry later). Source files import by package name, so switching sources never touches imports                                                                                                                  |
| Versions                    | An exact git tag per dependency. Any tag name works; it need not match the manifest's `version`. No ranges, no resolution                                                                                                                                       |
| Package names               | Flat names (`sqlm_utils`, `sqlm-utils` — hyphens are allowed) in v1. Scoped names (`@scope/name`) come later, but the import rule for them is fixed now: a specifier starting with `@` takes its first two segments as the package name                                                            |
| Path dependencies           | `name = { path = "../dir" }` points at a local package, imported by its key. It must be outside the project. Read live from disk; never hashed                                                                                                                  |
| Relative imports            | `./` and `../` imports must stay inside the importing project's or package's root                                                                                                                                                                               |
| Multiple versions           | At most one version of a package in your own `sqlm.toml`. Transitive dependencies may use other versions; each is inlined separately                                                                                                                            |
| Lockfile                    | `sqlm.lock` pins the commit SHA and a content hash for every git package. Fetching uses the SHA, not the tag. Lock entries refer to each other by commit                                                                                                         |
| Content hash                | Covers `sqlm.toml` plus every `.sqlm` file in the package tree. No `include` field in v1                                                                                                                                                                        |
| Editions                    | Every package declares a year-based `edition` (e.g. `"2026"`) for the sqlm language version it's written in. Optional for projects, defaulting to the compiler's newest edition                                                                                 |
| Public API                  | An exports map in the package's `sqlm.toml` lists the importable modules. There's no `internal/` folder convention                                                                                                                                              |
| Package root and re-exports | `"."` in the exports map is the package root, imported as `from 'pkg' import x`. Modules re-export items with `from './file.sqlm' export x;`. No `export *` and no re-exporting from dependencies in v1                                                         |
| Package exports             | Dependencies export `fn`, `expr`, `extern`, and `extern type` declarations. A `query` or `mut` in any module reachable from `[package.exports]` is an error in v1 (unreferenced `tests/` or `examples/` files in the repo are allowed). Exportable `query`/`mut` (e.g. a shared `enqueue` from a job-queue package) may come later |
| Project keys in a package   | A package's `sqlm.toml` may also hold project keys (`schema`, `sources`, `[[gen]]`) for its own development. They're ignored when it's used as a dependency. `[table_bindings]` in a dependency is ignored with a warning                                         |
| Required tables             | Packages declare the tables they need with `requires table`. Requirements bubble up to the root project, which binds them. Extra columns on the real table stay hidden inside the package; two packages requiring the same table share one global binding in v1 |
| Required table scope        | Declarations live in one file named by `[package] requires` and are visible package-wide, like `schema.sql` in a project. A package is type-checked only against its own declarations, never the consumer's schema                                              |
| Type compatibility          | Exact match, except that length and precision modifiers are ignored, `varchar` satisfies `text`, and a domain counts as its base type                                                                                                                           |
| Built-ins                   | Database functions come from dialect packages (`pg`), as `extern` signatures. Safe built-ins for the configured `dialect` are in scope globally; `pg/unsafe` requires an explicit import. Recent `pg` major versions are bundled in the binary as offline defaults (overridable via `[dependencies]`). Grammar, base types, casts and codegen live in the compiler, per dialect. See Built-ins and dialects |
| Standard aggregates         | `count`, `sum`, `avg`, `min`, `max` are in scope globally like all other safe dialect built-ins; their signatures come from the active dialect package                                                                                                                                                        |
| Dialect package versions    | Each package uses its `dialect_version` (bundled) or pins its own `pg`. The root's active `pg` (from `[dependencies]` if overridden, else bundled) stands for the target database; every `extern` call site a package makes is re-resolved against it and must match return type, nullability/strictness, and volatility |
| Built-ins before `pg`       | Dependencies follow the project rule (unknown calls typed `unknown`), minus the pg spec's unsafe functions                                                                                                                                                     |
| LSP fetching                | `sqlm lsp` never hits the network. It reads only from the local cache and surfaces a diagnostic/hint to run `sqlm sync` if a declared dependency is not downloaded locally                                                                                      |
| Licensing                   | Packages declare a license in the manifest. Official packages use MIT or Apache, since package SQL is copied into users' compiled output                                                                                                                        |
| Compiled-SQL diff on update | Wanted, in a later phase                                                                                                                                                                                                                                        |

Still exploring: a portable `std` layer of functions every database has but spells differently (see Open questions).

## Package manifest

A repo becomes a package when its root `sqlm.toml` has a `[package]` section. The same file can also hold `[dependencies]`, since packages can depend on other packages.

```toml
# sqlm_utils/sqlm.toml
[package]
name = "sqlm_utils"
version = "0.3.1"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
min_versions = { postgres = "12" }

[package.exports]
"."       = "src/lib.sqlm"
"dedupe"  = "src/dedupe.sqlm"
"windows" = "src/analytics/windows.sqlm"

[dependencies]
sqlm_dates = { git = "https://github.com/mostlind/sqlm_dates", tag = "v0.1.0" }
```

| Field               | Required | Meaning                                                                                                                     |
| ------------------- | -------- | --------------------------------------------------------------------------------------------------------------------------- |
| `name`              | yes      | Must equal the key the consumer uses in `[dependencies]`                                                                    |
| `version`           | yes      | Semver. Recorded in the lockfile and shown by `sqlm tree`. Need not match the git tag                                       |
| `edition`           | yes      | sqlm language version the package is written in                                                                             |
| `license`           | yes      | SPDX identifier                                                                                                             |
| `dialects`          | yes      | Dialects the package supports; checked against the project's dialect                                                        |
| `min_versions`      | no       | Minimum database version per dialect (`materialized` CTEs need Postgres 12+). Checked against the root's `pg` major version |
| `requires`          | no       | The file holding the package's `requires table` declarations. Needed only if the package references tables                  |
| `[package.exports]` | yes      | Map of import subpath to file. `"."` is the package root                                                                    |

The same `sqlm.toml` can also hold project keys (`schema`, `sources`, `[[gen]]`) so the author can develop and test the package as a project. Those keys are ignored when the package is used as a dependency. `[table_bindings]` in a dependency is ignored with a warning, since only the root project binds tables.

Exports rules:

- Consumers import `<package>` for the root (`"."`) or `<package>/<subpath>`, e.g. `sqlm_utils/dedupe`. Only mapped files are importable. Importing an unmapped file is an error, even if the file exists.
- The map hides file layout, so files can move without breaking consumers.
- Files inside a package import each other freely, using relative paths. A relative import can't leave the package root.
- A `query` or `mut` in any module reachable from `[package.exports]` is an error in v1, exported or not. Unreferenced `tests/` or `examples/` files (used when developing the package as a project) are not loaded when consuming the package and may contain `query`/`mut`.
- The exported items of mapped files, including re-exports, are the package's public API. Later semver checks diff exactly this surface.

### Root module and re-exports

The `"."` entry is the package root, imported by bare package name: `from 'sqlm_utils' import latest;`. A small package can export only `"."`. A package without a `"."` entry can't be imported by bare name, and the error lists its subpaths. The convention follows npm's `exports` map.

The root usually collects items from other files with re-exports:

```sql
-- sqlm_utils/src/lib.sqlm
from './dedupe.sqlm' export latest, dedupe_by;
from './analytics/windows.sqlm' export rolling_avg as rolling_mean;
```

- `from '<path>' export a, b as c;` mirrors `from ... import`. Re-exported items need no wrapper function.
- Re-exports work in any module, not only the root.
- Two exports with the same name in one module are a compile error; `as` resolves it.
- **One definition, many paths.** An item reachable as both `sqlm_utils` and `sqlm_utils/dedupe` is the same function. Deduplication merges identical calls to it whichever path they were imported through, since they resolve to the same definition. Go-to-definition points at the original.
- **Names follow the importer.** Hover and errors use the name in scope at the call site (`rolling_mean`), with a note naming the original (`re-exported from rolling_avg in analytics/windows.sqlm`). In compiled SQL, generated CTE names use the original `fn` name, and calls to an `extern` always emit the original `extern` name even when imported under an `as` alias.
- Re-exported items count as public API for semver checks.
- The language server's auto-import suggests the shortest path an item is reachable from, preferring the root.

## Declaring dependencies and importing from them

A dependency is a key, a git URL and an exact tag. The key is the name used in imports.

```toml
# your project's sqlm.toml
[dependencies]
sqlm_utils  = { git = "https://github.com/mostlind/sqlm_utils", tag = "v0.3.1" }
sqlm_stripe = { git = "git@github.com:acme/sqlm_stripe.git", tag = "v0.2.0" }
```

```sql
-- reports.sqlm
from 'sqlm_utils' import latest, rolling_mean;     -- package root (".")
from 'sqlm_utils/windows' import session_gaps;     -- subpath
from 'sqlm_stripe/revenue' import revenue_by_day;
from './entries.sqlm' import entries_by_user;       -- local file
```

Import resolution:

- A specifier starting with `./` or `../` is a local file. It must resolve inside the importing project's root (the folder holding its `sqlm.toml`) or, in a package, inside the package root. This applies to projects too: a project file can't import `../../elsewhere.sqlm`. To share code from outside the project, make it a path dependency.
- A specifier starting with `@` is a scoped package name: its first two segments are the name (`@sqlm/job-queue/enqueue` is package `@sqlm/job-queue`, subpath `enqueue`). Scoped names arrive in a later phase, but the rule is reserved now so that adding them never changes how existing imports parse.
- A bare package name, `<package>`, resolves to that package's `"."` export.
- `<package>/<subpath>` resolves to that subpath in the package's exports map.
- `<package>` must be a key in the importing project's or package's own `[dependencies]`.
- Inside a package, bare specifiers resolve against that package's own dependencies, not the root project's. That's what lets two packages use different versions of a third.
- `tag` is the only version field in v1, and any tag name works. `rev`, `branch` and semver ranges are later phases.

### Path dependencies

A dependency can point at a local folder instead of a git repo. Its key becomes the import name, so a long relative path turns into a short one:

```toml
[dependencies]
sqlm_utils = { path = "../sqlm_utils" }            # a package checked out next to the project
billing    = { path = "../../shared/sql/billing" }
```

```sql
from 'billing' import invoices_by_month;   -- instead of '../../shared/sql/billing/...'
```

- The folder must contain an `sqlm.toml` with a `[package]` section. It's a full package: its exports map, its own dependencies and its requires file all apply.
- The folder must be outside the project root. Otherwise its files would be both project sources and package modules.
- Uses: developing a package next to a project, sharing modules across projects in a monorepo, and giving a deeply nested folder a short import name.
- Path dependencies are read live from disk. `sqlm.lock` records them by path, with no commit or content hash.
- A package fetched from git can't have path dependencies, since the path wouldn't exist on the consumer's machine. Fetching one that does is an error.

## Fetching and the lockfile

With no lockfile, sqlm fetches each tag and records what it got. With a lockfile, it fetches exactly the recorded commits and checks their hashes.

Fetching a dependency without a lockfile entry:

1. Resolve the tag to a commit with `git ls-remote <url> refs/tags/<tag>`. A missing tag is an error.
2. Download that commit (a GitHub tarball is faster than a clone; fall back to a shallow `git fetch` for other hosts).
3. Read the package's `sqlm.toml`. Check that `name` equals the dependency key, `edition` is supported by this compiler, and `dialects` includes the project's dialect.
4. Compute the content hash.
5. Collect its `requires table` declarations and its own `[dependencies]`, and repeat for each dependency.
6. Write a lockfile entry and store the files in the cache.

With a lockfile entry: fetch by commit SHA, recompute the hash, and fail if it differs. A deleted or moved tag doesn't break a locked build, as long as the commit still exists.

```toml
# sqlm.lock (generated; commit it)
version = 1

[[package]]
name = "sqlm_utils"
version = "0.3.1"
source = "git+https://github.com/mostlind/sqlm_utils"
tag = "v0.3.1"
commit = "9f2c4e1d..."
hash = "sha256-3b7a..."
dependencies = ["sqlm_dates 0.1.0 a81b07c2"]

[[package]]
name = "sqlm_dates"
version = "0.1.0"
source = "git+https://github.com/mostlind/sqlm_dates"
tag = "v0.1.0"
commit = "a81b07c2..."
hash = "sha256-91fe..."
```

**Dependency references.** A lock entry names each dependency by name, version and short commit. The commit is what makes it unique: since any tag works, two tags (or a fork) can point at different commits whose manifests both say `0.3.1`.

**Content hash.** SHA-256 over `sqlm.toml` plus every `.sqlm` file in the package tree, sorted by path. Each file contributes its relative path, a NUL byte, its byte length and its bytes. Line endings are normalized to LF first, so checkouts on Windows hash the same. The hash is computed from the file tree alone, without parsing anything. It covers every file an import could reach, so no future edition or import syntax can change what a given commit hashes to. Edits to a README or other non-`.sqlm` files don't change it.

**Cache.** Packages live in `~/.cache/sqlm/packages/<commit>/`, shared across projects. A later `sqlm vendor` can copy them into the repo for offline builds.

**Private repos.** Fetching goes through the user's own git credentials (SSH keys, a credential helper, or `GITHUB_TOKEN` for tarballs). Company-internal packages work without any registry auth.

## Required tables

A package that models a known schema (Stripe, Shopify, Segment, Fivetran connector tables) declares the tables it needs. Its functions reference them by name, and sqlm checks the user's real schema against the declaration structurally.

```sql
-- sqlm_stripe/src/requires.sqlm  (named by [package] requires)
requires table stripe.charges {
  id text,
  customer text?,
  amount bigint,
  currency text,
  created timestamptz
};
```

```sql
-- sqlm_stripe/src/revenue.sqlm  (no declaration or import needed)
export fn revenue_by_day($since date) as (
  from stripe.charges
  where created >= $since
  group by created::date, currency
  select created::date as day, currency, sum(amount) as amount
);
```

A useful way to think about it: `requires` is a table parameter bound once in config instead of passed at every call.

### Scope: the package's schema.sql

A package's requires file plays the role `schema.sql` plays in a project. A project's schema says which tables exist; a package's requirements say which tables it needs.

- All declarations live in the one file named by `[package] requires`. A `requires table` anywhere else is a compile error pointing to that file.
- Declared tables are visible in every file of the package without an import, just as `schema.sql` tables are visible across a project.
- A package sees only its own declared tables: never the root project's `schema.sql`, and never another package's requirements.
- A project can declare required tables too, for fixture tests or tables it doesn't own, with a `requires` path in its own `sqlm.toml`. They're visible project-wide alongside `schema.sql`.
- One file means no merge rules for duplicate declarations, and an easy list for `sqlm tree` and for bubbling requirements up.
- A `fn` with the same name as a required table is an error, just as a `fn` named like a `schema.sql` table is an error in a project.

**How it's checked.** Every module belongs to one package (the root project counts as one). The same package identity decides which `[dependencies]` its bare imports resolve against and which tables it can see. A package's table view holds only its own declarations, and its built-ins come from its active `pg` (selected via `dialect_version` or pinned in `[dependencies]`). So it's type-checked against those and never against the consumer's schema or `pg` version. As a result:

- A package type-checks the same way in every project, so what its author sees in `sqlm check` is what users get, and results can be cached per commit.
- A mismatch between the declaration and the real table shows up as one compatibility error at the binding, never as type errors inside package code.
- The consumer checks only three things: binding compatibility, the exported signatures it calls, and that every `extern` call site the package makes re-resolves cleanly against the root's active `pg` with matching return type, nullability/strictness, and volatility (see Dialect package versions).

Language server:

- Go-to-definition on a required table jumps to its declaration in the requires file, the same way a schema table jumps to `schema.sql`.
- Hover shows the declared columns and, in a consuming project, the physical table it's bound to.
- Completion offers only the declared columns, since extra real columns are hidden.
- Binding errors appear in the consumer's `sqlm.toml` or schema, with a related location in the package's requires file.

### Binding

- A required table binds automatically to a schema table with the same name.
- Otherwise the root project maps it to a physical table, and the compiler emits that name:

```toml
# your project's sqlm.toml
[table_bindings]
"stripe.charges" = "fivetran_stripe.charge"
```

- The physical name replaces the declared one when the package's code is inlined, not as a pass over the final SQL. Deduplication and generated-name collision checks therefore see the real table.
- `[table_bindings]` is read only from the root project. In a dependency it's ignored with a warning.

### Requirements bubble up

- The required tables of a build are the union across the whole dependency graph, direct and transitive.
- Every one must be bound in the root project. `sqlm check` lists each unbound requirement with the package chain that needs it, e.g. `stripe.charges (required by sqlm_stripe 0.2.0 via acme_finance 1.1.0)`.
- A package in the middle of the chain does not redeclare its dependencies' requirements. It declares a table only if its own code uses it.
- If two packages require the same table, they share one global binding in v1, and each package's declaration is checked against the real table separately.

### Inside the package

- The package sees exactly the declared columns. Extra columns on the real table remain in the consumer's `schema.sql`, but are hidden inside the package. Otherwise a package's exported row types would depend on each user's schema. **At compile time, the compiler must also enforce this in SQL:** when inlining a package's reference to a required table, expand `*` / `alias.*` to the declared column list (or wrap the bound table in a projected subquery `(SELECT id, customer, ... FROM fivetran_stripe.charge) AS ...`) so extra columns are never returned at runtime. A package that wants to pass extra columns through takes a row-polymorphic table parameter instead.

### Compatibility

Column declarations use bare `text` (or `text!`) for non-null and `text?` for nullable, matching parameter and `table { ... }` syntax.

| Declared         | User's column     | Result                                  |
| ---------------- | ----------------- | --------------------------------------- |
| `text` / `text!` | `text not null`   | OK                                      |
| `text?`          | `text not null`   | OK (non-null satisfies nullable)        |
| `text` / `text!` | `text` (nullable) | Error                                   |
| `bigint`         | `integer`         | Error in v1; known-safe widenings later |
| `text`           | `varchar(255)`    | OK                                      |
| `numeric`        | `numeric(12,2)`   | OK (modifiers ignored)                  |
| `text`           | domain over text  | OK (a domain counts as its base type)   |
| column declared  | column missing    | Error                                   |

Types otherwise have to match exactly. The three relaxations exist because real schemas, especially connector-managed ones, are full of `varchar(n)`, `numeric(p,s)` and domains, and strict matching would reject them all. A domain is a named Postgres type built on a base type with constraints (`create domain email as text check (...)`). The domain rule takes effect once sqlm's schema parsing understands `create domain`.

Errors name the package, the declaration and column, and the place in the user's schema or `[table_bindings]`, never a line inside the package's code.

### Test fixtures

Because bindings live in config, a test can bind a required table to literal rows (`values`) instead of a real table. That makes unit tests for SQL possible with `sqlm test` and no database fixtures. This works for a project's own `requires` declarations too, not only packages.

## Versions and editions

Every dependency is an exact tag, and the dependency graph is used as written: nothing is unified or upgraded.

- **Root:** at most one version of a package. TOML keys are unique, so this mostly enforces itself. Two keys pointing at the same git URL with different tags are also an error.
- **Transitive:** if your project uses `sqlm_utils v0.4.0` and `sqlm_stripe` uses `sqlm_utils v0.3.1`, both are fetched and locked. Each package's imports resolve against its own dependencies, so the two copies never meet.
- **Why it's safe:** everything is inlined at compile time, so two versions don't conflict at runtime. Row types are structural, so a row produced by one version's function can feed the other's.
- **Generated names** must stay distinct across packages and versions, since two copies may both define a helper or alias with the same name. The compiler already guarantees this: CTE names are made fresh against every name in use, and deduplication keys include the module's file path, which for a git package sits under its commit in the cache. v1 needs tests that lock this in, not new machinery.

**Editions.** `edition = "2026"` names the sqlm language version a package is written in. A newer compiler keeps compiling older editions, so syntax can change without breaking published packages. The compiler rejects an edition newer than it knows. Packages must declare an edition. Projects may, with a top-level `edition` key in `sqlm.toml`; without one, a project uses the compiler's newest edition.

## Built-ins and dialects

Database built-ins are covered in full by the sqlm pg Package Spec. This section records how they fit the package manager.

### What sqlm owns and what packages own

sqlm aims to support several databases (BigQuery is likely next), and their type systems differ: `sum` over a 64-bit integer is `numeric` in Postgres and `INT64` in BigQuery. There's no canonical sqlm type set mapped onto each database. Instead each dialect is defined in two places:

| In the sqlm compiler, per dialect | In the dialect package (`pg`, later `bigquery`) |
| --- | --- |
| Grammar: `::`, `distinct on`, quoting, parameter style | Function, aggregate, window and set-returning signatures, as `extern` declarations |
| Base types, their aliases (`int8` → `bigint`) and literal typing | Doc comments for hover |
| Implicit casts between base types | The `unsafe` split |
| The coercion and overload-resolution algorithm | |
| Codegen output for each base type and driver | |
| Case folding of unquoted names | |
| Typing of built-in syntax (`coalesce`, `greatest`, `cast`) | |
| CTE semantics (when deduplication saves work) | |

The test: anything that changes how code parses, which types exist, or what codegen emits belongs to the compiler. A list of things you can call belongs to a package. Function signatures are written in terms of their dialect's base types.

### Standard aggregates and global dialect built-ins

All safe built-ins of the project's configured `dialect` (including `count`, `sum`, `avg`, `min` and `max`) are automatically in scope globally without an import. Their signatures come from the active dialect package, since return types differ by database. `pg/unsafe` is *not* global and must always be imported explicitly (`from 'pg/unsafe' import ...`).

sqlm bundles tagged snapshots of multiple recent Postgres major versions (e.g. 15, 16, 17) directly in the binary as offline defaults, selected via an optional `dialect_version` in `sqlm.toml` (defaulting to the newest bundled version). Projects can override the bundled snapshot with a newer or exact tag by adding `pg` to `[dependencies]`.

### Dialect package versions

Each package uses its `dialect_version` (bundled) or pins its own `pg` in `[dependencies]`, so packages can be developed and tested independently.

- A package is type-checked against its own active `pg`.
- The root project's active `pg` (from `[dependencies]` if overridden, otherwise the bundled snapshot selected by `dialect_version` or the newest bundled version) stands for the target database. `pg` 16.x means Postgres 16.
- While checking, the compiler records every `extern` call site a package makes (its concrete argument types, resolved return type, nullability/strictness, and volatility). At the root, each recorded call site is **re-resolved** against the root's active `pg` and must pick a single unambiguous overload with the same return type, nullability/strictness, and volatility. Otherwise it's an error naming the package, the function, and both versions. This catches a package using a Postgres 17 function in a Postgres 16 project, as well as new overload ambiguities.
- A package's `min_versions` is checked against the root's active `pg` major version.
- A package that lists several `dialects` depends on (or checks against) each dialect's package and is checked once per dialect.

### What it gives packages

- **Imports become capabilities.** Dangerous functions (`pg_read_file`, `lo_import`) live in `pg/unsafe`. A dependency importing it is visible in its imports, so it can be flagged when the package is installed.
- **Dialect support can be checked.** A package's imports show which dialects it really supports, so the manifest's `dialects` field can be verified.
- **Extensions become packages.** PostGIS, pgvector or Snowflake's semi-structured functions can be packages anyone contributes. Their types are opaque `extern type` declarations, nominal by database type name (so `vector(1536)` in `schema.sql` unifies with `extern type vector` after stripping modifiers; see the pg spec for how codegen treats them).

### Before `pg` exists

Until unknown calls become errors (pg spec phase 6), dependencies follow the same rule as projects: an unknown call is typed `unknown`. On top of that, every function the pg spec's Safety section names (the privilege-restricted examples and the hand-written overrides list) is rejected in dependencies. The earlier denylist named `dblink`, which is an extension, and `pg_execute_server_program`, which is a role, not a function, so it's replaced by that list.

### Safety defaults for dependencies

- Dependencies export only `fn`, `expr`, `extern`, and `extern type` declarations. `query` and `mut` exist for `sqlm build` and `sqlm gen` in your own project, so a package cannot contain them in any module reachable from `[package.exports]` in v1, and installing one can't add a `delete` to your build. Shared mutations are a real use case (a job-queue package exporting `enqueue`), so exportable `query` and `mut` may come later (see Open questions).
- A package's code can reference only its own parameters and the tables it declares with `requires`. It can't reach into the rest of your schema.

## CLI and errors

These commands are proposed; names can change.

| Command                          | Does                                                                                                                    |
| -------------------------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `sqlm add <git-url> --tag <tag>` | Adds a dependency to `sqlm.toml`, fetches it, updates `sqlm.lock`                                                       |
| `sqlm remove <name>`             | Removes a dependency from `sqlm.toml` and its entries from `sqlm.lock`, including transitive packages nothing else uses |
| `sqlm sync`                      | Makes the cache match `sqlm.lock`: downloads missing packages and verifies hashes                                       |
| `sqlm update <name> --tag <tag>` | Changes one dependency's tag and relocks it                                                                             |
| `sqlm check`                     | Also reports unbound required tables and package errors                                                                 |
| `sqlm tree`                      | Prints the dependency graph with versions and required tables                                                           |

`check`, `build` and `gen` fetch missing locked packages automatically. `lsp` never hits the network: it reads only from the local cache and surfaces a diagnostic/hint to run `sqlm sync` when a package listed in `sqlm.toml` or `sqlm.lock` isn't downloaded yet.

Errors, each naming the package and where to fix it:

| Error                            | When                                                                                     |
| -------------------------------- | ---------------------------------------------------------------------------------------- |
| Tag not found                    | `git ls-remote` returns no such tag                                                      |
| Not a package                    | The repo or path has no `sqlm.toml` or no `[package]` section                            |
| Name mismatch                    | The manifest's `name` differs from the dependency key                                    |
| Hash mismatch                    | Locked content changed (force-push or tampering)                                         |
| Path dependency in a git package | A package fetched from git declares a `path` dependency                                  |
| Path dependency inside project   | A `path` dependency points at a folder inside the project root                           |
| Import outside root              | A relative import resolves outside the importing project's or package's root             |
| Entry point in a package         | A module reachable from `[package.exports]` contains a `query` or `mut`                  |
| Fn shadows required table        | A package `fn` has the same name as one of its required tables                           |
| Unsupported edition              | The package's edition is newer than the compiler                                         |
| Dialect not supported            | The project's dialect is not in the package's `dialects`                                 |
| No root export                   | A bare package import, but the package has no `"."` entry (the error lists its subpaths) |
| Module not exported              | An import names a subpath missing from the exports map                                   |
| Duplicate export name            | Two exports or re-exports in one module share a name                                     |
| Unknown package                  | A bare import names a key missing from the importer's `[dependencies]`                   |
| Undeclared table                 | Package code references a table not declared in its requires file                        |
| Misplaced `requires`             | A `requires table` appears outside the file named by `[package] requires`                |
| Unbound required table           | No same-named table and no entry in `[table_bindings]`                                   |
| Incompatible required table      | Missing column, wrong type, or nullable where non-null is required                       |
| Duplicate dependency             | Two root keys point at the same git URL or path                                          |
| Built-in missing from target     | A package's `extern` call site is missing, ambiguous, or has a different return type, nullability/strictness, or volatility in the root's active `pg` |
| Database version too old         | The root's active `pg` major version is below a package's `min_versions`                 |

Warnings:

| Warning                       | When                                                                         |
| ----------------------------- | ---------------------------------------------------------------------------- |
| Bindings ignored in a package | A dependency's `sqlm.toml` has `[table_bindings]`; only the root project's apply |

## Build phases

Version 1 gets built in eight phases, local first and network last, so most of the work can be tested without touching GitHub. Each phase ends at a concrete check. The pg spec's phases interleave with these; its Combined order section has the proposed sequence.

1. **Manifest and config.** Switch `sqlm.toml` parsing from the hand-written line parser to the `toml` crate (needed for inline tables like `{ git = ..., tag = ... }`), and parse `[package]`, `[package.exports]` (including `"."`), `[dependencies]` with `git` and `tag` (or `path`), the `requires` path, `[table_bindings]`, optional `dialect_version`, and the optional project `edition`, with the manifest errors from the errors table.
   - Done when: `sqlm_utils`'s manifest validates, existing project configs parse unchanged, and each malformed manifest produces its error.
2. **Dotted table names.** Add `schema.table` support across `CREATE TABLE`, `FROM`/`JOIN`, DML targets and `sqlm schema pull`. Projects benefit without packages, so this ships as its own change. Dotted names, `[table_bindings]` keys and `requires table` names follow the case-folding rule from the pg spec's phase 1, so that lands first.
   - Done when: a project whose `schema.sql` uses non-`public` schemas compiles and type-checks, and `schema pull` keeps schema-qualified names.
3. **Imports and re-exports, with local packages.** Resolve bare specifiers (including hyphenated names), the `"."` root, subpaths and per-package dependency scope; reserve the `@scope/name` rule; keep relative imports inside the project or package root; reject `query`/`mut` in modules reachable from `[package.exports]`; add `from '...' export` re-exports (explicit relative re-exports only in v1); make an item reachable through several paths one definition. To test without git, support local path dependencies (`path = "../sqlm_utils"`, see Path dependencies), which also help when developing a package next to a project.
   - Done when: a project imports from a local package through both the root and a subpath, and deduplication merges identical calls imported through different paths. Tests show that two versions of a package defining the same helper compile to distinct CTE names.
4. **Required tables.** Add `requires table`; implement the requires file and its package-wide scope, per-package table views, hidden extra columns (expanding `*` / `alias.*` to declared columns or wrapping in a projected subquery in compiled SQL), binding by name and through `[table_bindings]` (replaced at inlining), bubbling up through the graph, the compatibility rules, and errors pointing at the consumer's config or schema.
   - Done when: a Stripe-style fixture package compiles against a project whose table has a different name, and each compatibility case in the table above has a test.
5. **Git fetching and the lockfile.** `git ls-remote`, tarball download, manifest checks, the content hash, the cache, writing `sqlm.lock` (disambiguating multiple versions/commits when needed), fetching by SHA, and private repos through git credentials.
   - Done when: a project depending on `sqlm_utils` from GitHub builds from an empty cache; altered content fails the hash check; a locked build still works after its tag is deleted.
6. **CLI.** `add`, `remove`, `sync`, `update` and `tree`, plus automatic syncing in `check`, `build` and `gen`.
7. **Language server.** Local-cache-only package loading with a diagnostic/hint to run `sqlm sync` if a declared dependency isn't downloaded yet; go-to-definition into package sources and requires files, hover with bound tables, completion of package names and exported subpaths, auto-import that prefers the root, and binding errors with related locations.
8. **Release `sqlm_utils` v0.1.0.** Seed it with the functions everyone rewrites: latest row per key, dedupe, a soft-delete filter, a date spine, and a `rolling_avg` `expr`.
   - Done when: the journaling example in the sqlm repo imports `sqlm_utils` from GitHub instead of defining those functions itself.

## Later phases

Version 1 is exact tags from GitHub. Each phase below builds on it without changing imports or the lockfile format's meaning.

1. **Compiled-SQL diff on update.** `sqlm update --dry-run` shows the diff of compiled SQL for every query a package upgrade affects. Upgrades silently change the SQL that runs in production and possibly the query plan, so this makes them reviewable in a PR.
2. **Automatic semver checks.** Exported signatures are the API, so sqlm can diff them between versions. A removed export or column, a column that became nullable, or a changed parameter type requires a major bump. `sqlm publish` (or a CI check) enforces it, like `cargo-semver-checks`.
3. **More version forms.** `rev = "<sha>"`, `branch = "main"`, then semver ranges (`version = "^0.3"`) resolved against semver-shaped git tags (v1 accepts any tag name, so ranges only consider tags that parse as versions), using the lockfile for reproducibility.
4. **Subdirectory packages.** `subdirectory = "packages/stripe"`, so one repo can hold several packages.
5. **Discovery and offline builds.** A `sqlm-package` GitHub topic that `sqlm search` queries, and `sqlm vendor` for builds that survive GitHub outages and deleted repos.
6. **Package authoring.** `sqlm test` with fixture-bound tables, snapshot tests of compiled output, compile-checked examples in docs, and a CI template that tests several Postgres versions. Also a `sqlm licenses` report.
7. **Registry.**
   - Published versions are immutable. They can be **yanked**: marked "don't choose this" without being deleted. Lockfiles that already pin a yanked version keep working, but new installs and updates skip it with a warning. It's for broken or insecure releases. GitHub tags have no equivalent; deleting one breaks new installs, which is why locked builds fetch by commit SHA.
   - Scoped names (`@sqlm/job-queue`) are coming; the import rule is already reserved (see Import resolution). Decide how scopes are owned, how ownership transfers, and how publishers are verified.
   - Generated documentation pages from doc comments, like docs.rs.
   - A cheap path: store packages as OCI artifacts on GHCR, as Helm charts can be. Hosting, auth and immutability come free, and the registry becomes mostly a search index and docs site.

## Open questions

Resolved for v1:

- [x] **Proposed defaults:** Extra columns on required tables stay hidden inside the package; two packages requiring the same table share one global `[table_bindings]` entry in v1.
- [x] **Wildcard re-exports (`export *`) & re-exporting from dependencies:** Disallowed in v1; explicit relative re-exports only.
- [x] **The edition format:** Year-based (`"2026"`).
- [x] **Built-ins before `pg` exists:** Same rule as projects (unknown calls typed `unknown`), minus the pg spec's unsafe functions. Replaces the earlier denylist, which named an extension (`dblink`) and a role (`pg_execute_server_program`).
- [x] **Who decides the `pg` version:** Each package uses its `dialect_version` or pinned `pg`; the root's active `pg` (overridden or bundled) is the target database, enforced by re-resolving recorded call sites (checking return type, nullability/strictness, and volatility).
- [x] **Stdlib shape:** Grammar, base types, casts and codegen live in the compiler per dialect; function signatures live in dialect packages, bundled in the binary for recent major versions as offline defaults and overridable via `[dependencies]`. Safe built-ins are in scope globally; `pg/unsafe` requires an explicit import. No canonical cross-dialect type set.
- [x] **Standard aggregates:** Always in scope globally alongside other safe dialect built-ins; signatures from the active dialect package.
- [x] **LSP package fetching:** `sqlm lsp` never fetches over the network; it reads only from the local cache and surfaces a diagnostic/hint to run `sqlm sync` if a declared dependency is missing locally.
- [x] **Tags:** Any tag name; no tag/version match check. Lock entries refer to dependencies by commit.
- [x] **Content hash scope:** `sqlm.toml` plus every `.sqlm` file; `include` dropped from v1.
- [x] **Table scope:** One package identity per module drives both import resolution and table visibility; packages are checked only against their own declarations. Bound names are replaced at inlining.
- [x] **Type compatibility:** Exact, except that length/precision modifiers are ignored, `varchar` satisfies `text` and domains count as their base type.
- [x] **Entry points in packages:** A `query` or `mut` in any module reachable from `[package.exports]` is an error (unreferenced `tests/`/`examples/` files are allowed).
- [x] **Package name characters:** Hyphens are allowed (`sqlm-utils`), since package names only appear inside quoted import strings and TOML keys.
- [x] **Path dependencies and relative imports:** Path dependencies must be outside the project; relative imports must stay inside the project or package root.
- [x] **Project keys in a package manifest:** Ignored when used as a dependency; `[table_bindings]` ignored with a warning.
- [x] **Project editions:** Optional, defaulting to the compiler's newest.
- [x] **Re-export naming:** Hover and errors use the importer's name, noting the original.

Still open (post-v1 / later phases):

- [ ] **Per-package binding overrides & `fn` adapters:** Whether two packages requiring the same table name can bind it to different physical tables (`[dependencies.x.table_bindings]`), and whether `[table_bindings]` can bind a required table to a zero-arg project `fn` to adapt column-name or type mismatches without creating DB views.
- [ ] **Portable `std` layer:** Functions every database has but spells differently (Postgres `date_trunc(part, ts)` versus BigQuery `DATE_TRUNC(ts, part)`), compiled per dialect. Still wanted? It's transpiler work, one function at a time.
- [ ] **Deduplication on warehouses:** BigQuery doesn't materialize non-recursive CTEs, so each reference re-runs the query. Merging identical calls saves nothing there, and the no-merge rule for volatile calls protects nothing. Needs its own design before BigQuery.
- [ ] **Hosts besides GitHub:** GitLab, Bitbucket and self-hosted git work through `git` itself, but the tarball shortcut is GitHub-specific.
- [ ] **Build manifest:** Whether `sqlm build` writes a manifest listing which package versions went into each compiled query, for auditing.
- [ ] **Exportable `query` and `mut`:** Shared mutations are useful (`from '@sqlm/job-queue' import enqueue`). Promising security direction: (1) explicit opt-in at the root so installed `mut`s aren't silently emitted, (2) scoped write permissions (`requires write table`) so a `mut` can only touch tables explicitly declared writable and bound by the consumer, and (3) reviewable compiled-SQL diffs on upgrade (`sqlm update --dry-run`).

## Appendix: the packages conversation

The conversation between M and Claude (December 6, 2026) that led to this spec. It follows the earlier language-design conversation recorded in the Modular SQL language spec. The first three exchanges are summarized; the package exchanges are recorded in full. The spec above wins where they differ.

### Context (summarized)

**The repo.** M shared [github.com/mostlind/sqlm](https://github.com/mostlind/sqlm), which implements most of the original roadmap: a Rust core (rowan parser, resolver, type and nullability checker, compiler, codegen, tower-lsp-server LSP), the sqlglot prototype, a VS Code extension with completion, rename and references, and npm and PyPI packaging. It goes past the original spec with row-polymorphic table parameters, `query` and `mut` entry points, `expr` definitions, `sqlm schema pull`, nullable parameters marked `?`, and doc comments on hover. Claude suggested testing row polymorphism inside dedupe, `expr` hygiene, and `with` bindings in `mut` (Postgres always runs data-modifying CTEs exactly once).

**Adoption integrations.** Emit into existing codegen tools (sqlc query files, Prisma TypedSQL, Kysely and Drizzle wrappers); make plain SQL valid sqlm so teams can adopt one file at a time; output views and migrations for BI tools; validate inferred types against Postgres with `PREPARE`; read schemas from ORMs or migrations; ship a GitHub Action and pre-commit hook; register with Mason and nvim-lspconfig, Zed and JetBrains. Top two: sqlc and Prisma output.

**Data engineering.** dbt's Fusion engine is now GA as plain "dbt" and already type-checks warehouse SQL, but its reuse layer is still untyped Jinja macros. So sqlm should be a typed function layer inside dbt rather than a competitor: compile `query`s to dbt models with `ref()` and `source()`, read dbt's `manifest.json` and `catalog.json` as a schema, and write dbt contracts back out. Warehouses need dialect support first (materialization semantics differ), then schema pull and native table functions. For Composer and Airflow: compile in CI and ship SQL files, typed operator helpers, and OpenLineage events. The unique pitch: one typed definition of business logic shared by the app and the pipelines.

### 1. Packages

**M:** omg. packages?

**Claude:** Yes, and row polymorphism is what makes packages possible. A package can't know your schema, but `latest(t: table{id, updated_at})` doesn't need to: it works on any table with those columns. That was the first sketch in this conversation, and now it has somewhere to live. dbt packages like `dbt_utils` prove the demand, but they're untyped Jinja macros. A typed version is a clear upgrade.

Why sqlm packages would beat what exists:

- **Nothing installed in the database.** Everything is inlined at compile time, so there's no `create function`, no extension permissions, and no DBA sign-off. A package is just SQL source.
- **Multiple versions can coexist.** Two dependencies needing different versions of a package isn't a conflict, because nothing exists at runtime. Each one gets inlined separately.
- **Breaking changes can be detected automatically.** Exported signatures are the API, so sqlm can diff them between versions. A removed column, a column that became nullable, or a changed parameter type means a major version bump. `sqlm publish` could enforce that, like `cargo-semver-checks`.

Two kinds of packages:

1. **Generic utilities,** fully row-polymorphic: latest row per key, dedupe, soft-delete filters, date spines, rolling-window `expr`s, sessionization, retention cohorts, funnels, SCD type 2.
2. **Source packages** for known schemas like Stripe, Shopify, Segment, or Fivetran connector tables. These declare the tables they expect, and your schema is checked against that declaration structurally (`requires table stripe.charges { id text, amount bigint, created timestamptz }`). dbt has had source packages for years, but there a mismatch only shows up when the warehouse runs the query.

Mechanics to start with:

- Git dependencies in `sqlm.toml`, a `sqlm.lock` file, and dependencies vendored into `.sqlm/packages`. A registry can come later. Go got far on git alone.
- Bare specifiers for packages, relative paths for local files: `from 'sqlm_utils/dedupe' import latest;`
- A package declares which dialects it supports, since an `expr` can rely on Postgres-only functions.

Safety defaults:

- Dependencies can export only `fn` and `expr`, never `mut`, so installing a package can't add a `delete` to your build.
- A package can reference only its own parameters and tables it declares with `requires`. It can't reach into your schema.
- Generated names need to stay distinct across packages, since two packages may both use an alias like `t` or a helper called `latest`.

Seeding it yourself is how this takes off: an official `sqlm_utils` with the dozen functions everyone rewrites. The rolling average from your README example would make a good first `expr`.

### 2. Referencing required tables

**M:** That's an interesting functionality for requiring a table to exist. then you're allowed to directly reference those tables in your exported fns?

**Claude:** Yes. Inside the package, a required table works like any table in the schema. You reference it by name and the package's functions type-check against the declared columns. When someone installs the package, sqlm checks their real schema against the declaration. _(The example, binding config and compatibility rules from this answer are in Required tables above.)_

A useful way to think about it: `requires` is a table parameter bound once, in config, instead of passed at every call. That raises a few design questions:

- **Mapping names.** Matching by name is the default, but real schemas vary (`raw_stripe.charges`, or Fivetran's singular `charge`). Let users remap in config, and the compiler emits the physical name.
- **Extra columns stay hidden.** Inside the package, the table has exactly the declared columns, even if the real table has 40. Otherwise a `select *` in the package would make its exported row types depend on each user's schema. A package that wants to pass extra columns through should take a table parameter instead.
- **Compatibility rules.** The user's columns are inputs to the package, so they must be at least as strict as declared. A non-null column satisfies `text?`, but a nullable column doesn't satisfy `text`. Require exact type matches at first, and add known-safe widenings later.
- **Errors point to the right place:** the package, the declaration, the column, and the line in the user's schema or config.

Bonus: because a required table is bound in config, you can bind it to a fixture in tests (literal rows via `values`). That gives `sqlm test` unit tests for SQL with no database fixtures at all.

### 3. What else to think about

**M:** Okay, what else should I think about for packages? I want to host a registry, but I'm fine with differing that and just using github to start.

**Claude:** Since you're starting on GitHub, the main thing is choosing what's expensive to change later.

Decide now (hard to change later):

- **Import names separate from where code comes from.** Source files say `from 'sqlm_utils/dedupe' import latest;`, and only `sqlm.toml` says whether `sqlm_utils` comes from GitHub or, later, the registry.
- **A package manifest** with name, version, license, supported dialects, minimum Postgres version, and an **edition** for the sqlm language version, so old packages keep compiling after syntax changes.
- **A lockfile that pins commit SHAs plus a content hash,** not just tags. Git tags can be moved or deleted.
- **A defined public API.** Only designated modules are importable. Without that, every file is public API, and semver checking can't tell you what's breaking.
- **Which built-in functions packages may call.** A package limited to declared tables still shouldn't be able to call `dblink`, `pg_read_file` or `copy ... program`.

Transitive dependencies: if package A uses B, and B requires `stripe.charges`, that requirement has to reach the root config. Either it propagates up automatically or A re-declares it. Multiple versions of one package are fine, since everything is inlined.

Upgrades change your compiled SQL, possibly the query plan. A `sqlm update --dry-run` that shows the diff of compiled SQL would make upgrades reviewable in a PR. No other package manager can offer that.

Also: `sqlm test` and snapshot tests for package authors; licensing (package SQL is copied into users' output, like a header-only library; use MIT or Apache for official packages); discovery through a `sqlm-package` GitHub topic; a local cache plus `sqlm vendor`. For the registry later: immutable versions that can only be yanked, namespaces, ownership transfer, generated docs, and possibly OCI artifacts on GHCR as the storage backend.

If you only do two now: import names separate from source, and the built-in function allowlist.

### 4. M's decisions, and GitHub repos as packages

**M:** For the things to decide:

the source (github or registry) lives in the sqlm.toml. that sounds good, yeah. Cool with edition lockfiles are good, with commits and content hashes.

Do you think an `internal/` folder? I don't think I really like that. What about having a field in sqlm.toml that specifies which files to look in for exports?

That seems reasonable. I'm thinking about having it so that you can import from a "stdlib" which are the built in functions that the db provides, I'm not sure about this, might be too onerous, but if I can get automatic imports working as your coding it might work. Then it's clear when you're using functions from one db or another, and the goal is to support mulitple databases, including the major data warehouse providers. More thinking here.

for transitive dependencies: That's a good point, I guess it should be redeclared? I'm not sure really what the tradeoffs here would be. Maybe it should bubble up though? Cause it would be awkward if A doesn't redeclare, and B tries to make a call to a table that doesn't exist.

Multiple versions make sense, as long as you don't have more than one version declared in sqlm.toml.

sounds cool to show the diff, but can list that as one of the later phases.

Good note on the licenses.

What is yanked?

For now, I think I just want to be able to treat a github repository as a package. I'll have sqlm utils be a seperate repo, then I want to be able to point my project sqlm.toml to the repository and it would read the sqlm.toml from the utils repository and know what to do.

**Claude:** _(Recorded as decisions throughout the spec above.)_ In short:

- **Exports in `sqlm.toml`:** better than an `internal/` folder. Make it a map from import subpath to file, like package.json's `exports`, so files can move without breaking consumers. The map defines the public API that semver checking needs.
- **Stdlib:** a strong idea with tiers: an automatic prelude of standard SQL, explicit dialect modules (`from 'pg' import date_trunc;`), and a portable `std` layer compiled per dialect. Imports become capabilities (dangerous functions live in a module like `pg/unsafe`), which also solves the built-in allowlist. Typed signature files would make extensions like PostGIS or pgvector into packages. The hard part is a signature language for overloads and generics; auto-import in the LSP makes explicit imports tolerable.
- **Transitive `requires`: bubble up.** Redeclaring is boilerplate, and the root is the only place that knows physical tables. The union of requirements across the graph must be bound at the root, and `sqlm check` lists unbound ones with the package that needs each.
- **Multiple versions:** one per package in your own `sqlm.toml`; transitive ones can differ.
- **Yanked:** marking a published version "don't choose this" without deleting it. Existing lockfiles keep working; new installs skip it with a warning. With GitHub alone, the closest thing is deleting a tag, which is why locked builds fetch by commit SHA.
- **A GitHub repo as a package:** list tags with `git ls-remote`, fetch the commit, read its `sqlm.toml`, check name and version, read exports, collect `requires`, recurse, and lock the SHA and content hash. Plan for `path = "..."` subdirectory packages and private repos via the user's git credentials.

### 5. Exact tags only

**M:** Okay, let's do just specified tags for now. No resolution. Want to write up a spec for this, like the last one?

**Claude:** This document.

## Appendix: the implementation review conversation

The conversation between M and Claude (December 9–12, 2026) that reviewed this spec against the sqlm code before implementation. M's messages are quoted as written. Claude's answers are condensed; their outcomes are recorded in the spec above, which wins where they differ. The later part of the conversation, about the `pg` package and dialects, is in the appendix of the sqlm pg Package Spec.

### 1. Review questions

**M:** Okay, check out the repo, look through this packages spec. Let me know if you have any questions

**Claude:** Read the spec against `resolver.rs`, `compiler.rs`, `config.rs`, `schema.rs` and `types.rs`, and asked 16 questions:

1. **Per-package table scope.** `ResolvedProject` has one global `schema` read by the type checker, resolver and compiler. Give each module a package id, or check packages separately and substitute names at codegen?
2. **When bound names are substituted.** At inlining (recommended), so deduplication keys see the physical table, or at final emit?
3. **Type compatibility.** `numeric(10,2)` against `numeric`, `varchar(255)` against `text`, domains and enums. Strict matching would fail on the first real Fivetran schema.
4. **`fn` versus required-table name collisions** inside a package.
5. **`query` and `mut` in a package.** `export` is already limited to `fn`/`expr`; is a non-exported `query` in a package an error?
6. **A path dependency inside `sources`** would be walked as project files and loaded as a package.
7. **Relative imports leaving a package root.**
8. **Re-exported names** in hover and errors.
9. **Generated names** are already distinct: `fresh_cte_name` avoids collisions, and deduplication keys include the module path. Just tests?
10. **One definition, many paths** falls out if a re-export resolves to the original definition.
11. **A package's `sqlm.toml` also being a project.**
12. **`[table_bindings]` in a dependency.**
13. **Tag and version matching.** Strictly `v` + version?
14. **The `include` default,** since changing it changes every content hash.
15. **Lockfile references when two sources claim the same name and version.**
16. **Dotted `schema.table` names** as their own change first.

Recommended starting with Phase 1 (the `toml` crate, since the hand-written line parser can't read inline tables).

### 2. M's answers

**M:**

> scoping and binding:
> 1. what would be the relative tradeoffs with a packageid lookup vs checking against it's own declaration? Doesn't really seem to have too much affect on the final result.
> 2. good to go with your recommendation
> 3. what's a domain?
> 4. I don't understand the question
>
> Imports
> 5. I've been thinking more, and it really seems like allowing mutations to be exported and shared would be really useful. Like from '@sqlm/job-queue' import enqueue. Let's call it an error for now, but I might go to having queries and muts be exportable in the future
>
> 6. Path dependencies should be outside of a project
> 7. imports have to be inside the project
> 8. why wouldn't it show the new name assignment? rolling_mean in this case?
>
> 9. That sounds good.
> 10. I think so.
>
> 11. It's fine to have those things, they're just ignored for now.
> 12. Ignored with a warning?
> 13. Any git tag is fine
> 14. Maybe the content hash just covers anything reachable from exports + the sqlm.toml? Not really sure what the implications are
> 15. Including the source seams reasonable, or a commit hash?
>
> 16. Okay, sure.
>
> Good to use the toml crate.
>
> Any other questions?

**Claude:**

- **1:** The final result is the same either way. Do both: every module needs a package id anyway for resolving bare imports, and the same id selects a table view that holds only the package's declarations. Keeping the consumer's schema out of package checking means a package checks the same in every project, results cache per commit, and a mismatch is one error at the binding.
- **3:** A domain is a named type over a base type with constraints (`create domain email as text check (...)`). Proposed: ignore length and precision modifiers, let `varchar` satisfy `text`, and treat a domain as its base type.
- **4:** The project rule that a `fn` can't share a table's name applies inside packages, against required tables. No decision needed.
- **8:** Agreed: hover and errors use the importer's name, with a note naming the original.
- **12:** Yes, a warning.
- **14:** Hashing what's reachable makes the hash depend on the import parser, so a future edition could change a commit's hash. Proposed: `sqlm.toml` plus every `.sqlm` file, and drop `include`.
- **13 and 15:** With any tag allowed, two tags can name different commits that both claim `0.3.1`, so lock references use the commit. Drop the version-mismatch error but keep `version` required.

New questions: scoped `@scope/name` imports and hyphens in names (A), whether projects' relative imports must also stay inside the root (B), an optional project `edition` (C), and updating the spec (D).

### 3. Scoped names, imports, editions

**M:**

> A. Yeah, I want to have scoped packages later.
> B. Yeah, projects have to have relative imports within the project
> C. Yeah, optional for projects
> D. Yeah, please update the spec

**Claude:** Updated the spec: decisions table, manifest, import resolution (including the reserved `@scope/name` rule), path dependencies, lockfile and hash, required-table checking and compatibility, errors, eight build phases with dotted names split out, and open questions. Hyphens in names stayed open.

## Appendix: the second review conversation

The conversation between M and Gemini (December 12–18, 2026) that reviewed both specs against the Rust codebase before implementation. M's messages are quoted as written. Gemini's answers are condensed; their outcomes are recorded above, which wins where they differ. The same appendix appears in the sqlm pg Package Spec.

### 1. Review against the codebase

**M:** Hey, can you look at this project and read through the packages and pg package spec and let me know what you think?

**Gemini:** Read both specs alongside `crates/sqlm/src/` (`config.rs`, `ast.rs`, `types.rs`, `resolver.rs`, `compiler.rs`, `schema.rs`, `codegen.rs`, `db.rs`, `lsp.rs`, `parser.rs`), `postgres_oracle.rs`, `README.md`, and `TODO.md`. Highlighted strong core design (row-polymorphic table parameters, compile-time inlining, `requires table`, compiler vs. dialect package split, `initdb`-generated stubs + `PREPARE` oracle), and flagged four groups of issues:

1. **Explicit `from 'pg' import ...` ergonomics:** Because `count`/`sum`/`avg`/`min`/`max` come from the dialect package, every project would effectively depend on `pg` (hurting offline/onboarding workflows), and requiring explicit imports for every everyday built-in adds ceremony outside VS Code. Suggested a bundled default snapshot and/or global safe built-ins while keeping `pg/unsafe` explicit.
2. **`pg` spec technical gaps:**
   - `strict` (`proisstrict`) guarantees `NULL` in ⇒ `NULL` out, *not* non-`NULL` in ⇒ non-`NULL` out (`regexp_match`, `jsonb_extract_path*`, `array_position`, window nav, `to_reg*`, `current_setting(name, true)`), creating a codegen soundness risk; also `unnest(text[]!)` yields nullable `text?`.
   - Overload resolution needs untyped `unknown`-literal coercion (since `text -> timestamptz` isn't in `pg_cast`) and `pg_type.typcategory`/`typispreferred` tie-breaking for 1-cast numeric ties (`round`, `power`, `log`).
   - Catalog edge cases: non-SRF functions with `OUT` params (`126` vs `100` SRFs), anonymous `record`/`SETOF record`, ordered-set aggregates (`WITHIN GROUP`), `count(*)`, and emitting the original `extern` name for aliased imports.
   - `lsp.rs` rebuilds `Analysis::for_file` from scratch per request, so parsing ~5,000–7,500 lines of `pg.sqlm` per keystroke needs an in-memory cache of immutable packages.
3. **Packages spec technical gaps:**
   - **(a)** `requires table` must also expand `*`/`alias.*` (or wrap in a projected subquery) in compiled SQL, otherwise extra columns leak at runtime.
   - **(b)** Rejecting `query`/`mut` "anywhere in a package" conflicts with keeping `tests/` or `examples/` in a package repo; scope the check to modules reachable from `[package.exports]`.
   - **(c)** Root `pg` compatibility should also check nullability/strictness and volatility, and decide between matching polymorphic declarations vs. re-resolving call-site argument types.
   - **(d)** `extern type` should be nominal by DB type name. Also found a bug in `normalize_pg_type` in `types.rs`: `cleaned.find('(')` strips everything after `(`, dropping `[]` on types like `varchar(255)[]` and failing to normalize `int4[]` → `integer[]`.
4. **Open questions & phasing:** Case folding should also fold unquoted projected column names; keep `strict`; start polymorphism with `T`, `T[]`, `T: nonarray`, `C: compatible`, and `any` (defer `enum`, `range`, `multirange`); consider zero-arg project `fn` adapters in `[table_bindings]` post-v1; allow hyphens in package names.

### 2. Follow-up questions, decisions, and `normalize_pg_type` fix

**M:**

> 1. I'm fine with the dialect defined in sqlm toml importing the standard function library for that dialect. So, if I choose BigQuery as my dialect all standard bigquery functions will be avilable in the global namespace. But I think it makes sense for them to be packaged and distributed seperately.. Maybe?
>
> 2. This is the area I'm least familiar with. I haven't looked into any of postgres' internal type system. I language model wrote a lot of the pg package spec. And it adds a lot to the language that I hadn't thought about previously. extern, strict, immutable, etc. I'm not sure what proisstrict means, or why it's called that. So, this I need a little bit more background before making determinations.
>
> 3.
>    a. I'm fine with expanding columns. If a user needs access to extra columns from the underlying table, they have to define it in schema.sql, and it should be pulled automatically in most cases so should include all columns from the database regardless.
>    b. This is something I'm thinking through. I actually ultimately want `query`s and `mut`s to be exportable eventually. Particularly it would make something like shareable mechanisms to be possible (like a job queue implementation), but I haven't fully throught through what that would mean. Suddenly there's a way to pull in mutating sql? I need a good security story around that, I feel like. 
>    c. 1. okay 2. I don't know enough to choose
>    d. nominal by db type name seems good. and please fix the bug
> 4. Yeah, i guess the folded names, would probably want an option to map it to the languages' capitalization scheme where possible. * okay strict is fine * what is a range and multirange? * zero arg fn is a cool idea to let the user do mappings * I want jyphens in package names

**Gemini:**

1. **Hybrid distribution:** Recommended bundling tagged snapshots of recent major versions inside the `sqlm` binary as offline defaults (like TypeScript's `lib.es*.d.ts`, ~200 KB uncompressed per version), with safe built-ins in the global namespace, `pg/unsafe` explicit, and optional `[dependencies]` overrides for newer/exact versions and extensions.
2. **Postgres internals background:** Explained `pg_catalog`/`pg_proc`, `extern`, `strict`/`proisstrict` (`pro` = procedure, `RETURNS NULL ON NULL INPUT`), `immutable`/`stable`/`volatile` (`provolatile`), overload resolution (`pg_cast`, untyped `unknown` string literals, `typcategory`, `typispreferred`), `range`/`multirange`, and `SETOF`/`OUT`/`record`. Also noted the option of keeping built-in stubs as internal compiler JSON/data if keeping `.sqlm` syntax smaller was preferred.
3. **Packages spec & bug fix:**
   - **(a)** Confirmed `schema.sql` still has all columns; expansion only constrains a package's own `SELECT *` against a required table.
   - **(b)** Sketched a 3-layer post-v1 security story for exportable `mut`s: explicit root opt-in (never silently emitted on install), scoped `requires write table` bindings, and reviewable `sqlm update --dry-run` SQL diffs.
   - **(c)** Explained declaration matching vs. re-resolving call-site argument types with an `array_agg` example, and recommended **re-resolving call sites** (simpler, catches new overload ambiguities).
   - **(d)** Fixed `normalize_pg_type` in `crates/sqlm/src/types.rs` to peel trailing `[]` before stripping modifiers and to preserve trailing qualifiers after modifiers (e.g. `timestamp(6) with time zone[]` → `timestamptz[]`), and added the `normalize_pg_type_arrays_and_modifiers` unit test. All 29 pure-Rust tests passed; the `node`/`tsc` and live-Postgres `initdb` tests could not run inside the sandbox (`SecItemCopyMatching failed -50` and `shmget: Operation not permitted`).
4. **Open questions:** Noted folded column names + optional casing-scheme setting on `[[gen]]`, zero-arg `fn` adapters post-v1, and hyphenated package names. Held off editing the specs pending decisions on #1 and #2.

### 3. Final decisions and spec updates

**M:** Okay, I'm okay with the hybrid aproach you described, including type information for multiple versions in the binary, but then allowing new versions to be included as packages. I'm fine with adding the additional syntax for the declaration files

**Gemini:** Updated both specs to record the hybrid bundled-defaults + `[dependencies]`-override model, global safe built-ins (`pg/unsafe` explicit), `extern` declaration syntax, `strict` nullability audit, `unknown`-literal coercion and `typcategory`/`typispreferred`, catalog edge cases, v1 polymorphism scope, call-site re-resolution, `requires table` SQL `*` expansion, scoping the `query`/`mut` check to `[package.exports]`-reachable modules, post-v1 `mut` security direction, `extern type` nominal identity, aliased `extern` SQL emission, LSP parse caching, case folding + optional codegen casing, zero-arg `fn` adapters, and hyphenated package names.

**M:** Can you add this conversation to both specs as an appendix?

**Gemini:** Added this appendix to both specs.
