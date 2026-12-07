# sqlm Packages Spec

Dec 6, 2026 · @M

## Overview

In version 1, a package is a GitHub repository with an `sqlm.toml` at its root, pinned by an exact git tag. Your project points at the repo in its own `sqlm.toml`. sqlm fetches that tag, reads the package's manifest, and makes its exported modules importable by package name. There is no version resolution and no registry yet; both come later.

Packages work because of three things sqlm already has:

- **Row-polymorphic table parameters** let a package's functions work on any user table that has the required columns.
- **Inlining at compile time** means nothing gets installed in the database: no `create function`, no extensions, no DBA sign-off. A package is just SQL source.
- **Structural row types** let values pass between packages and package versions without conversion.

The package manager takes its model from npm and uv:

- **From npm:** an `exports` map that defines a package's public API apart from its file layout, and nested dependencies, so two packages can depend on different versions of a third.
- **From uv:** separating a dependency's name from where it comes from (like `[tool.uv.sources]`), git dependencies pinned to a tag, a committed lockfile with hashes, a global cache shared across projects, and the `add` / `remove` / `sync` command set.

The first package will be `sqlm_utils`, in its own repo.

## Decisions so far

Confirmed:

| Area                        | Decision                                                                                                                                                                                                                                                        |
| --------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| What a package is           | A GitHub repo with an `sqlm.toml` at its root                                                                                                                                                                                                                   |
| Where packages come from    | Only `sqlm.toml` names the source (git now, a registry later). Source files import by package name, so switching sources never touches imports                                                                                                                  |
| Versions                    | An exact git tag per dependency. No ranges, no resolution                                                                                                                                                                                                       |
| Path dependencies           | `name = { path = "../dir" }` points at a local package, imported by its key. Read live from disk; never hashed                                                                                                                                                  |
| Multiple versions           | At most one version of a package in your own `sqlm.toml`. Transitive dependencies may use other versions; each is inlined separately                                                                                                                            |
| Lockfile                    | `sqlm.lock` pins the commit SHA and a content hash for every git package. Fetching uses the SHA, not the tag                                                                                                                                                    |
| Editions                    | Every package declares a year-based `edition` (e.g. `"2026"`) for the sqlm language version it's written in                                                                                                                                                     |
| Public API                  | An exports map in the package's `sqlm.toml` lists the importable modules. There's no `internal/` folder convention                                                                                                                                              |
| Package root and re-exports | `"."` in the exports map is the package root, imported as `from 'pkg' import x`. Modules re-export items with `from './file.sqlm' export x;`. No `export *` and no re-exporting from dependencies in v1                                                         |
| Package exports             | Dependencies export only `fn` and `expr`. `query` and `mut` are codegen entry points for the project itself, never exported from a package                                                                                                                      |
| Required tables             | Packages declare the tables they need with `requires table`. Requirements bubble up to the root project, which binds them. Extra columns on the real table stay hidden inside the package; two packages requiring the same table share one global binding in v1 |
| Required table scope        | Declarations live in one file named by `[package] requires` and are visible package-wide, like `schema.sql` in a project                                                                                                                                        |
| Built-ins before stdlib     | Dependencies may call built-ins `sqlm` already types, minus a small safety denylist (`dblink`, `pg_read_file`, `pg_write_file`, `lo_import`, `lo_export`, `pg_execute_server_program`) until dialect stdlib modules exist                                       |
| LSP fetching                | `sqlm lsp` never hits the network. It reads only from the local cache and surfaces a diagnostic/hint to run `sqlm sync` if a declared dependency is not downloaded locally                                                                                      |
| Licensing                   | Packages declare a license in the manifest. Official packages use MIT or Apache, since package SQL is copied into users' compiled output                                                                                                                        |
| Compiled-SQL diff on update | Wanted, in a later phase                                                                                                                                                                                                                                        |

Still exploring: a stdlib of database built-ins with explicit dialect imports (see Built-ins, stdlib and safety).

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
include = ["sqlm.toml", "src/**/*.sqlm"]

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
| `version`           | yes      | Semver. Must match the git tag (`v0.3.1` for `0.3.1`)                                                                       |
| `edition`           | yes      | sqlm language version the package is written in                                                                             |
| `license`           | yes      | SPDX identifier                                                                                                             |
| `dialects`          | yes      | Dialects the package supports; checked against the project's dialect                                                        |
| `min_versions`      | no       | Minimum database version per dialect (`materialized` CTEs need Postgres 12+)                                                |
| `include`           | no       | Files that belong to the package; defaults to `sqlm.toml` plus all `.sqlm` files. Also defines what the content hash covers |
| `requires`          | no       | The file holding the package's `requires table` declarations. Needed only if the package references tables                  |
| `[package.exports]` | yes      | Map of import subpath to file. `"."` is the package root                                                                    |

Exports rules:

- Consumers import `<package>` for the root (`"."`) or `<package>/<subpath>`, e.g. `sqlm_utils/dedupe`. Only mapped files are importable. Importing an unmapped file is an error, even if the file exists.
- The map hides file layout, so files can move without breaking consumers.
- Files inside a package import each other freely, using relative paths.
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
- **One definition, many paths.** An item reachable as both `sqlm_utils` and `sqlm_utils/dedupe` is the same function. Deduplication merges identical calls to it whichever path they were imported through, and hover and go-to-definition point at the original.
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

- A specifier starting with `./` or `../` is a local file.
- A bare package name, `<package>`, resolves to that package's `"."` export.
- `<package>/<subpath>` resolves to that subpath in the package's exports map.
- `<package>` must be a key in the importing project's or package's own `[dependencies]`.
- Inside a package, bare specifiers resolve against that package's own dependencies, not the root project's. That's what lets two packages use different versions of a third.
- `tag` is the only version field in v1. `rev`, `branch` and semver ranges are later phases.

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
- Uses: developing a package next to a project, sharing modules across projects in a monorepo, and giving a deeply nested folder a short import name.
- Path dependencies are read live from disk. `sqlm.lock` records them by path, with no commit or content hash.
- A package fetched from git can't have path dependencies, since the path wouldn't exist on the consumer's machine. Fetching one that does is an error.

## Fetching and the lockfile

With no lockfile, sqlm fetches each tag and records what it got. With a lockfile, it fetches exactly the recorded commits and checks their hashes.

Fetching a dependency without a lockfile entry:

1. Resolve the tag to a commit with `git ls-remote <url> refs/tags/<tag>`. A missing tag is an error.
2. Download that commit (a GitHub tarball is faster than a clone; fall back to a shallow `git fetch` for other hosts).
3. Read the package's `sqlm.toml`. Check that `name` equals the dependency key, `version` matches the tag, `edition` is supported by this compiler, and `dialects` includes the project's dialect.
4. Compute the content hash over the files in `include`.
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
dependencies = ["sqlm_dates 0.1.0"]

[[package]]
name = "sqlm_dates"
version = "0.1.0"
source = "git+https://github.com/mostlind/sqlm_dates"
tag = "v0.1.0"
commit = "a81b07c2..."
hash = "sha256-91fe..."
```

**Content hash.** SHA-256 over the files matched by `include`, sorted by path. Each file contributes its relative path, a NUL byte, its byte length and its bytes. Line endings are normalized to LF first, so checkouts on Windows hash the same.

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

### Requirements bubble up

- The required tables of a build are the union across the whole dependency graph, direct and transitive.
- Every one must be bound in the root project. `sqlm check` lists each unbound requirement with the package chain that needs it, e.g. `stripe.charges (required by sqlm_stripe 0.2.0 via acme_finance 1.1.0)`.
- A package in the middle of the chain does not redeclare its dependencies' requirements. It declares a table only if its own code uses it.
- If two packages require the same table, they share one global binding in v1, and each package's declaration is checked against the real table separately.

### Inside the package

- The package sees exactly the declared columns. Extra columns on the real table are hidden, and `select *` expands only declared columns. Otherwise a package's exported row types would depend on each user's schema. A package that wants to pass extra columns through takes a row-polymorphic table parameter instead.

### Compatibility

Column declarations use bare `text` (or `text!`) for non-null and `text?` for nullable, matching parameter and `table { ... }` syntax.

| Declared         | User's column     | Result                                  |
| ---------------- | ----------------- | --------------------------------------- |
| `text` / `text!` | `text not null`   | OK                                      |
| `text?`          | `text not null`   | OK (non-null satisfies nullable)        |
| `text` / `text!` | `text` (nullable) | Error                                   |
| `bigint`         | `integer`         | Error in v1; known-safe widenings later |
| column declared  | column missing    | Error                                   |

Errors name the package, the declaration and column, and the place in the user's schema or `[table_bindings]`, never a line inside the package's code.

### Test fixtures

Because bindings live in config, a test can bind a required table to literal rows (`values`) instead of a real table. That makes unit tests for SQL possible with `sqlm test` and no database fixtures. This works for a project's own `requires` declarations too, not only packages.

## Versions and editions

Every dependency is an exact tag, and the dependency graph is used as written: nothing is unified or upgraded.

- **Root:** at most one version of a package. TOML keys are unique, so this mostly enforces itself. Two keys pointing at the same git URL with different tags are also an error.
- **Transitive:** if your project uses `sqlm_utils v0.4.0` and `sqlm_stripe` uses `sqlm_utils v0.3.1`, both are fetched and locked. Each package's imports resolve against its own dependencies, so the two copies never meet.
- **Why it's safe:** everything is inlined at compile time, so two versions don't conflict at runtime. Row types are structural, so a row produced by one version's function can feed the other's.
- **Generated names** must stay distinct across packages and versions, since two copies may both define a helper or alias with the same name.

**Editions.** `edition = "2026"` names the sqlm language version a package is written in. A newer compiler keeps compiling older editions, so syntax can change without breaking published packages. The compiler rejects an edition newer than it knows.

## Built-ins, stdlib and safety

This section is still being explored. The idea: database built-in functions come from importable stdlib modules, so it's clear which database each piece of code depends on. sqlm aims to support several databases, including the major warehouses.

### Three tiers

- **Prelude, imported automatically:** standard SQL available everywhere: `count`, `sum`, `avg`, `min`, `max`, `coalesce`, `cast`, operators. Nobody imports `count`.
- **Dialect modules, imported explicitly:** `from 'pg' import date_trunc, jsonb_build_object;`. Code with only prelude and `std` imports is portable by construction.
- **Portable `std` layer:** functions every database has but spells differently, compiled per dialect. Example: Postgres `date_trunc(part, timestamp)` versus BigQuery `DATE_TRUNC(date, part)` becomes one `std.date_trunc`. This is transpiler work, so add functions one at a time.

### What it gives packages

- **Imports become capabilities.** Dangerous functions (`dblink`, `pg_read_file`, `lo_import`) live in a module like `pg/unsafe`. A dependency importing it is visible in its imports, so it can be flagged when the package is installed. This replaces a separate allowlist of built-ins.
- **Dialect support can be checked.** A package's imports show which dialects it really supports, so the manifest's `dialects` field can be verified.
- **Extensions become packages.** If stdlib modules are typed signature files (`extern fn ...`, like TypeScript's `.d.ts`), then PostGIS, pgvector or Snowflake's semi-structured functions can be packages anyone contributes.

### Costs

- **The signature language is the hard part.** Built-ins are full of overloads and generics: `sum` accepts any numeric type, and its return type depends on the input type.
- **Explicit imports are tedious without help.** The language server needs an auto-import code action ("`date_trunc` isn't imported. Import from 'pg'?") and import completion, as TypeScript has.

### Safety defaults for dependencies

- Dependencies export only `fn` and `expr`. `query` and `mut` exist for `sqlm build` and `sqlm gen` in your own project, so a package never exports them, and installing one can't add a `delete` to your build.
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
| Version mismatch                 | The manifest's `version` doesn't match the tag                                           |
| Hash mismatch                    | Locked content changed (force-push or tampering)                                         |
| Path dependency in a git package | A package fetched from git declares a `path` dependency                                  |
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

## Build phases

Version 1 gets built in seven phases, local first and network last, so most of the work can be tested without touching GitHub. Each phase ends at a concrete check.

1. **Manifest and config.** Switch `sqlm.toml` parsing to the `toml` crate and parse `[package]`, `[package.exports]` (including `"."`), `[dependencies]` with `git` and `tag` (or `path`), the `requires` path and `[table_bindings]`, with the manifest errors from the errors table.
   - Done when: `sqlm_utils`'s manifest validates, and each malformed manifest produces its error.
2. **Imports and re-exports, with local packages.** Resolve bare specifiers, the `"."` root, subpaths and per-package dependency scope; add `from '...' export` re-exports (explicit relative re-exports only in v1); make an item reachable through several paths one definition. To test without git, support local path dependencies (`path = "../sqlm_utils"`, see Path dependencies), which also help when developing a package next to a project.
   - Done when: a project imports from a local package through both the root and a subpath, and deduplication merges identical calls imported through different paths.
3. **Required tables.** Add dotted `schema.table` support across `CREATE TABLE`, `requires table`, `FROM`/`JOIN`, and `sqlm schema pull`; implement the requires file and its package-wide scope, hidden extra columns, binding by name and through `[table_bindings]`, bubbling up through the graph, the compatibility rules, and errors pointing at the consumer's config or schema.
   - Done when: a Stripe-style fixture package compiles against a project whose table has a different name, and each compatibility case in the table above has a test.
4. **Git fetching and the lockfile.** `git ls-remote`, tarball download, manifest checks, the content hash, the cache, writing `sqlm.lock` (disambiguating multiple versions/commits when needed), fetching by SHA, and private repos through git credentials.
   - Done when: a project depending on `sqlm_utils` from GitHub builds from an empty cache; altered content fails the hash check; a locked build still works after its tag is deleted.
5. **CLI.** `add`, `remove`, `sync`, `update` and `tree`, plus automatic syncing in `check`, `build` and `gen`.
6. **Language server.** Local-cache-only package loading with a diagnostic/hint to run `sqlm sync` if a declared dependency isn't downloaded yet; go-to-definition into package sources and requires files, hover with bound tables, completion of package names and exported subpaths, auto-import that prefers the root, and binding errors with related locations.
7. **Release `sqlm_utils` v0.1.0.** Seed it with the functions everyone rewrites: latest row per key, dedupe, a soft-delete filter, a date spine, and a `rolling_avg` `expr`.
   - Done when: the journaling example in the sqlm repo imports `sqlm_utils` from GitHub instead of defining those functions itself.

## Later phases

Version 1 is exact tags from GitHub. Each phase below builds on it without changing imports or the lockfile format's meaning.

1. **Compiled-SQL diff on update.** `sqlm update --dry-run` shows the diff of compiled SQL for every query a package upgrade affects. Upgrades silently change the SQL that runs in production and possibly the query plan, so this makes them reviewable in a PR.
2. **Automatic semver checks.** Exported signatures are the API, so sqlm can diff them between versions. A removed export or column, a column that became nullable, or a changed parameter type requires a major bump. `sqlm publish` (or a CI check) enforces it, like `cargo-semver-checks`.
3. **More version forms.** `rev = "<sha>"`, `branch = "main"`, then semver ranges (`version = "^0.3"`) resolved against git tags, using the lockfile for reproducibility.
4. **Subdirectory packages.** `subdirectory = "packages/stripe"`, so one repo can hold several packages.
5. **Discovery and offline builds.** A `sqlm-package` GitHub topic that `sqlm search` queries, and `sqlm vendor` for builds that survive GitHub outages and deleted repos.
6. **Package authoring.** `sqlm test` with fixture-bound tables, snapshot tests of compiled output, compile-checked examples in docs, and a CI template that tests several Postgres versions. Also a `sqlm licenses` report.
7. **Registry.**
   - Published versions are immutable. They can be **yanked**: marked "don't choose this" without being deleted. Lockfiles that already pin a yanked version keep working, but new installs and updates skip it with a warning. It's for broken or insecure releases. GitHub tags have no equivalent; deleting one breaks new installs, which is why locked builds fetch by commit SHA.
   - Decide on namespaces (`@mostlind/utils` versus flat names), ownership transfer and verified publishers.
   - Generated documentation pages from doc comments, like docs.rs.
   - A cheap path: store packages as OCI artifacts on GHCR, as Helm charts can be. Hosting, auth and immutability come free, and the registry becomes mostly a search index and docs site.

## Open questions

Resolved for v1:

- [x] **Proposed defaults:** Extra columns on required tables stay hidden inside the package; two packages requiring the same table share one global `[table_bindings]` entry in v1.
- [x] **Wildcard re-exports (`export *`) & re-exporting from dependencies:** Disallowed in v1; explicit relative re-exports only.
- [x] **The edition format:** Year-based (`"2026"`).
- [x] **Built-ins before the stdlib exists:** Allow built-ins `sqlm` already types, minus a small safety denylist (`dblink`, `pg_read_file`, `pg_write_file`, `lo_import`, `lo_export`, `pg_execute_server_program`).
- [x] **LSP package fetching:** `sqlm lsp` never fetches over the network; it reads only from the local cache and surfaces a diagnostic/hint to run `sqlm sync` if a declared dependency is missing locally.

Still open (post-v1 / later phases):

- [ ] **Per-package binding overrides:** Whether two packages requiring the same table name can bind it to different physical tables (`[dependencies.x.table_bindings]`) later.
- [ ] **Stdlib:** Go ahead with prelude, dialect modules and `std`? What does the signature language look like for overloads and generic return types?
- [ ] **Hosts besides GitHub:** GitLab, Bitbucket and self-hosted git work through `git` itself, but the tarball shortcut is GitHub-specific.
- [ ] **Build manifest:** Whether `sqlm build` writes a manifest listing which package versions went into each compiled query, for auditing.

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
