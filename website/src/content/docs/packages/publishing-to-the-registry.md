---
title: Publishing to the Registry
description: Submit your sqlm package to the sqlm-packages registry by opening a pull request.
---

The [sqlm-packages](https://github.com/mostlind/sqlm-packages) repository is a lightweight name-to-Git-repository registry that lets anyone install your package by name with `sqlm add <name>`.

Each package lives in its own folder under `packages/<name>/package.toml`. Version numbers, exports, and dependencies live in your own repository's `sqlm.toml` and git tags, so you only need to open a PR once.

## Prerequisites

Before submitting to the registry, make sure your package repository:

1. Is **public** over `https://` (for example `https://github.com/your-org/my-package`).
2. Contains a valid `[package]` section in `sqlm.toml` at the repository root (see [Authoring Packages](/packages/authoring-packages/)).
3. Has at least one semver git tag starting with `v` (for example `v0.1.0`):

```sh
git tag v0.1.0
git push origin v0.1.0
```

4. Passes `sqlm check` cleanly on its own.

## 1. Fork and clone `sqlm-packages`

Fork [mostlind/sqlm-packages](https://github.com/mostlind/sqlm-packages) on GitHub and clone your fork:

```sh
git clone https://github.com/<your-username>/sqlm-packages.git
cd sqlm-packages
```

## 2. Add `packages/<name>/package.toml`

Create a folder under `packages/` matching your package's `[package].name` (lowercase letters, digits, and hyphens) and add a `package.toml` file inside it:

```toml title="packages/my-package/package.toml"
name = "my-package"
git = "https://github.com/your-org/my-package"
description = "Short one-line description of what your package provides."
license = "MIT"
dialects = ["postgres"]
homepage = "https://example.com"          # optional
tags = ["filters", "dates"]               # optional
```

### `package.toml` fields

| Field | Required | Description |
| :--- | :--- | :--- |
| `name` | Yes | Package name (`^[a-z][a-z0-9-]*$`); must match the folder name and `[package].name` in your repo's `sqlm.toml` |
| `git` | Yes | Public `https://` git URL (without trailing `/` or `.git`) |
| `description` | Yes | Concise description of the package |
| `license` | Yes | SPDX license identifier (for example `MIT`, `Apache-2.0`) |
| `dialects` | Yes | Non-empty list of supported SQL dialects (currently `["postgres"]`) |
| `homepage` | No | Optional `https://` documentation or project URL |
| `tags` | No | Optional list of lowercase kebab-case keyword tags |

## 3. Validate locally

Run the repository's validation script (requires Python 3.11+):

```sh
python3 scripts/validate.py --check-remote
```

This runs the exact checks CI performs:
- Valid TOML syntax and allowed fields
- Folder name matches `name`
- `git` URL is publicly reachable and has at least one `v*` release tag
- The latest tag contains a `sqlm.toml` whose `[package].name` matches `name`

## 4. Open a pull request

Commit your `packages/<name>/package.toml`, push to your fork, and open a pull request against `mostlind/sqlm-packages`.

Once merged, anyone can install your package directly by name:

```sh
sqlm add my-package
```

## Releasing new versions

You **do not** need to open another PR to `sqlm-packages` when you ship a new version. Push a new semver git tag (such as `v0.2.0`) to your own package repository:

- New users running `sqlm add my-package` will automatically pick up `v0.2.0`.
- Existing users can run `sqlm update my-package` (or `sqlm update my-package --tag v0.2.0`) to upgrade and relock `sqlm.lock`.
