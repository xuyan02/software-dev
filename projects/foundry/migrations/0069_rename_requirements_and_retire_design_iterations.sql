-- The requirements iteration is now called the requirements design iteration.
update tasks
set title = '需求设计迭代',
    updated_at = now()
where workflow = 'requirements_iteration'
  and title = '需求迭代';

-- The single design iteration was split into architecture and detailed design.
-- Move any remaining pooled design Issues to the architecture pool so they are
-- picked up by the new iteration instead of restoring the old one.
update issues
set pool = 'architecture_design',
    body = jsonb_set(body, '{pool}', '"architecture_design"'::jsonb, true),
    updated_at = now()
where status = 'pooled'
  and pool = 'design';

-- Retire legacy design iteration tasks that have no active children. Tasks with
-- running children are left to finish; they are not recreated after that.
update tasks t
set state = 'completed',
    result = 'abandoned',
    completed_at = now(),
    updated_at = now()
where t.workflow = 'design_iteration'
  and t.state <> 'completed'
  and not exists (
      select 1
      from tasks c
      where c.parent_id = t.id
        and c.state <> 'completed'
  );
