-- Foundry 0090: comments record the branch they were written against.
--
-- Code comments used to be reachable only through their task, so a reviewer
-- could not ask "what is still open on the main branch". The branch is part of
-- the comment's anchor, next to path/line/commit.

alter table code_comments
    add column if not exists branch text not null default '';

update code_comments c
set branch = p.git_branch
from projects p
where c.project_id = p.id and c.branch = '';

create index if not exists code_comments_project_branch_idx
    on code_comments (project_id, branch, state, path);
