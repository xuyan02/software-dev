-- Constrain the enumerations and JSON shapes the readers already assume.
--
-- These values are read back with strict conversions: an unknown `test_capsule` fails the
-- whole project list, an unknown quality stage fails the whole history, and a scalar where a
-- list of skill ids is expected fails every agent definition read. Until now the value range
-- lived only in Rust, so a renamed enum value, a hand-written `update`, or an older writer
-- could store a value the reader refuses - and the failure points at the read, not the write.
--
-- Every statement is `not valid`: the rows written before this migration are not scanned
-- (a failed scan would abort the migration and, through it, the control plane start on an
-- existing database), while every new write is checked from here on.

alter table projects
    add constraint projects_test_capsule_check
    check (test_capsule in ('cli', 'api', 'web', 'desktop')) not valid;

alter table project_quality_history
    add constraint project_quality_history_stage_check
    check (stage in (
        'requirement', 'interaction', 'visual', 'architecture',
        'detail', 'code', 'product'
    )) not valid;

alter table project_quality_history
    add constraint project_quality_history_level_check
    check (old_level between 0 and 4 and new_level between 0 and 4) not valid;

alter table agent_definitions
    add constraint agent_definitions_tools_check
    check (jsonb_typeof(tools) = 'array') not valid;

alter table agent_definitions
    add constraint agent_definitions_skills_check
    check (jsonb_typeof(skills) = 'array') not valid;

alter table tasks
    add constraint tasks_input_object_check
    check (jsonb_typeof(input) = 'object') not valid;
