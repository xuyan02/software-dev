-- The Decision aggregate and the generic `links` table never had a repository,
-- a use case, an API route or an event producer: `decisions` was only touched
-- when a project was deleted and `links` was never written at all. Relations
-- between work items are `task_links`; a decision's outcome lives in the issue
-- resolution or in a design document.
drop table if exists decisions;
drop table if exists links;
