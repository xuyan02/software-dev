-- A merge names the account that executed it.
--
-- `approved_by` names the reviewer of a head; it is not the merger. The merge use case took
-- the caller's account id and dropped it, so the one write that changes the state of the
-- branch was the only one in this subsystem without an actor: neither "who merged" nor "when"
-- could be answered from the row, while every approval records both.
alter table git_merge_requests add column if not exists merged_by uuid;
alter table git_merge_requests add column if not exists merged_at timestamptz;
