-- `git_merge_requests.status` declared `closed`, but no use case, route, tool or
-- repository method could ever write it: a merge request whose task was
-- abandoned stayed `open` forever. Only the two reachable states remain.
alter table git_merge_requests
    drop constraint if exists git_merge_requests_status_check;

alter table git_merge_requests
    add constraint git_merge_requests_status_check
    check (status in ('open', 'merged'));
