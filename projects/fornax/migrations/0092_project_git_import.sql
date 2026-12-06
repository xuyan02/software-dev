-- The project's working repository is hosted by Fornax. The URL supplied at
-- creation time is its upstream, kept in `git_upstream`; `git_repository`
-- stores the hosted URL agents clone and push.
alter table projects
    add column if not exists git_upstream text not null default '';

-- Projects created before hosted repositories keep their upstream URL in
-- `git_repository`; record it as the upstream so delivery still works.
update projects set git_upstream = git_repository where git_upstream = '';

-- Initial import of the upstream branch into the hosted repository. The row is
-- written before the project row exists, so there is intentionally no foreign
-- key; ProjectPurger and the project delete path remove it explicitly.
create table if not exists project_git_import (
    project_id uuid primary key,
    state text not null default 'pending',
    progress integer not null default 0,
    detail text not null default '',
    error text not null default '',
    updated_at timestamptz not null default now()
);
