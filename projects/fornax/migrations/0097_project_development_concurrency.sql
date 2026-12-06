-- How many code_develop children the development iteration may run at once.
-- The planner reads it to decide how many tasks to create; the waiting stage
-- uses it to resume planning as soon as a slot is free.
alter table projects
    add column if not exists development_concurrency integer not null default 1;

alter table projects
    drop constraint if exists projects_development_concurrency_check;

alter table projects
    add constraint projects_development_concurrency_check
    check (development_concurrency between 1 and 20);
