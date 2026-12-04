-- Foundry 0084: validate the workflow-version foreign key once, and repair
-- `projects.root_task_id` once.
--
-- 0007 added `tasks_workflow_version_fk` as `not valid`, because rows written
-- before workflow definitions were normalised could not satisfy it. The control
-- plane then validated it on every startup
-- (`PostgresStore::seed_builtin_workflows`), which is DDL on the hottest table:
-- `alter table tasks validate constraint` takes ACCESS EXCLUSIVE on `tasks` and
-- runs while the dispatcher and the API are inserting and selecting tasks. The
-- same function also repaired `projects.root_task_id` from `tasks` on every
-- boot, writing a table it does not own and bypassing the invariant that
-- `root_task_id` points at the project's unique root task.
--
-- Both are one-time steps over existing rows, so they belong here: a migration
-- runs once, before the control plane starts serving, and a failure is reported
-- where the operator can act on it instead of every boot.

-- Fail once, with the offending pins named, instead of leaving the constraint
-- unvalidated: a task that pins a version nobody published cannot be dispatched,
-- and the runtime check that used to report this is gone with the DDL.
do $$
declare
    offenders text;
begin
    select string_agg(distinct format('%s@%s', t.workflow, t.workflow_version), ', ')
      into offenders
      from tasks t
      left join workflow_versions v
        on v.workflow_id = t.workflow and v.version = t.workflow_version
     where v.workflow_id is null;
    if offenders is not null then
        raise exception 'tasks pin workflows with no published version: %', offenders;
    end if;
end $$;

alter table tasks validate constraint tasks_workflow_version_fk;

-- A project has a root task when exactly one parentless task of that project
-- exists and the project does not name one yet. Projects that have none (or
-- more than one) keep `root_task_id` null: choosing one for them is a decision
-- about data the migration cannot make, and the control plane warns about them
-- on startup.
update projects p
   set root_task_id = t.id
  from tasks t
 where t.project_id = p.id
   and t.parent_id is null
   and p.root_task_id is null
   and (select count(*) from tasks r
         where r.project_id = p.id and r.parent_id is null) = 1;
