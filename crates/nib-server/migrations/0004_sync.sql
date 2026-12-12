-- Sync: each user's library (files and folders by path, contents by hash),
-- so every device signed in to the account has the same files.

-- Each user's change counter. Every change to their library takes the next
-- number, so a device asks for "what changed after N". Taking it locks the
-- user's row until the change commits, so changes become visible in order.
alter table users add column sync_rev bigint not null default 0;

-- File contents, by SHA-256. Per user, so nobody learns what another user
-- has by asking for a hash.
create table sync_blobs (
    user_id uuid not null references users (id) on delete cascade,
    hash bytea not null,
    size bigint not null,
    data bytea not null,
    created_at timestamptz not null default now(),
    primary key (user_id, hash)
);

-- Every path a user's library has held: a file (its blob), a folder, or a
-- tombstone (deleted), which is how devices learn of deletes.
create table sync_entries (
    user_id uuid not null references users (id) on delete cascade,
    path text not null,
    kind text not null check (kind in ('file', 'folder')),
    -- Files only, and not once deleted.
    hash bytea,
    size bigint not null default 0,
    deleted boolean not null default false,
    -- The change (users.sync_rev) that left it this way.
    rev bigint not null,
    -- When the device says it changed.
    modified timestamptz not null,
    -- The device (its token) that changed it; null for one since signed out.
    device_id uuid references tokens (id) on delete set null,
    primary key (user_id, path),
    foreign key (user_id, hash) references sync_blobs (user_id, hash),
    check ((kind = 'file' and not deleted) = (hash is not null))
);

create index sync_entries_rev on sync_entries (user_id, rev);
