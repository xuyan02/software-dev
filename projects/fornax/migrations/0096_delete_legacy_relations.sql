-- The rows written by the 0094 backfill are provenance copied from the old
-- `task_links` / `code_comments.task_id` columns, not bindings made by a
-- planner. A relation row means "this task is handling this object", so an
-- object that was never explicitly bound must not appear in the table at all.
-- 0095 released these rows; this removes them.
delete from code_comment_task_relations;
delete from issue_task_relations;
