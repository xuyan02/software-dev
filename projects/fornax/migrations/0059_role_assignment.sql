-- Foundry 0059: roles carry one assignment and exactly one actor.
--
-- Agent roles name the workflow whose agent implementation they need; human
-- roles name the human identity they require. The old actor ranges and the
-- `any` kind are gone.

alter table project_members
    add column if not exists revoked_identities text[] not null default '{}';

-- Keep one actor per task role. The actor that `task_agent_assignments` points
-- at is the authoritative one: it is what `list_ready_tasks` reports as bound
-- and what the running process's operations are authorized against. An active
-- flag cannot decide between the duplicates (activating a stage marks every
-- actor row of the role active), and the lowest account id is the *oldest*
-- account, i.e. the agent that was replaced by the reassignment. Only when no
-- assignment exists does the tie fall back to "active, then lowest id".
with ranked as (
    select ta.task_id,
           ta.role_key,
           ta.account_id,
           row_number() over (
               partition by ta.task_id, ta.role_key
               order by (d.account_id = ta.account_id) desc nulls last,
                        ta.active desc,
                        ta.account_id asc
           ) as position
    from task_actors ta
    left join task_agent_assignments assignment
           on assignment.task_id = ta.task_id
          and assignment.role = ta.role_key
    left join agent_definitions d on d.id = assignment.agent_definition_id
)
delete from task_actors a
using ranked
where a.task_id = ranked.task_id
  and a.role_key = ranked.role_key
  and a.account_id = ranked.account_id
  and ranked.position > 1;

create unique index if not exists task_actors_one_per_role
    on task_actors (task_id, role_key);

-- Rewrite published workflow bodies: drop actor ranges, resolve `any`, and
-- add the assignment field.
with expanded as (
    select wv.workflow_id,
           wv.version,
           role.value as role,
           role.ordinality,
           case
               when role.value ->> 'kind' = 'any'
                    and role.value ->> 'name' = 'acceptor' then 'human'
               when role.value ->> 'kind' = 'any' then 'agent'
               else role.value ->> 'kind'
           end as kind
    from workflow_versions wv
    cross join lateral jsonb_array_elements(wv.body -> 'roles')
        with ordinality as role(value, ordinality)
),
assigned as (
    select workflow_id,
           version,
           role,
           ordinality,
           kind,
           case
               when kind = 'human' then
                   case
                       when role ->> 'name' = 'acceptor'
                            and workflow_id in ('design_baseline', 'design_change')
                           then 'design_space_reviewer'
                       when role ->> 'name' = 'acceptor' and workflow_id = 'code_change'
                           then 'code_reviewer'
                       when role ->> 'name' = 'acceptor' then 'acceptor'
                       when role ->> 'name' = 'reviewer' and workflow_id = 'design_space_merge'
                           then 'design_space_reviewer'
                       else role ->> 'name'
                   end
               else workflow_id
           end as assignment
    from expanded
),
roles as (
    select workflow_id,
           version,
           jsonb_agg(
               (role - 'min_actors' - 'max_actors')
               || jsonb_build_object('kind', kind, 'assignment', assignment)
               order by ordinality
           ) as roles
    from assigned
    group by workflow_id, version
)
update workflow_versions wv
set body = jsonb_set(wv.body, '{roles}', roles.roles)
from roles
where wv.workflow_id = roles.workflow_id
  and wv.version = roles.version;

-- Drafts are loaded with the same schema, so normalize them too.
with expanded as (
    select wd.workflow_id,
           role.value as role,
           role.ordinality,
           case
               when role.value ->> 'kind' = 'any'
                    and role.value ->> 'name' = 'acceptor' then 'human'
               when role.value ->> 'kind' = 'any' then 'agent'
               else role.value ->> 'kind'
           end as kind
    from workflow_drafts wd
    cross join lateral jsonb_array_elements(wd.body -> 'roles')
        with ordinality as role(value, ordinality)
),
assigned as (
    select workflow_id,
           role,
           ordinality,
           kind,
           case
               when kind = 'human' then
                   case
                       when role ->> 'name' = 'acceptor'
                            and workflow_id in ('design_baseline', 'design_change')
                           then 'design_space_reviewer'
                       when role ->> 'name' = 'acceptor' and workflow_id = 'code_change'
                           then 'code_reviewer'
                       when role ->> 'name' = 'acceptor' then 'acceptor'
                       when role ->> 'name' = 'reviewer' and workflow_id = 'design_space_merge'
                           then 'design_space_reviewer'
                       else role ->> 'name'
                   end
               else workflow_id
           end as assignment
    from expanded
),
roles as (
    select workflow_id,
           jsonb_agg(
               (role - 'min_actors' - 'max_actors')
               || jsonb_build_object('kind', kind, 'assignment', assignment)
               order by ordinality
           ) as roles
    from assigned
    group by workflow_id
)
update workflow_drafts wd
set body = jsonb_set(wd.body, '{roles}', roles.roles)
from roles
where wd.workflow_id = roles.workflow_id;
