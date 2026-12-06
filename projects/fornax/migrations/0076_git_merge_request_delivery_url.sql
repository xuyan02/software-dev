-- The upstream review URL (a GitHub pull request or a GitLab merge request) is
-- produced by Git delivery and was thrown away, so `merge_commit` was the only
-- trace of a delivered merge request.
alter table git_merge_requests add column if not exists delivery_url text;
