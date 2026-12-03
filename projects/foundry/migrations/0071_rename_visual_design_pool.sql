-- Rename the UI design pool to the visual design pool.
--
-- Workflow ids keep their old rows: existing tasks stay pinned to the
-- definitions they were created with. New iterations use `visual_design` and
-- queued Issues move to the new pool name.

update issues
set pool = 'visual',
    updated_at = now()
where pool = 'ui_design';

-- The column is not what the read path uses: an Issue is loaded from its `body`
-- snapshot (`IssueRepository::get`/`list` select `body` and deserialize it), and
-- `IssuePool` no longer knows the `ui_design` variant. Every issue that had been
-- in the old pool therefore failed to deserialize, which failed the whole list
-- query with a 500. Rewrite the snapshot too.
update issues
set body = jsonb_set(body, '{pool}', '"visual"'::jsonb)
where body->>'pool' = 'ui_design';
