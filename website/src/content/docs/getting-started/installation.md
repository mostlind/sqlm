---
title: Installation
description: Install the sqlm CLI from PyPI and set up the editor extension.
---

`sqlm` ships as a single native binary published via PyPI wheels (macOS, Linux, and Windows), plus an editor extension with syntax highlighting and a built-in language server.

## Install the CLI (PyPI)

Using [uv](https://docs.astral.sh/uv/) (recommended — installs `sqlm` globally onto your `PATH`):

```sh
uv tool install sqlm
```

Or with `pip` / `pipx`:

```sh
pipx install sqlm
# or inside a virtual environment:
pip install sqlm
```

Verify the installation:

```sh
sqlm --version
```

## Editor Extension

The `sqlm` extension works in **VS Code**, **Cursor**, **Antigravity IDE**, **Windsurf**, and **VSCodium**. Platform releases bundle the `sqlm` binary so diagnostics, hover types, and completions work right away.

- **VS Code Marketplace / Open VSX:** Search for **`sqlm (Modular SQL)`** in the Extensions view (`Cmd+Shift+X` / `Ctrl+Shift+X`).
- **GitHub Releases (`.vsix`):** Download the platform `.vsix` matching your OS (for example `sqlm-darwin-arm64.vsix`) from [GitHub Releases](https://github.com/mostlind/sqlm/releases) and install it:

```sh
code --install-extension sqlm-darwin-arm64.vsix
```

If you want the editor to use a specific `sqlm` binary instead of the bundled one, set `sqlm.serverPath` in your editor settings. See [Editor & LSP](/tooling/editor-lsp/) for details.

## AI Coding Agent Skill

`sqlm` ships an agent skill in the repository ([`skills/sqlm/SKILL.md`](https://github.com/mostlind/sqlm/blob/main/skills/sqlm/SKILL.md)) and a compact reference at [`/llms.txt`](/llms.txt) so coding agents (Antigravity, Claude Code, Codex, Cursor) know `.sqlm` syntax, cardinality rules, and codegen conventions on turn one:

```sh
npx skills add mostlind/sqlm
```

## Building from Source

If you prefer building directly from the Rust workspace (requires Rust stable):

```sh
git clone https://github.com/mostlind/sqlm.git
cd sqlm
cargo build --release -p sqlm
```

The compiled binary is written to `target/release/sqlm`.
