-- 0019 only deleted rows from `issue_comments`, which is a projection rebuilt
-- from `issues.body` on every save; the comments themselves stayed in the
-- aggregate, so they were still shown and were written back on the next
-- transition. Remove them from the aggregate too.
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
    ),
    updated_at = now()
where jsonb_typeof(body -> 'comments') = 'array';

delete from issue_comments where author_id = 'pm-agent';
