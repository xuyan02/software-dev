-- Retire tasks that still pin the workflow, the way 0069 retires retired
-- iteration workflows: `tasks.workflow` is free text and the version foreign
-- key is NOT VALID, so deleting the definition would leave pending tasks that
-- the dispatcher keeps retrying against a version that no longer exists.
update tasks
set state = 'completed',
    result = 'abandoned',
    completed_at = now(),
    updated_at = now()
where workflow = 'design_rework'
  and state <> 'completed'
  and not exists (
      select 1
      from tasks c
      where c.parent_id = tasks.id
        and c.state <> 'completed'
  );

delete from workflow_drafts where workflow_id = 'design_rework';
delete from workflow_layouts where workflow_id = 'design_rework';
delete from workflow_versions where workflow_id = 'design_rework';
delete from workflow_definitions where id = 'design_rework';
