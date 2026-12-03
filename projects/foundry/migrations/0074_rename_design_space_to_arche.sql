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

update workflow_versions
set workflow_id = 'arche_merge',
    body = replace(body::text, 'design_space_reviewer', 'arche_reviewer')::jsonb
where workflow_id = 'design_space_merge';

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

delete from workflow_definitions
where id = 'design_space_merge';

-- The identity name also lives in `project_members.revoked_identities`, which is
-- compared literally against a role's `assignment` (`ReadyTaskRoleView`
-- candidates). Renaming only the workflow bodies made every "this member gave up
-- that identity" record miss, so a member who had revoked the design-space
-- reviewer identity became a candidate for the Arche reviewer role again - and the
-- old name had no consumer left, so the page offered no way to undo it.
update project_members
set revoked_identities = array_replace(
        revoked_identities,
        'design_space_reviewer',
        'arche_reviewer'
    )
where 'design_space_reviewer' = any (revoked_identities);
