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

-- Two dispatchers in one project were previously collapsed here. The statement is gone
-- because it cannot reach the case it was written for and would damage the case it can:
--
-- * `0047_agent_project_required.sql` creates
--   `agent_definitions_one_dispatcher on agent_definitions (project_id) where role =
--   'dispatcher'` after pointing every platform-wide definition at one project. A database
--   with two dispatchers in one project therefore failed 0047, and `sqlx::migrate!` stops at
--   the first failing version (`PostgresStore::migrate` runs before the control plane serves
--   anything), so such a database never reaches this file; a database that does reach it
--   already has the index, and the delete matches zero rows.
-- * If it did run, `agent_processes`, `agent_bindings` and `task_agent_assignments` all
--   reference `agent_definitions` with `on delete cascade`: deleting the duplicate would
--   take the process registration with it, and `Supervisor::reap_orphans` (which runs after
--   the migrations) only walks the registered rows, so the process itself would keep
--   running and keep dispatching for that project with no way to stop it.
--
-- A database that is stuck on 0047 needs the duplicate resolved by hand (pick the surviving
-- row, re-point its dependent rows, delete the other) before the migrator can continue;
-- that repair cannot be expressed from a version above 0047.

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
