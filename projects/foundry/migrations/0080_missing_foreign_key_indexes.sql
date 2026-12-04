-- Indexes for two foreign keys whose reads and cascades never had one.
--
-- `trigger_runs.task_id` cascades from `tasks`, and `ProjectRepository::delete` removes
-- every task of a project in one statement. Without an index on the referencing column
-- Postgres scans the whole of `trigger_runs` once per deleted task, so removing a project
-- costs `tasks in the project × trigger_runs rows` - and `trigger_runs` only grows, because
-- a continuous trigger re-arms itself as soon as its run ends.
create index if not exists trigger_runs_task_idx on trigger_runs (task_id);

-- `git_review_comments` was only indexed by `thread_id` (for the cascade), while every read
-- of it filters by project and merge request: `GitMergeRequestService::threads` and `detail`
-- select the comments of one merge request and group them by thread in memory. The other
-- three tables of that migration (threads, checks, diffs) already carry
-- `(project_id, merge_request_id, created_at)`; comments were the one that did not.
create index if not exists git_review_comments_merge_request_idx
    on git_review_comments (project_id, merge_request_id, created_at);
