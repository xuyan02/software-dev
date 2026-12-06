-- Review comments attached to source paths/lines of a task's code.
--
-- Threads are independent of Git merge requests: reviewers inspect the code
-- through the `code` tool without cloning, leave an open comment, the developer
-- resolves it after fixing, and the original reviewer closes it after checking.
create table if not exists code_comments (
    id          uuid primary key,
    project_id  uuid not null references projects (id) on delete cascade,
    task_id     uuid not null references tasks (id) on delete cascade,
    path        text not null,
    line        integer not null check (line >= 1),
    commit      text not null,
    body        text not null,
    author_id   uuid not null references accounts (id),
    author_kind text not null check (author_kind in ('human', 'agent')),
    state       text not null check (state in ('open', 'resolved', 'closed')),
    created_at  timestamptz not null,
    updated_at  timestamptz not null,
    resolved_by uuid references accounts (id),
    resolved_at timestamptz,
    closed_by   uuid references accounts (id),
    closed_at   timestamptz,
    outdated    boolean not null default false
);

create index if not exists code_comments_task_idx
    on code_comments (task_id, state, path);

create table if not exists code_comment_replies (
    id          uuid primary key,
    comment_id  uuid not null references code_comments (id) on delete cascade,
    author_id   uuid not null references accounts (id),
    author_kind text not null check (author_kind in ('human', 'agent')),
    body        text not null,
    created_at  timestamptz not null
);

create index if not exists code_comment_replies_comment_idx
    on code_comment_replies (comment_id, created_at);
