-- People, their sign-ins, and the short codes a tablet signs in with.

create type role as enum ('admin', 'user');

create table users (
    id uuid primary key,
    -- Stored lower-case: email addresses are matched without case.
    email text not null unique,
    name text not null,
    -- Argon2id, PHC string format.
    password_hash text not null,
    role role not null default 'user',
    created_at timestamptz not null default now()
);

-- Bearer tokens. Only a SHA-256 of each is kept: a leaked table signs no one in.
create table tokens (
    id uuid primary key,
    user_id uuid not null references users (id) on delete cascade,
    hash bytea not null unique,
    -- 'session': signed in with a password; 'device': a tablet signed in with a code.
    kind text not null check (kind in ('session', 'device')),
    -- What signed in, e.g. the tablet's name.
    label text not null,
    created_at timestamptz not null default now(),
    last_used_at timestamptz,
    -- Sessions expire; devices stay signed in until revoked.
    expires_at timestamptz
);

create index tokens_user on tokens (user_id);

-- A tablet asking to sign in (the OAuth device flow, RFC 8628). The tablet
-- keeps `device_code` secret and polls with it; the person types `user_code`
-- in while signed in, which sets `user_id`.
create table device_codes (
    id uuid primary key,
    device_hash bytea not null unique,
    user_code text not null unique,
    label text not null,
    user_id uuid references users (id) on delete cascade,
    expires_at timestamptz not null,
    created_at timestamptz not null default now()
);
