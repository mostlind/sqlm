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

Only top-level `query` and `mut` definitions produce functions in the generated file (`fn` and `expr` helpers are inlined into their callers' compiled SQL).

For each entry point, `sqlm gen` emits:
- A typed row model (`@dataclass` in Python, `export interface` in TypeScript) with exact column nullability (`str | None`, `string | null`).
- An async function accepting your database connection/pool plus each `$param` with its inferred type.
- The compiled, parameterized Postgres SQL constant (`$1::text`, `$2::interval`, ...).
- Doc comments copied from your `.sqlm` definitions as Python docstrings or TypeScript JSDoc.

### Example Python (`asyncpg`) usage

```python
import asyncpg
from db import queries

conn = await asyncpg.connect(DATABASE_URL)
rows = await queries.get_user(conn, id="usr_123")
for row in rows:
    print(row.id, row.email)
```

### Example TypeScript (`pg`) usage

```ts
import { Pool } from 'pg';
import { getUser } from './db/queries';

const pool = new Pool({ connectionString: process.env.DATABASE_URL });
const rows = await getUser(pool, { id: 'usr_123' });
for (const row of rows) {
  console.log(row.id, row.email);
}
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
