# sqlm (Modular SQL)

Syntax highlighting and language server support for `.sqlm` modular Postgres SQL files.

## Features

- Syntax highlighting for `.sqlm` (`from '...' import ...;`, `fn` / `export fn`, `query`, `mut`, `$params`, `materialized` / `not materialized`, and Postgres SQL).
- Live parse, resolve, type, and nullability diagnostics against `schema.sql` / `sqlm.toml`.
- Hover with inferred row signatures (`{id bigint!, email text!, deleted_at timestamptz?}`), materialization info, and doc comments.
- Go to definition across `.sqlm` modules and into `schema.sql`.
- **sqlm: Show Compiled SQL** command to preview compiled plain Postgres SQL side-by-side.
- Context-aware completion (`alias.`, `$params`, tables/functions, keywords, module import paths, and exported functions), signature help, find references, and workspace-wide rename.

## Installation

- **VS Code:** Install from the Visual Studio Marketplace.
- **Antigravity IDE / Cursor / VSCodium:** Install from Open VSX or sideload a `.vsix` from GitHub Releases (`Extensions` -> `...` -> `Install from VSIX...`, or `antigravity --install-extension sqlm-<target>.vsix`).

## Settings

- `sqlm.serverPath`: Optional custom path to the `sqlm` binary. Packaged platform installs bundle the `sqlm` binary automatically. If `sqlm` is not installed, syntax highlighting still works without the language server.
