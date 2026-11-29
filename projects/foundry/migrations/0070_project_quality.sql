-- Project quality levels.
--
-- Stored levels are 0..4:
--   0 = L1, 1 = L2, 2 = L3, 3 = L4, 4 = L5
-- The project starts at 0 (L1). Only reviewer/test paths may raise a level;
-- product tests may set it directly.

create table if not exists project_quality (
    project_id   uuid primary key references projects (id) on delete cascade,
    requirement  smallint not null default 0 check (requirement between 0 and 4),
    interaction  smallint not null default 0 check (interaction between 0 and 4),
    visual       smallint not null default 0 check (visual between 0 and 4),
    architecture smallint not null default 0 check (architecture between 0 and 4),
    detail       smallint not null default 0 check (detail between 0 and 4),
    code         smallint not null default 0 check (code between 0 and 4),
    product      smallint not null default 0 check (product between 0 and 4),
    updated_at   timestamptz not null default now()
);

create table if not exists project_quality_history (
    id          uuid primary key,
    project_id  uuid not null references projects (id) on delete cascade,
    stage       text not null,
    old_level   smallint not null,
    new_level   smallint not null,
    source      text not null,
    task_id     uuid,
    evidence    text not null default '',
    created_at  timestamptz not null default now()
);

create index if not exists project_quality_history_project_idx
    on project_quality_history (project_id, created_at desc);
