-- Foundry 0086: a task's parent and its dependencies are tasks of the same project.
--
-- 0006 made `tasks.parent_id` and `task_dependencies.depends_on_task_id` self-references only:
-- both pointed at "some task row", not at "a task row of the same project". Nothing in the
-- schema stopped a task in one project from being the child - or the dependency - of a task in
-- another, and the delete path paid for it: `ProjectRepository::delete` ran
--
--     update tasks set parent_id = null
--      where parent_id in (select id from tasks where project_id = $1) and project_id <> $1
--
-- i.e. deleting one project rewrote another project's task rows. That statement exists because
-- the foreign key would otherwise block the delete; the rows it rewrote are exactly the rows this
-- migration says cannot exist.
--
-- The tree and the dependency graph are per project: `children`, `spawn_children` and a script's
-- `count_children` all walk `parent_id` without a project filter, and `list(project_id)` only
-- reaches the tasks of one project. A cross-project parent therefore put one project's task
-- inside another project's subtree, where the project that owns the child never sees it.
--
-- Both columns are now checked declaratively, against `(id, project_id)` rather than `(id)`, so
-- there is no write order or application code that can create the state - and the delete path no
-- longer needs to repair it.

-- Repair what the old keys allowed. A cross-project parent becomes a root task (the child keeps
-- its project, which is the side that owns it); a cross-project dependency is dropped (it never
-- meant anything to either project's scheduling, and keeping it would make `depends_on` point at
-- a task in a project the dependent task does not belong to).
update tasks child
   set parent_id = null,
       updated_at = now()
  from tasks parent
 where child.parent_id = parent.id
   and child.project_id <> parent.project_id;

delete from task_dependencies dependency
 using tasks owning, tasks target
 where dependency.task_id = owning.id
   and dependency.depends_on_task_id = target.id
   and owning.project_id <> target.project_id;

alter table tasks
    add constraint tasks_id_project_key unique (id, project_id);

alter table tasks
    add constraint tasks_parent_same_project
        foreign key (parent_id, project_id) references tasks (id, project_id);

-- `task_dependencies` did not record the project of its rows, so it gets the column the composite
-- keys need. It is derived from `task_id`, which is already the owning side of the row.
alter table task_dependencies add column if not exists project_id uuid;

update task_dependencies dependency
   set project_id = owning.project_id
  from tasks owning
 where owning.id = dependency.task_id
   and dependency.project_id is null;

alter table task_dependencies alter column project_id set not null;

alter table task_dependencies
    add constraint task_dependencies_task_same_project
        foreign key (task_id, project_id) references tasks (id, project_id) on delete cascade;

alter table task_dependencies
    add constraint task_dependencies_dep_same_project
        foreign key (depends_on_task_id, project_id) references tasks (id, project_id)
        on delete cascade;
