-- 0019 only deleted rows from `issue_comments`, which is a projection rebuilt
-- from `issues.body` on every save; the comments themselves stayed in the
-- aggregate, so they were still shown and were written back on the next
-- transition. Remove them from the aggregate too.
-- Only the rows that actually carry a `pm-agent` comment are rewritten: every
-- other issue keeps its stored body, its `updated_at` and therefore its place
-- in the lists that order by it. Touching all of them would rewrite the
-- aggregates' indexes and fire `foundry_issue_change` for the whole table.
update issues
set body = jsonb_set(
        body,
        '{comments}',
        coalesce(
            (
                select jsonb_agg(comment)
                from jsonb_array_elements(coalesce(body -> 'comments', '[]'::jsonb)) as comment
                where comment -> 'author' ->> 'id' is distinct from 'pm-agent'
            ),
            '[]'::jsonb
        )
    )
where exists (
    select 1
    from jsonb_array_elements(coalesce(body -> 'comments', '[]'::jsonb)) as comment
    where comment -> 'author' ->> 'id' = 'pm-agent'
);

delete from issue_comments where author_id = 'pm-agent';
