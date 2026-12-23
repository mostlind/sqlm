---
title: Editor & LSP
description: Syntax highlighting, live type diagnostics, hover, completions, auto-imports, and Show Compiled SQL in VS Code, Cursor, and Open VSX editors.
---

`sqlm` ships with a built-in Language Server Protocol server (`sqlm lsp`) and a VS Code-compatible extension that works in **VS Code**, **Cursor**, **Antigravity IDE**, **Windsurf**, and **VSCodium**.

## Features

- **Syntax highlighting** for `.sqlm`, `sqlm.toml`, and `sqlm.lock` files.
- **Live diagnostics** as you type — syntax errors, unresolved imports, unknown tables or columns, type & nullability mismatches, and Postgres overload errors.
- **Hover** — shows inferred row types, parameter types, CTE materialization info, and Markdown doc comments across files and packages.
- **Context-aware completions** — top-level definition snippets (`query`, `query one`, `mut`, `mut one`, `fn`, `expr`, `requires table`), columns after `alias.`, `$params`, schema tables, local/exported `fn` and `expr` definitions, bundled Postgres built-ins, and file/package import paths.
- **Auto-imports** — accepting a completion for an exported function from a dependency or `pg/unsafe` automatically inserts the `from '...' import ...;` statement at the top of the file.
- **Go to definition, Find references, and Rename** — works across `.sqlm` modules and jumps directly into `.sqlm/schema.sql`.
- **Signature help** — parameter hints while typing `fn(...)`, `expr(...)`, and Postgres built-in calls.
- **Show Compiled SQL** — run **`sqlm: Show Compiled SQL`** from the Command Palette to inspect the compiled Postgres SQL for the current file side by side.

## Configuration

Platform `.vsix` builds bundle the `sqlm` binary automatically. If you want the extension to use a specific `sqlm` binary (such as one installed via PyPI or a local debug build), configure `sqlm.serverPath` in `.vscode/settings.json`:

```json title=".vscode/settings.json"
{
  "sqlm.serverPath": "sqlm"
}
```

Or point directly to an absolute binary path:

```json title=".vscode/settings.json"
{
  "sqlm.serverPath": "/path/to/sqlm"
}
```

## Using the LSP in other editors

Any editor with LSP support (Neovim, Helix, Zed, Emacs) can start the language server directly over stdio:

```sh
sqlm lsp
```

Attach it to `.sqlm` files with your project root set to the directory containing `sqlm.toml`.
