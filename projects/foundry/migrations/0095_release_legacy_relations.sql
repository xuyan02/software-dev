-- Relations backfilled from `code_comments.task_id` (and the old task links)
-- record provenance, not a scheduling claim. The new planner creates the
-- claims it wants with `bind_comment`/`bind_issue`; keeping the legacy rows
-- active hides every old comment from the planner and from the reviewers of
-- the task that wrote it. Release all rows that predate the explicit binding
-- flow at deployment time.
update code_comment_task_relations
   set released_at = created_at
 where released_at is null;

update issue_task_relations
   set released_at = created_at
 where released_at is null;
