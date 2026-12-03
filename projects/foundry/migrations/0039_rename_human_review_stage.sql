-- Rename the platform human review stage from awaiting_acceptance to
-- human_review. Workflow definitions were renamed in code; existing task rows
-- keep the old stage string and must be migrated with them.
update tasks
set stage = 'human_review'
where stage = 'awaiting_acceptance';

-- Renaming the stage on `tasks` alone breaks account-owned workflows: only the
-- built-in definitions are reconciled from code at startup, so a copied or
-- account-authored workflow keeps `awaiting_acceptance` in its stored body. Its
-- tasks then sit on a stage their pinned body does not declare - operations fail
-- with `UnknownStage`, no role is active and `list_ready_tasks` skips them.
-- 0068 and 0074 rewrite these two tables the same way when they rename things.
update workflow_versions
set body = replace(body::text, 'awaiting_acceptance', 'human_review')::jsonb
where body::text like '%awaiting_acceptance%';

update workflow_drafts
set body = replace(body::text, 'awaiting_acceptance', 'human_review')::jsonb
where body::text like '%awaiting_acceptance%';
