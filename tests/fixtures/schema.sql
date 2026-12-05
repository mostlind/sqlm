create table users (
  id bigint primary key,
  email text not null,
  plan text not null,
  last_seen_at timestamptz not null,
  deleted_at timestamptz
);

create table orders (
  id bigint primary key,
  user_id bigint not null references users,
  status text not null,
  total numeric not null,
  placed_at timestamptz not null
);
