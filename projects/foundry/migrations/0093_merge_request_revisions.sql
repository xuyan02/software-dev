-- Every head update records a merge-request revision, so reviewers can compare
-- any two revisions (or a revision with the base).
create table if not exists git_merge_request_revisions (
    id               uuid primary key,
    project_id       uuid not null references projects (id) on delete cascade,
    merge_request_id uuid not null references git_merge_requests (id) on delete cascade,
    revision         integer not null check (revision >= 1),
    base_commit      text not null,
    head_commit      text not null,
    patch            text not null default '',
    created_at       timestamptz not null,
    unique (merge_request_id, revision)
);

create index if not exists git_merge_request_revisions_mr_idx
    on git_merge_request_revisions (merge_request_id, revision);
