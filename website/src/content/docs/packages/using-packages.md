---
title: Using Packages
description: Add git and local path packages, lock dependencies with sqlm.lock, and import helpers from packages like sqlm-utils.
---

`sqlm` supports sharing reusable `fn` and `expr` modules across projects via **git repositories** or **local path dependencies**, pinned deterministically with `sqlm.lock`.

## Adding a dependency

Add a package by name from the [sqlm-packages](https://github.com/mostlind/sqlm-packages) registry (automatically picks the latest semver `v*` tag, or pass `--tag` to pin a specific release):

```sh
sqlm add sqlm-test-lib
sqlm add sqlm-test-lib --tag v0.1.0
```

You can also add any git repository directly by URL, or use a local path dependency (useful for monorepos or developing a package locally):

```sh
sqlm add https://github.com/mostlind/sqlm-utils --tag v0.1.0
sqlm add --path ../sqlm-stripe
```

To point `sqlm add <name>` at a private or custom registry repository, pass `--registry <url>` or set `SQLM_REGISTRY_URL`.

`sqlm add` updates `[dependencies]` in `sqlm.toml`, fetches git sources into the local cache, and records the exact commit SHA and SHA-256 content hash in `sqlm.lock`:

```toml title="sqlm.toml"
[dependencies]
sqlm-utils = { git = "https://github.com/mostlind/sqlm-utils", tag = "v0.1.0" }
sqlm-stripe = { path = "../sqlm-stripe" }
```

```toml title="sqlm.lock"
# sqlm.lock (generated; commit it)
version = 1

[[package]]
name = "sqlm-utils"
version = "0.1.0"
source = "git+https://github.com/mostlind/sqlm-utils"
tag = "v0.1.0"
commit = "..."
hash = "sha256-..."
```

Commit `sqlm.lock` alongside `sqlm.toml` so teammates and CI always build against identical package sources.

## Importing from packages

Import from a package's root entrypoint or any declared subpath:

```sqlm title="sql/reports.sqlm"
from 'sqlm-utils' import exclude_soft_deleted, date_spine, rolling_avg;
-- or via a subpath export:
from 'sqlm-utils/dedupe' import latest_per_key;
```

Packages are resolved strictly from `[dependencies]` in your `sqlm.toml`. Transitive dependencies are private to the package that uses them unless explicitly re-exported.

## Managing dependencies

```sh
# Fetch missing git packages and verify content hashes against sqlm.lock
sqlm sync

# Update a git dependency to the latest (or specific) semver tag and relock
sqlm update sqlm-test-lib
sqlm update sqlm-test-lib --tag v0.2.0

# Remove a dependency and prune unused lockfile entries
sqlm remove sqlm-utils

# Inspect the dependency graph, versions, dialects, and required tables
sqlm tree
```

During `sqlm check`, `sqlm build`, and `sqlm gen`, `sqlm` reads from the local cache without hitting the network. If a git dependency hasn't been fetched yet, run `sqlm sync`.

## Starter library: `sqlm-utils`

`packages/sqlm-utils` in the repository includes common Postgres helpers you can use or fork:

- `exclude_soft_deleted($t)` — filters `deleted_at is null` while preserving all other columns
- `latest_per_key($t)` — keeps the newest row per `id` by `updated_at` (`distinct on`)
- `dedupe($t)` — keeps the earliest row per `id` by `created_at`
- `date_spine($start, $end)` — contiguous daily calendar series
- `rolling_avg($val, $order_by, $interval)` — time-range rolling average window expression
