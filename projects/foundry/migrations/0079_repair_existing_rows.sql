-- Data repairs that have to reach databases which already ran the migrations
-- below this one.
--
-- These statements used to live inside already-applied files (0039, 0047, 0063,
-- 0071, 0074). `sqlx::migrate!` embeds every migration with a checksum and
-- `Migrator::run` compares the checksum of each applied version before doing
-- anything else, so editing an applied file makes every upgraded database fail
-- to start with `migration N was previously applied but has been modified` -
-- and the correction itself never runs there, because an applied version is not
-- executed again. A correction for existing rows therefore belongs in a new
-- version: the applied files keep their content, this one applies the fix.

-- 0039 renamed the stage on `tasks` only. Account-owned and copied workflows
-- keep `awaiting_acceptance` in their stored body, so their tasks sit on a stage
-- their pinned body does not declare (`UnknownStage`, no active role, skipped by
-- `list_ready_tasks`). 0068 and 0074 rewrite stored bodies the same way.
update workflow_versions
set body = replace(body::text, 'awaiting_acceptance', 'human_review')::jsonb
where body::text like '%awaiting_acceptance%';

update workflow_drafts
set body = replace(body::text, 'awaiting_acceptance', 'human_review')::jsonb
where body::text like '%awaiting_acceptance%';

-- The body is only half of the rename: 0039 also renamed `tasks.stage`, once, for the rows
-- that existed at that moment. A task that entered the stage afterwards (under a body which
-- still declared `awaiting_acceptance`) kept the old stage name, and after the statements
-- above its pinned body no longer declares it: `human_review:*` answers `UnknownStage`,
-- `current_stage_roles` finds nothing and the task disappears from the dispatch view. The
-- same idempotent statement belongs here, after the bodies were rewritten.
update tasks set stage = 'human_review' where stage = 'awaiting_acceptance';

-- 0047 makes `project_id` mandatory and allows one dispatcher per project; 0061
-- renamed platform-wide dispatchers in place without collapsing duplicates, so
-- two of them can point at the same project. The unique index from 0047 makes
-- this a no-op on databases that already have it, and doing it again is what
-- keeps a database where the index is missing from failing later.
delete from agent_definitions d
using agent_definitions k
where d.role = 'dispatcher'
  and k.role = 'dispatcher'
  and d.project_id = k.project_id
  and (k.created_at, k.id) < (d.created_at, d.id);

-- 0071 renamed the issue pool on the `pool` column only; an Issue is read from
-- its `body` snapshot, and `IssuePool` no longer knows `ui_design`, so every
-- issue that had been in the old pool failed to deserialize and failed the
-- whole list query.
update issues
set body = jsonb_set(body, '{pool}', '"visual"'::jsonb)
where body->>'pool' = 'ui_design';

-- 0074 renamed the design-space identity in workflow bodies, but the same name
-- is stored per member in `revoked_identities` and compared literally against a
-- role's `assignment`: leaving it behind made a member who had given up the
-- identity a candidate for the renamed role again.
update project_members
set revoked_identities = array_replace(
        revoked_identities,
        'design_space_reviewer',
        'arche_reviewer'
    )
where 'design_space_reviewer' = any (revoked_identities);

-- 0063 removed the `design_rework` definition and its published versions. A task
-- pins `(workflow, version)`, so those tasks can never be dispatched again: the
-- dispatcher retries the same partition for ever. Retire them - deepest first, so
-- a parent is only retired once its children are - instead of deleting rows that
-- history and comments still point at.
--
-- Reading them is handled where the pair is resolved (`TaskService::build_with_dependencies`
-- shows a task whose pinned version is gone with no roles and no operations instead of failing
-- the whole list), so this statement only has to stop the retries. It deliberately leaves the
-- rows already `completed` alone: they are readable for the same reason, and rewriting their
-- `completed_at` would rewrite history.
do $$
begin
    loop
        update tasks t
        set state = 'completed',
            result = coalesce(nullif(t.result, ''), 'abandoned'),
            completed_at = coalesce(t.completed_at, now()),
            updated_at = now()
        where t.state <> 'completed'
          and not exists (
              select 1
              from workflow_versions v
              where v.workflow_id = t.workflow
                and v.version = t.workflow_version
          )
          and not exists (
              select 1
              from tasks c
              where c.parent_id = t.id
                and c.state <> 'completed'
          );
        exit when not found;
    end loop;
end $$;
