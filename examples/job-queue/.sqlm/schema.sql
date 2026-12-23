-- Postgres schema for the sqlm job queue example.
-- Run `sqlm schema pull` to replace this with a live database snapshot,
-- or apply this DDL directly to your Postgres database.

create table jobs (
  id bigint primary key,
  queue text not null,
  kind text not null,
  payload jsonb not null,
  status text not null,
  priority integer not null,
  attempts integer not null,
  max_attempts integer not null,
  run_at timestamptz not null,
  locked_by text,
  locked_at timestamptz,
  completed_at timestamptz,
  last_error text,
  created_at timestamptz not null
);
