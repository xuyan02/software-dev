-- Rename the UI design pool to the visual design pool.
--
-- Workflow ids keep their old rows: existing tasks stay pinned to the
-- definitions they were created with. New iterations use `visual_design` and
-- queued Issues move to the new pool name.

update issues
set pool = 'visual',
    updated_at = now()
where pool = 'ui_design';
