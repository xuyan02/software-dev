-- Foundry 0085: the `design` pool is gone, and no row may still name it.
--
-- 0069 retired the `design_iteration` task and moved the Issued that were already queued from
-- `design` to `architecture_design`, but it only rewrote the rows that existed at that moment:
-- the value stayed writable (`IssuePool` still listed it, `IssuePool::ALL` still enumerated it
-- and the API still parsed it), while `ITERATIONS` in `services/control-plane/src/main.rs` no
-- longer had an iteration for it. An Issue queued in `design` after 0069 therefore had no
-- consumer at all - not picked up, not returned to `open`, not reported - which is the state this
-- migration removes.
--
-- The enum no longer accepts the value, so a row still carrying `pool = 'design'` would fail to
-- deserialise as a whole (an unreadable Issue, not just an unknown pool). Both copies are
-- rewritten: the projection column and the aggregate snapshot in `body`.
--
-- `updated_at` is not touched: the body rewrite does not change what the Issue says about itself,
-- and bumping it would reorder every project's issue list for a rename.

update issues
set pool = 'architecture_design'
where pool = 'design';

update issues
set body = jsonb_set(body, '{pool}', '"architecture_design"'::jsonb)
where body ->> 'pool' = 'design';
