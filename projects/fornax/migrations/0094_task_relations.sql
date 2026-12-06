-- Which task is currently handling an Issue or a code comment.
--
-- A row with `released_at is null` is active: the Issue/comment is claimed by
-- that task and must not be scheduled again. Releasing stamps the time and
-- keeps the row as history; the Issue/comment can then be picked up by another
-- task. The partial unique indexes make "at most one active task" a database
-- fact rather than a planner convention.
create table if not exists issue_task_relations (
    id          uuid primary key,
    issue_id    uuid not null references issues (id) on delete cascade,
    task_id     uuid not null references tasks (id) on delete cascade,
    created_at  timestamptz not null,
    released_at timestamptz
);

create unique index if not exists issue_task_relations_active_uidx
    on issue_task_relations (issue_id) where released_at is null;
create index if not exists issue_task_relations_task_idx
    on issue_task_relations (task_id) where released_at is null;
create index if not exists issue_task_relations_issue_history_idx
    on issue_task_relations (issue_id, created_at);

create table if not exists code_comment_task_relations (
    id          uuid primary key,
    comment_id  uuid not null references code_comments (id) on delete cascade,
    task_id     uuid not null references tasks (id) on delete cascade,
    created_at  timestamptz not null,
    released_at timestamptz
);

create unique index if not exists code_comment_task_relations_active_uidx
    on code_comment_task_relations (comment_id) where released_at is null;
create index if not exists code_comment_task_relations_task_idx
    on code_comment_task_relations (task_id) where released_at is null;
create index if not exists code_comment_task_relations_comment_history_idx
    on code_comment_task_relations (comment_id, created_at);

-- Existing Issue links become active relations; inactive links stay history.
insert into issue_task_relations (id, issue_id, task_id, created_at, released_at)
select gen_random_uuid(), target_id, task_id, created_at,
       case when active then null else created_at end
from task_links
where kind = 'issue' and target_id is not null;

-- Code comments used to belong to the creating task; keep that as the first
-- active relation.
insert into code_comment_task_relations (id, comment_id, task_id, created_at, released_at)
select gen_random_uuid(), id, task_id, created_at, null
from code_comments;

-- A task that reaches a terminal state releases everything it still holds.
-- The verifier unbinds explicitly too; this is the backstop for failures,
-- deletions and abandoned runs, so an Issue cannot stay claimed forever.
create or replace function release_task_relations() returns trigger
language plpgsql as $$
begin
    update issue_task_relations
       set released_at = now()
     where task_id = new.id and released_at is null;
    update code_comment_task_relations
       set released_at = now()
     where task_id = new.id and released_at is null;
    return new;
end;
$$;

create trigger tasks_release_relations
after update of state on tasks
for each row
when (new.state in ('completed', 'failed') and old.state is distinct from new.state)
execute function release_task_relations();

drop table if exists task_links;

-- Comments are no longer owned by a task. `branch` is the whole scope: the
-- caller passes a branch name when creating or listing comments.
alter table code_comments drop column if exists task_id;
alter table code_comments drop column if exists commit;
alter table code_comments drop column if exists outdated;
