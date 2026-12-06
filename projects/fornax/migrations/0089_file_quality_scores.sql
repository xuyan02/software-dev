-- Per-file quality scores awarded by the code reviewers.
--
-- A score is content-addressed by the Git blob SHA. When a file changes its
-- blob changes, so the new blob starts at zero without any explicit reset.
-- Each level (L1..L4) keeps its own score, 0..25 in steps of 5.
create table if not exists file_quality_scores (
    project_id uuid not null references projects (id) on delete cascade,
    blob_sha   text not null check (blob_sha ~ '^[0-9a-f]{40}([0-9a-f]{24})?$'),
    level      smallint not null check (level between 1 and 4),
    score      smallint not null default 0 check (score between 0 and 25),
    primary key (project_id, blob_sha, level)
);

-- Candidate selection reads the lowest scores for one project and level.
create index if not exists file_quality_scores_candidates_idx
    on file_quality_scores (project_id, level, score)
    include (blob_sha);
