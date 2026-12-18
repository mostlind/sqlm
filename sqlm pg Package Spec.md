# sqlm pg Package Spec

Dec 12, 2026 · @M · Updated Dec 18, 2026

`pg` is an ordinary sqlm package of `.sqlm` text files that declares a typed signature for every Postgres built-in, generated from the database's own catalog. Safe built-ins for the project's configured `dialect` are in scope globally without explicit imports; unsafe built-ins live in `pg/unsafe` and must be imported explicitly (`from 'pg/unsafe' import pg_read_file;`). sqlm bundles tagged snapshots of multiple Postgres major versions inside the binary as offline defaults, while still allowing projects and packages to pin or override `pg` (and install extensions like `pgvector` or `postgis`) as a normal package in `[dependencies]`.

## Goal and scope

Every function call in a `.sqlm` file should be checked against a real signature: right name, right argument types, a known return type and nullability.

- **In scope:** the database's own built-ins (functions, aggregates, window functions, set-returning functions), how they are declared, how they are generated, and how a project imports them.
- **Out of scope:** helper functions written in sqlm itself, such as filling missing weeks in a time series. Those belong in `sqlm_utils` or other packages.
- **Postgres first.** Warehouses come later through the same signature language, written by a generator per dialect where the dialect exposes its catalog.

## Where sqlm is today

sqlm v0.1.4 knows 33 built-in names, and treats every other call as type `unknown` without an error.

- The 33 names (`count`, `sum`, `date_trunc`, `lag`, `length` and others) are hand-written cases in `match` blocks in `crates/sqlm/src/types.rs`.
- Type compatibility is a separate hand-written rule set (`types_compatible` in the same file): numeric widening, `date` to `timestamp`, `timestamp` to `timestamptz`, string literals.
- Any other call is accepted with return type `unknown`. Checked on Dec 11, 2026 with `sqlm check`:

```sql
query typo() as (from messages m select lenght(m.content) as n);
-- typo() → {n unknown?}        no error for the misspelling

query danger() as (from messages m select pg_read_file('/etc/passwd') as f);
-- danger() → {f unknown!}      no error for a superuser-only function
```

Postgres 16 ships 3,286 function signatures. Covering them by hand is not realistic, and every uncovered call silently weakens the type checker.

## Where built-ins come from

A dialect is split between the compiler and a package. Anything that changes how code parses, which types exist, or what codegen emits is built into sqlm, per dialect. A list of things you can call is a package.

| Source | How it's imported | Written by | Contents |
| --- | --- | --- | --- |
| The compiler's Postgres dialect | Always available | Hand, in the compiler (`builtin_pg()`) | Grammar (`::`, `distinct on`, quoting, `$1` parameters); base types, their aliases and literal typing (including untyped `unknown` string literals); implicit casts, `typcategory` and `typispreferred`; overload resolution; codegen output per base type and driver; case folding; CTE semantics; typing of SQL syntax that isn't a function (`coalesce`, `nullif`, `greatest`, `least`, `cast`, `extract`, `case`) |
| `pg` package, root export | Always in scope globally when `dialect = "postgres"` (also importable explicitly to disambiguate or alias) | Generated from `pg_proc` | Every safe Postgres built-in. Bundled in the binary for recent major versions, overridable via `[dependencies]` |
| `pg` package, `unsafe` export | Explicit: `from 'pg/unsafe' import pg_read_file;` | Generated | Functions an ordinary role can't run, or that act outside the query (see Safety) |

`coalesce`, `nullif`, `greatest` and `least` have no rows in `pg_proc`. Postgres parses them as syntax, so the compiler handles them itself and no package declares them. Their typing is still per dialect: Postgres's `greatest` ignores nulls, BigQuery's returns null if any argument is null.

**Standard aggregates.** `count`, `sum`, `avg`, `min` and `max` come from the dialect package like every other safe built-in, so they are always in scope and keep their exact database return types:

| Call | Postgres returns | BigQuery returns |
| --- | --- | --- |
| `count(*)`, `count(x)` | `bigint`, never null | `INT64`, never null |
| `sum` of a 64-bit int | `numeric` | `INT64` (errors on overflow) |
| `avg` of an int | `numeric` | `FLOAT64` |
| `min`, `max` | input type | input type |
| Empty or all-null input | null (count gives 0) | null (count gives 0) |

The compiler knows only the list of names every dialect package must provide, never their types.

**Bundled defaults + package overrides (hybrid distribution).** `pg` is generated and versioned in its own repo using the exact same `.sqlm` `extern` format as any package, but sqlm embeds tagged snapshots for multiple recent Postgres major versions (e.g. 15, 16, 17) directly in the binary. A project selects a bundled version with an optional `dialect_version` in `sqlm.toml` (defaulting to the newest bundled version), so `sqlm init` and `sqlm check` work offline with no `pg` entry required in `[dependencies]`. When a newer Postgres release ships before `sqlm` is updated (or a project wants an exact pinned tag), adding `pg = { git = ..., tag = "v18.0.0" }` to `[dependencies]` overrides the bundled snapshot. Database extensions (`pgvector`, `postgis`) are always separate packages.

**No canonical type set.** Signatures are written in their dialect's base types (`bigint`, `timestamptz` for Postgres; `INT64`, `TIMESTAMP` for BigQuery). sqlm doesn't define its own types mapped onto each database, because every such mapping is lossy somewhere (`timestamp` against `DATETIME`, `numeric` against `NUMERIC`/`BIGNUMERIC`). A warehouse gets its own compiler dialect and its own package built the same way, such as `bigquery`.

Code that imports nothing from `pg` uses only the standard aggregates and SQL syntax, and still compiles per dialect.

## Signature language

A built-in is declared with `extern`: a signature with no body, like a TypeScript `.d.ts` file. The compiler emits the call using the `extern`'s original name (even if imported under an `as` alias). Types in signatures are the dialect's base types, defined in the compiler.

```sql
export extern strict immutable expr date_trunc($field text, $source timestamptz) returns timestamptz;
export extern strict immutable expr date_trunc($field text, $source interval) returns interval;
export extern stable expr now() returns timestamptz!;
export extern immutable expr concat(...$args any) returns text!;
export extern window lag<T>($value T) returns T?;
export extern window row_number() returns bigint!;
export extern agg array_agg<T: nonarray>($value T) returns T[];
export extern strict immutable fn generate_series($start bigint, $stop bigint) returns table { generate_series bigint! };
export extern strict immutable fn jsonb_each($from_json jsonb) returns table { key text!, value jsonb };
```

### Kinds

Four kinds match `pg_proc.prokind` and `proretset`. A call outside its kind's position is an error.

| Kind | Postgres | Callable in |
| --- | --- | --- |
| `extern expr` | `f`, not set-returning | `select`, `where`, `on`, `having`, `order by` |
| `extern agg` | `a` | Aggregate positions, and with `over (...)` as a window aggregate |
| `extern window` | `w` | Only with `over (...)` |
| `extern fn` | `f`, set-returning | `from`, `join`, `with`, like a table `fn` |

A set-returning function's columns come from its `OUT` parameters (`jsonb_each` gives `key`, `value`). One that returns `SETOF` a single type has one column named after the function, as in Postgres. Single-row functions with `OUT` parameters (`proretset = false`, `OUT` params present — e.g. `pg_identify_object`, `parse_ident`) are also emitted as `extern fn` (or excluded if their return type is untyped `record`), never as scalar `extern expr ... returns record`.

Special-form notes:
- `count(*)` is represented via a special-cased zero-argument / star overload on `count` (since `*` is not a typed expression).
- Ordered-set and hypothetical-set aggregates (`pg_aggregate.aggkind IN ('o', 'h')`, e.g. `percentile_cont`, `mode`) require `WITHIN GROUP (ORDER BY ...)` and are excluded by the generator until grammar supports `WITHIN GROUP`.
- Functions returning anonymous `record` or `SETOF record` (e.g. `jsonb_to_recordset`) depend on a call-site `AS t(a int, b text)` column list and are excluded alongside `internal`/`cstring` in v1.

### Overloads

Several `extern` declarations may share a name. Overload resolution belongs to the compiler's dialect, since databases coerce differently (BigQuery uses a lattice of supertypes, not a cast count). The Postgres dialect picks one the way Postgres does:

1. An exact match on argument types.
2. Otherwise, the candidate reachable with the fewest implicit casts from `pg_cast`.
3. **Untyped string literals (`unknown`):** In Postgres, bare quoted literals like `'2026-01-01'` have type `unknown`, not `text`, and can coerce to any candidate parameter type via its type input function (even when `pg_cast` has no implicit cast from `text`, as with `text -> timestamptz`).
4. **Tie-breaking with `typcategory` and `typispreferred`:** Many numeric types share a 1-cast distance (e.g. `integer` implicitly casts to `bigint`, `numeric`, `real`, and `double precision` in one step). Ties are broken using `pg_type.typcategory` and `pg_type.typispreferred` (e.g. `double precision` in numeric, `text` in string), loaded into `builtin_pg()` alongside `pg_cast`.
5. Two candidates still tied → an error listing both, with a hint to add a `cast`.

Default arguments are expanded into one overload per arity, so the signature language needs no default syntax.

### Type variables

Postgres's polymorphic pseudo-types map to type variables. sqlm doesn't invent its own generics.

| Postgres | sqlm | Rule |
| --- | --- | --- |
| `anyelement` | `T` | Every `T` in one call is the same type |
| `anyarray` | `T[]` | Array of the same `T` |
| `anynonarray` | `T: nonarray` | `T`, and not an array |
| `anycompatible` and its array and non-array forms | `C: compatible` | The common type of all `C` arguments, found through implicit casts |
| `"any"` | `any` | Each argument independent and unchecked. Only for variadics like `concat` and `format` |

Deferred until schema parsing supports enums and range types: `anyenum` (`T: enum`), `anyrange` (`range<T>`), and `anymultirange` (`multirange<T>`).

### Nullability

Parameters carry no `?`. The return type's nullability follows these rules:

- **`strict`** (`proisstrict`): In Postgres, `STRICT` (`RETURNS NULL ON NULL INPUT`) guarantees `NULL` in ⇒ `NULL` out, *not* that non-`NULL` inputs can never return `NULL`. A `strict` declaration without `?` means the result is nullable iff some argument is nullable (`date_trunc('day', created_at)` is `timestamptz?` when `created_at` is nullable and `timestamptz!` when it isn't).
- **A `?` on a `strict` return** means `NULL` is possible even from non-null input. The generator's `overrides.sqlm` must mark these — in particular auditing regex matches (`regexp_match`, `regexp_substr`), JSON/JSONB lookup (`jsonb_extract_path`, `jsonb_extract_path_text`, `jsonb_path_query_first`), array lookups (`array_position`), window navigation (`lag`, `lead`, `first_value`, `nth_value`), `to_reg*`, and `current_setting(name, true)` — so codegen does not unsoundly emit non-optional types.
- **Not `strict`:** the return type says `!` or `?` explicitly.
- **Array elements:** Postgres arrays have no non-null element constraint, so `unnest(text[]!)` yields a nullable `text?` column even when the array itself is non-null.
- **`agg`:** nullable when the input is nullable, there's no `group by`, or there's a `filter` (or an explicit window frame that can be empty). A `!` return (`count`) means never null.

### Volatility

`immutable`, `stable` or `volatile` comes from `provolatile`. The compiler must not merge two identical calls whose body includes a `volatile` function (`random()`, `clock_timestamp()`), since merging changes the result.

## The generator

A script in the `pg` package's own repo reads a running Postgres catalog and writes the package's `.sqlm` files. The output is committed there, so every regeneration is a reviewable diff and a new tag. The generator is not a sqlm command.

```sh
# in the sqlm-pg repo, against a fresh initdb
scripts/generate --database-url postgres://localhost/postgres
```

### Package layout

```
sqlm-pg/
  sqlm.toml
  src/pg.sqlm        generated: every safe built-in
  src/unsafe.sqlm    generated: see Safety
  overrides.sqlm     hand-written: facts the catalog lacks (hashed like any .sqlm file)
  scripts/generate
```

```toml
# sqlm-pg/sqlm.toml
[package]
name = "pg"
version = "16.0.0"
edition = "2026"
license = "MIT"
dialects = ["postgres"]
min_versions = { postgres = "16" }

[package.exports]
"."      = "src/pg.sqlm"
"unsafe" = "src/unsafe.sqlm"
```

```toml
# a project's sqlm.toml — optional; omit to use the newest bundled version
dialect = "postgres"
dialect_version = "16"

# or override with a newer/pinned package version before upgrading sqlm:
[dependencies]
pg = { git = "https://github.com/mostlind/sqlm-pg", tag = "v18.0.0" }
```

The package's major version is the Postgres major version it was generated from: `pg` 16.x for Postgres 16, 17.x for Postgres 17. The `pg` package requires no tables.

**Versions across a build.** Each package may rely on its `dialect_version` (bundled) or pin its own `pg` tag, so packages can be developed and tested independently, and is type-checked against that version. The root project's active `pg` (from `[dependencies]` if overridden, otherwise the bundled snapshot selected by `dialect_version` or the newest bundled version) stands for the target database. While checking each package, the compiler records every `extern` call site's concrete argument types, resolved return type, nullability/strictness, and volatility. At the root, each recorded call site is **re-resolved** against the root's `pg` and must pick a single unambiguous overload with the same return type, nullability/strictness, and volatility. That catches a package using a Postgres 17 function in a project running Postgres 16, as well as new overload ambiguities. Package `min_versions` are checked against the root's active `pg` major version. Details are in the packages spec, under Dialect package versions.

### What the catalog holds

Counted on Postgres 16.15, `pg_catalog` schema, Dec 12, 2026:

| Item | Count |
| --- | --- |
| Function signatures | 3,286 (3,114 functions, 157 aggregates, 15 window) |
| Distinct names | 2,694 |
| Signatures left after dropping internal types | 2,552 under 1,968 names |
| `strict` | 2,929 (89%) |
| Set-returning | 100 |
| With `OUT` parameters | 126 |
| Variadic | 35 |
| With default arguments | 30 |
| Polymorphic return type | 92 |
| Volatility | 2,386 immutable, 641 stable, 259 volatile |
| With a description | 3,281 |
| Casts | 117 implicit, 77 assignment, 35 explicit |
| Operators | 799 under 74 symbols |

### Mapping

1. Read every function in `pg_catalog`. Drop the 734 that take or return `internal`, `cstring`, `trigger`, or handler types (planner and type input/output internals), plus functions returning anonymous `record` / `SETOF record` and ordered-set/hypothetical-set aggregates (`aggkind IN ('o', 'h')`).
2. Kind from `prokind`, `proretset`, and presence of `OUT` parameters (non-SRF functions with `OUT` params become `extern fn`, not `extern expr`); `strict` from `proisstrict`; volatility from `provolatile`.
3. Parameter names from `proargnames`, falling back to `$arg1`, `$arg2`. Types from `format_type`, with pseudo-types mapped as in Type variables.
4. Each default argument becomes one more overload with fewer parameters.
5. `OUT` parameters become the columns of an `extern fn`'s returned table.
6. The description from `obj_description(oid, 'pg_proc')` becomes the doc comment, so hover shows "truncate timestamp with time zone to specified units" with no extra work.
7. Execute privilege for `public` decides `pg` or `pg/unsafe` (see Safety).
8. A hand-written `overrides.sqlm` applies last, for facts the catalog lacks. Example: `lag` and `lead` return null at the edge of the window, and `row_number` and `count` are never null.

### The cast table and type categories

Implicit casts between base types belong to the compiler's dialect, not the package: they're part of the type system, like the base types themselves. The generator reads the 117 implicit casts from `pg_cast` plus `typcategory` and `typispreferred` from `pg_type` (needed to break 1-cast ties during overload resolution), and writes them as data for the sqlm repo (a generated table that `builtin_pg()` loads), replacing today's hand-written `types_compatible` rules. A warehouse dialect brings its own cast rules the same way. Casts to and from extension types, if ever needed, would be declared by the extension package next to its `extern type`.

### Operators

`pg_operator` has the same shape: 799 operators, overloaded by argument type (`->>` on `jsonb` takes `text` or `integer`). They can be generated the same way later. That also covers the JSON operators on the TODO list.

## Extension types and codegen

An extension package (pgvector, PostGIS) declares its types as opaque, with no codegen syntax in the language:

```sql
-- in a pgvector package
export extern type vector;
export extern strict immutable expr cosine_distance($a vector, $b vector) returns double precision;
```

Without a codec registered in the driver, asyncpg and node-postgres pass these types as text (as we understand them; not yet tested against a pgvector database):

| | Out (a row) | In (a parameter) |
| --- | --- | --- |
| `vector` | `"[0.1,0.2,0.3]"` | `"[0.1,0.2,0.3]"`, which works because sqlm emits `$1::vector` |
| `geometry` | hex WKB: `"0101000020E6100000..."` | WKT: `"SRID=4326;POINT(-71.06 42.36)"` |

Rules:

- **`extern type` is nominal by database type name,** not distinct per package. Because Postgres types are global per database, a column `embedding vector(1536)` or `location geometry(Point, 4326)` in `schema.sql` unifies with `extern type vector` / `extern type geometry` after stripping type modifiers.
- **Opaque types generate `str` / `string`,** matching what drivers return without a codec. Today unknown types generate `Any` / `unknown`.
- **Convert at the SQL boundary.** The recommended practice, and the one that adds nothing to the language: extension packages export conversions to base types codegen already knows. Then the format is the same in both directions, unlike `geometry` above.

```sql
-- in a postgis package
export extern strict immutable expr st_asgeojson($g geometry) returns text;
export extern strict immutable expr st_geomfromgeojson($json text) returns geometry;

-- a project
query places_near($pt_geojson text, $meters double precision) as (
  from places p
  where st_dwithin(p.location::geography, st_geomfromgeojson($pt_geojson)::geography, $meters)
  select p.id, p.name, st_asgeojson(p.location) as location
);
```

```python
@dataclass(frozen=True)
class PlacesNearRow:
    id: int
    name: str
    location: str          # GeoJSON, the same format in and out
```

- **Codecs are the project's choice.** A project that registers a driver codec (`register_vector(conn)` from `pgvector.asyncpg`) says so in `[gen.type_overrides]`. Two gaps in today's override, which inserts the type text verbatim: it can't add an import, and in and out can differ. In TypeScript, `pgvector.registerTypes(client)` makes outputs `number[]`, but inputs still need `pgvector.toSql(arr)`, because node-postgres sends a JS array as `{1,2,3}`. A proposed shape:

```toml
[gen.type_overrides]
vector = { type = "numpy.ndarray", import = "import numpy" }
geometry = { out = "str", in = "str" }   # separate types when the directions differ
```

- An override is a promise sqlm can't check: if the codec isn't registered on that connection, the annotation is wrong at runtime.
- Later, an extension package could suggest overrides in its manifest, which `sqlm add` prints as a hint. Still not language syntax.

## Safety

A function lands in `pg/unsafe` when an ordinary role can't run it, or when it has side effects outside the query. Importing `pg/unsafe` is visible in a module's imports, so `sqlm add` can flag a dependency that does.

- **From privileges, automatically:** 62 signatures (51 names) on a fresh Postgres 16 install aren't executable by `public`. Examples: `pg_read_file`, `pg_read_binary_file`, `pg_stat_file`, `pg_ls_dir`, `lo_import`, `lo_export`, `pg_reload_conf`, `pg_backup_start`. The generator runs against a fresh `initdb` so a production database's custom grants never leak in.
- **From the overrides file, by hand:** functions `public` can run that still act outside the query. Checked on the same install, all of these are executable by `public`:

| Function | Effect |
| --- | --- |
| `pg_terminate_backend`, `pg_cancel_backend` | Ends or cancels another session (Postgres still checks roles at run time) |
| `set_config` | Changes session settings |
| `pg_sleep` | Holds a connection open |
| `pg_advisory_lock` and its family | Takes locks that outlive the query |
| `pg_notify` | Sends a notification to listeners |
| `nextval`, `setval` | Changes sequences, inside a read-only `query` |
| `lo_unlink` | Deletes a large object |

`volatile` alone isn't a safety signal: `random()` is volatile and harmless.

Until unknown calls become errors (phase 6), the packages spec uses the functions listed here as its stopgap denylist for dependencies.

## Plumbing to build

After the case-folding fix, the package manager comes first. The rest teaches the compiler to read `extern` declarations from a package.

| Area | Today (v0.1.4) | Needed |
| --- | --- | --- |
| Package manager (`config.rs`) | No `[dependencies]`; no fetching or lockfile | The sqlm Packages Spec: manifest, fetch by git tag, `sqlm.lock`, exports map, `sqlm add` and `sqlm sync` |
| Imports (`resolver.rs`) | Every import source is a file path joined to the importing file's folder | A bare name like `'pg'` or `'pg/unsafe'` resolves through `[dependencies]` and the package's exports map |
| Package exports | The Packages Spec allowed only `fn` and `expr` | Now updated there: packages may export `extern` declarations and `extern type` |
| Definitions (`ast.rs`, `parser.rs`) | `DefKind` is `Fn`, `Expr`, `Query`, `Mut` | `extern` declarations in four kinds, with `strict` and volatility modifiers, type parameters (`<T: nonarray>`), variadics (`...$args`) and `returns table { ... }` |
| Types (`types.rs`) | `ValueType` is a type name string plus `nullable`; Postgres type names compared throughout | Base types come from the compiler's dialect. Rows can stay as they are. Signatures need a small type expression (concrete, variable, array of, range of, `any`) and a per-call substitution that turns it into a `ValueType` |
| Arrays | `parser.rs` parses `[]` and `normalize_pg_type` preserves dimensions/modifiers, but `types.rs` and `codegen.rs` don't treat arrays as a parameterized type | `T[]` in signatures, array element type/nullability (e.g. `unnest`), and array codegen (`list[T]` / `T[]`) |
| Name lookup (`resolver.rs`) | `get_fn` returns one definition per name | An overload set per name, and the resolution rules in Overloads |
| Casts | Hand-written `types_compatible` | A generated cast table in the compiler's Postgres dialect |
| Codegen (`codegen.rs`) | Postgres type names mapped to Python and TypeScript; unknown types become `Any` / `unknown` | Mappings move into the dialect. Opaque extension types generate `str` / `string` (see Extension types and codegen) |
| Version check | None | Record each package's `extern` call sites (arg types, return type, nullability/strictness, volatility) and re-resolve against the root's active `pg` |
| Unknown calls | Typed `unknown`, no error | An error, once `pg` covers the 33 hardcoded cases. Then the hardcoded cases are deleted |
| Deduplication (`compiler.rs`) | Identical calls are merged, except calls to 11 hardcoded volatile functions (VOLATILE\_FUNCTIONS) | Read volatility from the package's declarations; never merge a call whose body reaches a `volatile` function |
| Language server (`lsp.rs`) | Completion for project names; rebuilds `Analysis::for_file` from scratch on every request | Global completion + overload hover for dialect built-ins; auto-import for dependencies and `pg/unsafe`; in-memory cache of parsed immutable packages |

**Caching parsed stubs:** `pg.sqlm` is ~5,000–7,500 lines (including doc comments). Because `lsp.rs` currently calls `Analysis::for_file` from scratch on every edit and request, re-parsing `pg.sqlm` per keystroke would add noticeable latency. Because bundled snapshots and git-locked packages in `~/.cache/sqlm/packages/<commit>/` are immutable, caching their parsed modules in memory (and optionally pre-parsed/serialized for the CLI) eliminates repeated parsing.

### Note: case folding

sqlm matches unquoted names exactly, but Postgres lowercases them first. Tested Dec 12, 2026 on the Vessel schema: `from Messages M select M.Content` runs in Postgres 16 and fails `sqlm check` with "Unknown table 'Messages'". Quoted names (`m."Content"`) are exact in both, and both reject that query correctly.

- **Now:** lowercase unquoted names before lookup, leave quoted names alone. Also fold unquoted projected column names to lowercase (since `SELECT M.Content` returns a column named `content` in Postgres), leaving double-quoted names/aliases exact. Add an optional casing-scheme setting on `[[gen]]` to map field names to the target language's convention where desired (e.g. `camelCase` in TypeScript, `snake_case` in Python).
- **Later, per dialect:** the folding rule becomes a dialect setting, read from the existing `dialect` field in `sqlm.toml`. Snowflake uppercases unquoted names; BigQuery treats column names as case-insensitive and, as far as we know, table names as case-sensitive (not verified).

## Phases

Postgres only for now. Each phase ships alone and ends with a check that proves it. The milestone is the end of phase 5: a project with `dialect = "postgres"` has thousands of real Postgres signatures available globally from the bundled `pg` snapshot (and can override `pg` in `[dependencies]`), while `pg/unsafe` requires an explicit import.

1. **Case folding.** Lowercase unquoted names before lookup; leave quoted names exact (see Note: case folding).
   - Done when `from Messages M select M.Content` passes `sqlm check` and `m."Content"` still fails.
2. **Packages, path dependencies first.** Build `name = { path = "../x" }`, bare-name imports and the exports map, which is enough to develop `pg` locally. Then git fetch by tag, `sqlm.lock`, `sqlm add` and `sqlm sync`.
   - Done when a project imports an `fn` from a path dependency, and then from a git repo with `sqlm.lock` pinning its commit and content hash.
3. **The `Dialect` table.** Move today's hardcoded Postgres facts into one struct filled by `builtin_pg()`: base types and aliases, type rules and casts, literal types, operators, codegen type mappings, case folding, the 33 built-ins, `VOLATILE_FUNCTIONS` and `POSTGRES_SRFS`. A refactor only; behavior is unchanged. Everything but the 33 built-ins stays in the compiler permanently; this struct is the Postgres dialect.
   - Done when all 29 unit tests pass unchanged and no comparison against a Postgres type name remains outside `builtin_pg()`.
4. **`extern` declarations.** Parse `extern` function declarations and `extern type`, and load them into the same table. Record resolved signatures for the version check.
   - Done when a hand-written `pg` package, used as a path dependency, gives the same results as `builtin_pg()` for the 33 built-ins.
5. **Generator, `sqlm-pg` v16.0.0, and bundled snapshots.** Write `scripts/generate` and `overrides.sqlm` (including the null-on-non-null audit), generate and tag the package, and embed tagged snapshots for recent Postgres major versions in the `sqlm` binary. The generator also writes the cast table, `typcategory`, and `typispreferred` for the compiler.
   - Done when a type oracle agrees with Postgres. In `postgres_oracle.rs`, prepare calls against Postgres for generated non-polymorphic signatures — **including** untyped literal arguments (`1`, `1.5`, `'foo'`, `NULL`) and widened inputs against overloaded functions — and compare the result type Postgres reports to sqlm's. Anything below 100% is a bug in the generator or overload resolver.
6. **Unknown calls become errors.** Remove the 33 hardcoded built-ins from `builtin_pg()` and load safe built-ins globally from the active `pg` snapshot.
   - Done when `lenght(m.content)` fails `sqlm check` with a "did you mean `length`" hint, `pg_read_file(...)` fails unless imported from `pg/unsafe`, and every existing test passes.
7. **Language server.** In-memory caching of immutable parsed packages, global completion and overload hover for dialect built-ins, and auto-import for dependencies (including `pg/unsafe` and extensions).
   - Done when typing `date_tr` offers `date_trunc` with overload hover, and typing `pg_read` offers `pg_read_file` with `from 'pg/unsafe' import pg_read_file;`.

### Combined order (proposed)

The packages spec's phases and these interleave. `pg` needs no required tables, so those can come last:

| Order | Phase | Spec |
| --- | --- | --- |
| 1 | Case folding | pg 1 |
| 2 | Manifest and config | packages 1 |
| 3 | Imports and path dependencies | packages 3 (this spec's phase 2, first half) |
| 4 | `Dialect` table, then `extern` declarations | pg 3–4 |
| 5 | Dotted names | packages 2 |
| 6 | Git fetching and the lockfile | packages 5 (this spec's phase 2, second half) |
| 7 | Generator and `sqlm-pg` v16.0.0 | pg 5 |
| 8 | Unknown calls become errors | pg 6 |
| 9 | Required tables | packages 4 |
| 10 | CLI, language server, `sqlm_utils` | packages 6–8, pg 7 |

Later, in no fixed order: `sqlm add` and `sqlm sync` warn when a dependency imports `pg/unsafe`; operators from `pg_operator`; pgvector and PostGIS as packages; other dialects, through grammar hooks keyed on the existing `dialect` field in `sqlm.toml`.

## Open questions

- [x] **Standard aggregates.** Always in scope; their signatures come from the dialect package.
- [x] **Finding casts.** Casts (plus `typcategory` and `typispreferred`) live in the compiler's dialect, so there's nothing to find.
- [x] **Types across dialects.** Base types per dialect, in the compiler. No canonical sqlm type set.
- [x] **Global scope & distribution.** Safe built-ins for the configured dialect are always in scope globally; `pg/unsafe` requires an explicit import. Recent Postgres major versions are bundled inside the binary as offline defaults, overridable via `[dependencies]`.
- [x] **Who decides the `pg` version.** Each package uses its own `dialect_version` or pinned `pg`; the root's active `pg` is the target database, enforced by re-resolving recorded call sites (checking return type, nullability/strictness, and volatility).
- [x] **`strict` keyword.** Keep it (along with `extern` declaration syntax). Pair with an `overrides.sqlm` audit of `strict` functions that can still return `NULL` on non-null input.
- [x] **Polymorphism scope.** Start with `T`, `T[]`, `T: nonarray`, `C: compatible`, and `any`. Defer `enum`, `range<T>`, and `multirange<T>` until schema parsing supports enums and ranges.
- [ ] **Case and schema.** Postgres names are case-insensitive and can be written `pg_catalog.date_trunc`. Should sqlm accept both spellings and emit what the user wrote?
- [ ] **Unsafe list.** Is the overrides list in Safety the right set? It's a first pass, by hand.
- [ ] **Warehouses.** BigQuery is likely second. Does its catalog expose signatures well enough to generate from? Not checked yet. Its catalog has no strictness flag and only deterministic or not, so more of its overrides would be hand-written.
- [ ] **Deduplication on BigQuery.** It doesn't materialize non-recursive CTEs, so merged calls re-run per reference. Needs a design before BigQuery work.
- [ ] **Override shape.** Is `{ type, import }` / `{ in, out }` the right form for `[gen.type_overrides]`? Should extension packages suggest overrides?

## Sources

- sqlm repo, v0.1.4 (`mostlind/sqlm`, commit `6b30c23`): `crates/sqlm/src/types.rs`, `resolver.rs`, `ast.rs`
- Catalog counts: queries against `pg_proc`, `pg_cast`, `pg_operator` and function privileges on a fresh Postgres 16.15 install, Dec 12, 2026
- sqlm Packages Spec, section "Built-ins, stdlib and safety"

## Appendix: the review conversation

The part of the conversation between M and Claude (December 12, 2026) that reviewed this spec against the sqlm Packages Spec. The earlier part, reviewing the packages spec itself, is in that spec's appendix. M's messages are quoted as written. Claude's answers are condensed; their outcomes are recorded above, which wins where they differ.

### 1. Where the two specs disagree

**M:** Okay, I've added a pg package spec, can you look at both and see where they disagree? The pg package would be the first real package, but it's just type stubs and doesn't have any real implementations, so that will have to be built into the language.

**Claude:** Most conflicts come from the packages spec assuming every package is ordinary inlined code versioned per package, while `pg` describes the database itself.

1. **Which `pg` version a build uses.** With unknown calls as errors, nearly every package depends on `pg`, each at its own tag. A package could check against `pg` 17 in a project running Postgres 16. Also, nothing in a project declared its Postgres version, so `min_versions` had nothing to check against. Proposed the root deciding `pg` for everyone, like npm's peer dependencies.
2. **Where `count` comes from.** The packages spec's prelude had `count` and friends built in; this spec moved them to `pg` and dropped the `std` layer, which makes almost no code portable.
3. **Package exports** needed `extern` declarations and casts.
4. **Casts are global** while imports are per module.
5. **The stopgap denylist** in the packages spec named an extension (`dblink`) and a role (`pg_execute_server_program`), and "built-ins sqlm already types" meant only 33 functions.
6. **The first package** was `sqlm_utils` in one spec and `pg` in the other.
7. **`include`** in the `pg` manifest, dropped from the packages spec.
8. **Phase order:** `pg` needs no required tables, so the phases can interleave.
9. **Case folding and dotted names** overlap.

### 2. The root's `pg`, aggregates, and tying sqlm to Postgres

**M:** I guess the root project should determine pg version, because it has to be able to work against their target db.

How standard are the standard aggregates? I want to be able to target multiple databases eventually, with bigquery probably being the next in line. Are they really portable, or do I need different type definitions per dialect?

How much does the pg package spec tie the sqlm base language to postgres?

**Claude:**

- **Aggregates:** the names and null behavior are portable; return types aren't (the Postgres/BigQuery table in Where built-ins come from). Proposed names always in scope, signatures from the dialect package.
- **Ties to Postgres:** the mechanism (`extern`, kinds, delivery as a package, generator, `unsafe`) is neutral. Postgres-shaped parts:
  - type names in signatures and throughout `types.rs` and `codegen.rs`
  - overload resolution "the way Postgres does", and pseudo-types like `range` and `enum`
  - `strict` and three volatility levels, which are general enough as concepts
  - built-in syntax whose meaning varies by database (`greatest`/`least` nulls, `::`, `distinct on`)
- **Beyond this spec:** deduplication assumes Postgres evaluates a CTE once; BigQuery re-runs a non-recursive CTE per reference.
- **Asked:** native types per dialect or a canonical sqlm set?

### 3. Independent versions, and dialects in the compiler

**M:** Okay, I think I want to go back on the root deciding the pg version. Packages should be able to be independently developed..

These dialect packages are going to add a lot of language surface area. Now the language has to have a way to represent codegen output directly? Maybe dialect syntax/grammer and base types live in sqlm proper? Not a canonical sqlm type set with a mapping, but base types and codegen outputs per dialect, then fns and aggs and stuff are defined in terms of their dialect's base type system.

Yeah, types for the standard aggregates coming from the dialect package works.

Side thought: I really need threads.. I've thought about threads for involved conversations for a long time, there just needs to be a way to merge threads back together when a decision is made for example, I'm not sure what it would look like exactly..

**Claude:**

- **Independent `pg`:** each package pins and checks against its own. The root's `pg` is the target database, enforced by recording every `extern` signature a package resolved and checking it exists in the root's `pg` with the same return type.
- **The split:** agreed, with the test "parses, types or codegen → compiler; a list of things to call → package". Casts move into the compiler. Extension types are opaque `extern type`s, and projects map them with the existing `[gen.type_overrides]`, so the language needs no codegen syntax.
- **Threads:** the spec docs already work this way. Each branch of the conversation ended in a decision merged into a decisions table. A thread could end by producing a decision record that's appended to its parent.

### 4. Codegen for extension types

**M:** Can you give me an example of what the codegen would look like for vector or geometry? in and out?

**Claude:** Worked through pgvector and PostGIS with today's codegen (recorded in Extension types and codegen). Without a codec, drivers pass these as text, so opaque types should generate `str`, not `Any`. `geometry` is text in both directions but in different formats. Overrides can't add imports, and in and out can differ (pgvector in TypeScript). The approach that adds no language surface is converting at the SQL boundary with functions the extension package exports, such as `st_asgeojson`.

### 5. Update the specs

**M:** Okay, want to update the respective specs? Can you also add this conversation?

**Claude:** Updated both specs and added these appendices.

## Appendix: the second review conversation

The conversation between M and Gemini (December 12–18, 2026) that reviewed both specs against the Rust codebase before implementation. M's messages are quoted as written. Gemini's answers are condensed; their outcomes are recorded above, which wins where they differ. The same appendix appears in the sqlm Packages Spec.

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
