---
title: Code Generation
description: Generate typed Python (asyncpg) and TypeScript (pg) modules directly from your checked .sqlm queries.
---

Alongside plain SQL (`sqlm build`), `sqlm gen` generates zero-magic, strongly typed database wrapper modules for **Python (`asyncpg`)** and **TypeScript (`pg`)** directly from your inferred query signatures.

## Configuring targets in `sqlm.toml`

Add one or more `[[gen]]` blocks to `sqlm.toml`:

```toml title="sqlm.toml"
schema = ".sqlm/schema.sql"
dialect = "postgres"
sources = ["sql"]

[[gen]]
lang = "python"
driver = "asyncpg"
out = "src/db/queries.py"

[[gen]]
lang = "typescript"
driver = "pg"
out = "src/db/queries.ts"

[gen.type_overrides]
numeric = "number"
```

Run `sqlm gen` with no arguments to regenerate every configured target:

```sh
sqlm gen
```

Or run a one-off generation from the CLI:

```sh
sqlm gen --lang typescript --driver pg --type-override numeric=number --out src/db/queries.ts
```

## What gets generated

Only top-level `query` / `query one` and `mut` / `mut one` definitions produce functions in the generated file (`fn` and `expr` helpers are inlined into their callers' compiled SQL).

For each entry point, `sqlm gen` emits:
- A typed row model (`@dataclass(frozen=True)` in Python, `export interface` in TypeScript) with exact column nullability (`str | None`, `string | null`).
- An async function accepting your database connection/pool plus each `$param` with its inferred type.
- Doc comments from your `.sqlm` definitions carried through as Python docstrings or TypeScript JSDoc.
- The compiled, parameterized Postgres SQL constant (`$1::text`, `$2::interval`, ...).

### Return types & single-row cardinality

| Definition | Python (`asyncpg`) | TypeScript (`pg`) |
| :--- | :--- | :--- |
| `query` / `mut` (returning rows) | `list[Row]` (via `conn.fetch`) | `Promise<Row[]>` |
| `query one` / `mut one` (provably 1 row) | `Row` (via `conn.fetchrow`) | `Promise<Row>` |
| `query one` / `mut one` (0 or 1 row) | `Row \| None` (via `conn.fetchrow`) | `Promise<Row \| null>` |
| `mut` (no `returning`) | `None` (via `conn.execute`) | `Promise<void>` |

### Python (`asyncpg`) parameter conventions

When an entry point has parameters, Python functions use **keyword-only arguments** after `conn` (`*`), and every nullable `$param?` defaults to `= None` regardless of parameter order:

```python
import asyncpg
from db import queries

conn = await asyncpg.connect(DATABASE_URL)

# `query one get_user($id text)` -> GetUserRow | None
user = await queries.get_user(conn, id="usr_123")
if user is not None:
    print(user.id, user.email)

# Nullable filters default to None
issues = await queries.list_issues(conn, project_id=1, search="LSP")
```

### TypeScript (`pg`) usage

```ts
import { Pool } from 'pg';
import { getUser, listIssues } from './db/queries';

const pool = new Pool({ connectionString: process.env.DATABASE_URL });

// `query one get_user($id text)` -> Promise<GetUserRow | null>
const user = await getUser(pool, { id: 'usr_123' });
if (user) {
  console.log(user.id, user.email);
}

const issues = await listIssues(pool, { projectId: 1, search: 'LSP' });
```

## Custom type overrides

By default, `numeric` maps to `Decimal` in Python and `string` in TypeScript to avoid floating-point precision loss. Override any Postgres type mapping per target under `[gen.type_overrides]` or via `--type-override <pg>=<target>`:

```toml
[[gen]]
lang = "typescript"
driver = "pg"
out = "src/db/queries.ts"

[gen.type_overrides]
numeric = "number"
timestamptz = "string"
```
