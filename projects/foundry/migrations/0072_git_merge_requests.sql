-- Git merge requests, independent from Arche design-space merge requests.
--
-- Source branches and commits live in the project's Git repository. Foundry
-- stores only review metadata, anchored threads, comments and check evidence.

create table if not exists git_merge_requests (
    id            uuid primary key,
    project_id    uuid not null references projects (id) on delete cascade,
    task_id       uuid references tasks (id) on delete set null,
    title         text not null,
    description   text not null default '',
    source_branch text not null,
    target_branch text not null,
    base_commit   text not null,
    head_commit   text not null,
    status        text not null check (status in ('open', 'merged', 'closed')),
    created_by    uuid not null,
    created_at    timestamptz not null default now(),
    updated_at    timestamptz not null default now(),
    approved_by   uuid,
    approved_at   timestamptz,
    merge_commit  text
);

create index if not exists git_merge_requests_project_idx
    on git_merge_requests (project_id, created_at desc);

create unique index if not exists git_merge_requests_task_open_idx
    on git_merge_requests (project_id, task_id)
    where task_id is not null and status = 'open';

create table if not exists git_review_threads (
    id               uuid primary key,
    project_id       uuid not null references projects (id) on delete cascade,
    merge_request_id uuid not null references git_merge_requests (id) on delete cascade,
    anchor_commit    text not null,
    anchor           jsonb not null,
    status           text not null check (status in ('open', 'resolved', 'outdated')),
    author_kind      text not null check (author_kind in ('human', 'agent', 'system')),
    author_id        uuid not null,
    blocking         boolean not null default false,
    created_at       timestamptz not null default now(),
    resolved_by      uuid,
    resolved_at      timestamptz,
    resolution       text
);

create index if not exists git_review_threads_merge_request_idx
    on git_review_threads (project_id, merge_request_id, status, created_at);

create table if not exists git_review_comments (
    id               uuid primary key,
    project_id       uuid not null references projects (id) on delete cascade,
    merge_request_id uuid not null references git_merge_requests (id) on delete cascade,
    thread_id        uuid not null references git_review_threads (id) on delete cascade,
    author_kind      text not null check (author_kind in ('human', 'agent', 'system')),
    author_id        uuid not null,
    body             text not null,
    created_at       timestamptz not null default now()
);

create index if not exists git_review_comments_thread_idx
    on git_review_comments (thread_id, created_at);

create table if not exists git_merge_request_checks (
    id               uuid primary key,
    project_id       uuid not null references projects (id) on delete cascade,
    merge_request_id uuid not null references git_merge_requests (id) on delete cascade,
    kind             text not null,
    command          text not null,
    exit_code        integer,
    summary          text not null default '',
    log              text not null default '',
    commit           text not null,
    created_at       timestamptz not null default now()
);

create index if not exists git_merge_request_checks_merge_request_idx
    on git_merge_request_checks (project_id, merge_request_id, created_at);

create table if not exists git_merge_request_diffs (
    id               uuid primary key,
    project_id       uuid not null references projects (id) on delete cascade,
    merge_request_id uuid not null references git_merge_requests (id) on delete cascade,
    base_commit      text not null,
    head_commit      text not null,
    patch            text not null,
    created_at       timestamptz not null default now()
);

create index if not exists git_merge_request_diffs_merge_request_idx
    on git_merge_request_diffs (project_id, merge_request_id, created_at desc);
