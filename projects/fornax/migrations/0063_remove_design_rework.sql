-- `tasks_workflow_version_fk` has no `on delete` option, so deleting a version
-- that a task still pins fails with 23503 and stops the whole migration (it
-- runs on the control-plane startup path, and `sqlx::Migrator` halts at the
-- first failing version). Retire those tasks first, the same way 0079 does for
-- versions that are already gone: leaves before parents, keep the recorded
-- result, and mark the completion time.
do $$
begin
    loop
        update tasks t
        set state = 'completed',
            result = coalesce(nullif(t.result, ''), 'abandoned'),
            completed_at = coalesce(t.completed_at, now()),
            updated_at = now()
        where t.workflow = 'design_rework'
          and t.state <> 'completed'
          and not exists (
              select 1
              from tasks c
              where c.parent_id = t.id
                and c.state <> 'completed'
          );
        exit when not found;
    end loop;
end $$;

delete from workflow_drafts where workflow_id = 'design_rework';
delete from workflow_layouts where workflow_id = 'design_rework';
delete from workflow_versions where workflow_id = 'design_rework';
delete from workflow_definitions where id = 'design_rework';
