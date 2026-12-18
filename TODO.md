# sqlm TODO

Post-v0.1.0 backlog and design topics to revisit after dogfooding `sqlm` on real projects.

## Grammar & schema coverage

- [x] **Set operations:** `UNION [ALL]`, `INTERSECT`, `EXCEPT` (and unified row-type/nullability inference across branches).
- [x] **Window functions:** `OVER (PARTITION BY ... ORDER BY ... ROWS/RANGE ...)` and window-specific return types (`row_number()`, `rank()`, `dense_rank()`, `ntile()`, `percent_rank()`, `cume_dist()`, `lag()`, `lead()`, `first_value()`, `last_value()`, `nth_value()`, and window aggregates).
- [x] **Core analytics expressions:** `DISTINCT ON (...)`, `EXISTS (...)`, `BETWEEN` / `NOT BETWEEN`, `EXTRACT(...)`, and `date_trunc(...)`.
- [ ] **More Postgres query features:** `AT TIME ZONE`, `ARRAY[...]`, JSON operators (`->`, `->>`, `#>`, `#>>`, `@>`), and `ON CONFLICT (...) DO NOTHING / DO UPDATE` upserts.
- [ ] **Nested deduplication:** Catch identical `fn` calls that appear across _different_ functions within the same compiled statement (iterative dedupe or origin-tagged subqueries).
- [ ] **Schema DDL:** `CREATE TYPE ... AS ENUM`, `CREATE VIEW`, composite types, `ALTER TABLE`, and optional multi-file / migrations-folder or live-DB introspection.
- [ ] **Outer-scope arguments:** Decide whether `active_users(o.placed_at)` should compile to `JOIN LATERAL` (never lifted into a CTE).
- [ ] **Alias scoping:** Decide between standard SQL (clear error when using a `select` alias in `where`/`having`) vs DuckDB-style alias expansion.

## Codegen ergonomics

- [ ] **Single-row / optional-row queries:** Design how to express single-row returns (`Row | None` / `Row | null` instead of `list[Row]` / `Row[]`) — e.g. `query_one` / annotation vs inferring from `LIMIT 1`.
- [ ] **Additional drivers:** `psycopg` (Python, `%s` placeholders) alongside `asyncpg`.
- [ ] **End-to-end codegen runtime tests:** Execute generated Python and TypeScript functions against real Postgres in CI and assert runtime types match static types.

## Tooling & formatter

- [ ] **VS Code "Run SQL" action:** Right-click a `query` / `fn` / `mut` (or CodeLens) to compile and execute it against the configured Postgres database (`DATABASE_URL` / `.env`) and display results in VS Code.
- [ ] **Formatter (`sqlm fmt`):** Format `.sqlm` files using the lossless `rowan` CST, with an optional `sqlm.toml` setting to enforce one clause order (`from`-first vs standard `select`) per project.
- [ ] **LSP polish:**
  - Column-level hover (`u.email` shows `text!`) and go-to-definition from a column straight to its `CREATE TABLE` column in `schema.sql`.
  - Incremental per-file caching in `sqlm lsp` for large projects.
  - Hint diagnostic when a `with x as materialized` binding is only referenced once, or when a duplicate call duplicates an existing `with` binding.
  - Optional declared return types (`fn f(...) returns {id bigint!, ...}`) for documentation/stability checks.

## Release & distribution

- [x] Package and smoke-test a platform `.vsix` locally with the bundled `sqlm` binary (`./scripts/package-vsix.sh` / `vsce package --target`).
- [ ] Cut `v0.1.0` tag and verify `.github/workflows/release.yml` (GitHub Releases, Homebrew tap, PyPI wheels via `maturin`, npm platform packages, VS Code Marketplace / Open VSX).
