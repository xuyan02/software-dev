-- Foundry 0083: one notification per change, with information a listener can use.
--
-- 0020 (and 0027, which rebuilt the same function) fired on every listed event
-- kind and built `json_build_object('aggregate_id', new.aggregate_id, 'kind',
-- new.kind)`. 0060 did the same for every row of `issues`. No listener reads a
-- payload: they map `notification.channel()` to a change kind and re-query their
-- own view (`crates/adapters/postgres/src/agents.rs`). Three things followed
-- from that:
--
-- * `issue_commented` was in the task channel's list, so one issue comment woke
--   every agent twice - once on `foundry_issue_changes` (0060) and once on
--   `foundry_task_changes`. Issue changes belong to the issue channel;
-- * the task channel's payload could not carry a project: `events.project_id` is
--   null (`PostgresEventSink::publish` binds null), so every listener had to
--   re-query for any change of any project. There is nothing routable to put in
--   this payload, so it is empty instead of a JSON object nobody reads;
-- * `task_completed`, `actor_activated` and `actor_deactivated` were missing.
--   They are written to `events` like the listed kinds (`workflow.rs`
--   `complete` and `activate_roles`), so a task completing - the root task
--   included - produced no notification on this channel at all.
--
-- The issue channel keeps a payload, and it is now the key a listener would route
-- on (`project_id`, available on the row). It also only fires for changes the
-- channel exists for: a comment, a status/pool/assignee change or a duplicate
-- link. `ProjectRepository::delete` clears `duplicate_of` on other projects'
-- issues, and that used to wake the whole fleet for a write no agent cares about.

create or replace function foundry_notify_task_change() returns trigger as $$
begin
    perform pg_notify('foundry_task_changes', '');
    return new;
end;
$$ language plpgsql;

drop trigger if exists foundry_task_change on events;

create trigger foundry_task_change
after insert on events
for each row
when (new.kind in (
    'task_created',
    'task_state_changed',
    'task_stage_changed',
    'task_completed',
    'child_created',
    'child_state_changed',
    'actor_bound',
    'actor_activated',
    'actor_deactivated',
    'operation_received',
    'dispatch_requested',
    'task_reevaluated'
))
execute function foundry_notify_task_change();

create or replace function foundry_notify_issue_change() returns trigger as $$
begin
    perform pg_notify(
        'foundry_issue_changes',
        json_build_object('issue_id', new.id, 'project_id', new.project_id)::text
    );
    return new;
end;
$$ language plpgsql;

drop trigger if exists foundry_issue_change on issues;
drop trigger if exists foundry_issue_change_insert on issues;
drop trigger if exists foundry_issue_change_update on issues;

create trigger foundry_issue_change_insert
after insert on issues
for each row
execute function foundry_notify_issue_change();

create trigger foundry_issue_change_update
after update on issues
for each row
when (
    new.body is distinct from old.body
    or new.status is distinct from old.status
    or new.pool is distinct from old.pool
    or new.assignee_id is distinct from old.assignee_id
    or new.duplicate_of is distinct from old.duplicate_of
)
execute function foundry_notify_issue_change();
