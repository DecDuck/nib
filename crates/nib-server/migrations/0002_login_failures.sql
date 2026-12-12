-- Failed password sign-ins, for the limit on attempts (users.rs, `sign_in`).
-- Kept a day at most; a successful sign-in clears its email's.
create table login_failures (
    email text not null,
    at timestamptz not null default now()
);

create index login_failures_email_at on login_failures (email, at);
create index login_failures_at on login_failures (at);
