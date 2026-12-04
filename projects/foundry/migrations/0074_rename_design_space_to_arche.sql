-- Foundry 0074: the design space is called Arche.
--
-- Rename the persisted project fields and the merge-request tables and
-- workflow. Published workflow bodies are rewritten in place so existing
-- review tasks keep resolving their reviewer role.

alter table projects
    rename column design_space_url to arche_url;

alter table projects
    rename column design_space_branch to arche_branch;

alter table design_space_merge_requests
    rename to arche_merge_requests;

alter index if exists design_space_merge_requests_pkey
    rename to arche_merge_requests_pkey;

alter index if exists design_space_merge_requests_project_idx
    rename to arche_merge_requests_project_idx;

update workflow_versions
set body = replace(body::text, 'design_space_reviewer', 'arche_reviewer')::jsonb
where body::text like '%design_space_reviewer%';

update workflow_drafts
set body = replace(body::text, 'design_space_reviewer', 'arche_reviewer')::jsonb
where body::text like '%design_space_reviewer%';

insert into workflow_definitions
    (id, owner_account_id, title, created_at, updated_at)
select
    'arche_merge',
    owner_account_id,
    'Arche merge',
    created_at,
    updated_at
from workflow_definitions
where id = 'design_space_merge'
on conflict (id) do nothing;

-- `tasks_workflow_version_fk` references `(workflow_id, version)` and has no
-- `on update` option, so renaming the key of a version a task still pins fails
-- with 23503 - and updating the tasks first only moves the violation to the
-- other side. Publish the same versions under the new id first, then move the
-- references, then drop the old rows.
insert into workflow_versions
    (workflow_id, version, body, published_by_account_id, published_at)
select
    'arche_merge',
    version,
    replace(body::text, 'design_space_reviewer', 'arche_reviewer')::jsonb,
    published_by_account_id,
    published_at
from workflow_versions
where workflow_id = 'design_space_merge'
on conflict (workflow_id, version) do nothing;

update workflow_drafts
set workflow_id = 'arche_merge',
    body = replace(body::text, 'design_space_reviewer', 'arche_reviewer')::jsonb
where workflow_id = 'design_space_merge';

update workflow_layouts
set workflow_id = 'arche_merge'
where workflow_id = 'design_space_merge';

update tasks
set workflow = 'arche_merge'
where workflow = 'design_space_merge';

delete from workflow_versions
where workflow_id = 'design_space_merge';

delete from workflow_definitions
where id = 'design_space_merge';
