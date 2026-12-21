-- Fivetran-style Stripe tables with:
-- - singular table names in a custom schema (`fivetran_stripe.charge`, `customer`)
-- - a Postgres domain (`currency_code`) and `varchar(n)` columns
-- - extra connector columns (`_fivetran_synced`, `metadata`) that stay hidden inside `sqlm-stripe`

create domain currency_code as text check (char_length(value) = 3);

create table fivetran_stripe.charge (
  id text primary key,
  customer text,
  amount bigint not null,
  currency currency_code not null,
  status varchar(32) not null,
  created timestamp with time zone not null,
  metadata jsonb,
  _fivetran_synced timestamptz not null
);

create table fivetran_stripe.customer (
  id text primary key,
  email varchar(255),
  name text,
  _fivetran_synced timestamptz not null
);
