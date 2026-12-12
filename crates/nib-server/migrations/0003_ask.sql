-- The notebook's Ask brush: each user's model, and every question and reply.

-- The model the user asks with (`<provider>/<model>` from the server's AI
-- configuration); null = the configured default.
alter table users add column ai_model text;

-- One question written with the Ask brush and the reply written back. A
-- thread is one notebook or document (its id is kept in the file), so the
-- model sees what was asked there before.
create table ask_exchanges (
    id uuid primary key,
    user_id uuid not null references users (id) on delete cascade,
    thread uuid not null,
    -- The file's name when it was asked, and its page (documents only).
    document text not null,
    page integer,
    -- The model's reading of the handwritten question.
    question text not null,
    reply text not null,
    model text not null,
    created_at timestamptz not null default now()
);

create index ask_exchanges_thread on ask_exchanges (user_id, thread, created_at);
