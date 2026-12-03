-- Every agent belongs to a project. Legacy dispatchers were platform-wide and
-- could exist several times (0061 renamed `PM Agent %` rows in place without
-- deduplicating), so collapse them to one per project before the unique index
-- below is created; two dispatchers pointing at the same project would make the
-- index creation fail and the control plane refuse to start.

-- Only dispatchers get the oldest project. The agents 0046 left ambiguous (in
-- zero or in several projects) are not assigned to an arbitrary project: with
-- `project_id` becoming NOT NULL they are removed below and recreated per
-- project on demand, which is what 0046 promised.
update agent_definitions
set project_id = (
    select id from projects
    where status = 'active'
    order by created_at, id limit 1
)
where project_id is null
  and role = 'dispatcher';

-- One dispatcher per project: keep the oldest, drop the duplicates.
delete from agent_definitions d
using agent_definitions k
where d.role = 'dispatcher'
  and k.role = 'dispatcher'
  and d.project_id = k.project_id
  and (k.created_at, k.id) < (d.created_at, d.id);

-- No project exists: a legacy auto-provisioned agent has no valid owner and is
-- recreated per project on demand.
delete from agent_definitions where project_id is null;

alter table agent_definitions
    alter column project_id set not null;

-- A project has exactly one PM dispatcher.
create unique index if not exists agent_definitions_one_dispatcher
    on agent_definitions (project_id) where role = 'dispatcher';
