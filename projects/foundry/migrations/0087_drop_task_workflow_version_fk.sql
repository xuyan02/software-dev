-- File-system workflows are not registered in `workflow_versions`.
--
-- A task pinned to a file-system workflow still carries `workflow_version`
-- from the reserved file range (FILES_VERSION_BASE and above), but there is no
-- database row to point at. The catalog resolves the body from the loaded file
-- registry, so the foreign key would reject the task before it can run.
--
-- Existing database-backed workflows keep their rows and versions; this only
-- removes the requirement that every pinned version be present in the table.

alter table tasks
    drop constraint if exists tasks_workflow_version_fk;
