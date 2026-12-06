# Journaling App — Rolling Sentiment Averages

A complete `sqlm` example showing modular Postgres queries composed from:

- **Row-polymorphic soft-delete filter** (`export fn exclude_soft_deleted($rows table { deleted_at timestamp?, .. })`) in [sqlm/filters.sqlm](sqlm/filters.sqlm), reused across both `users` and `entries`
- **Cross-file imports** in [sqlm/user.sqlm](sqlm/user.sqlm) and [sqlm/entries.sqlm](sqlm/entries.sqlm)
- **Reusable window expressions** (`export expr rolling_avg(...)`) in [sqlm/analytics.sqlm](sqlm/analytics.sqlm)
- **Single-pass multi-window query** (`query rolling_average_sentiment($user_id text)`) in [sqlm/reports.sqlm](sqlm/reports.sqlm)
- **Typed Python (`asyncpg`) codegen** in [sqlm-out/queries.py](sqlm-out/queries.py)

## Usage

From this directory (`examples/journaling-app-rolling-average`):

```sh
# Type-check all .sqlm modules against .sqlm/schema.sql
sqlm check

# Inspect the compiled Postgres SQL
sqlm build

# Regenerate typed Python bindings into sqlm-out/queries.py
sqlm gen
```

To run the generated Python bindings against a Postgres database:

```sh
export DATABASE_URL="postgres://user:pass@localhost:5432/journal"
python sqlm-out/example.py user_123
```
