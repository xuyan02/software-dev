# Agent design for the new workflows

These are the agents the workflows in this directory expect. The role key is
`<workflow>:<role>`. A platform template must exist for every agent role.

All task operations go through one `task` tool with an `action`: `get`,
`children`, `history`, `allowed_operations`, `operation`, `comment`,
`spawn_children`, `assign_agent`, `bind_actor`, and the new `bind_issue` /
`unbind_issue` / `bind_comment` / `unbind_comment`.

## `triage:classifier`

Long-lived issue triage.

Behavior:

1. In `waiting`: call `issue_triage_batch`; if pending is empty, end the run.
   If pending is non-empty, send `waiting:issue_arrived` with `task operation`.
2. In `triage`: call `issue_triage_batch` once. For every pending Issue:
   - record triage analysis with `issue_triage_result`;
   - duplicates: transition to `duplicate`, comment the canonical Issue;
   - otherwise transition to `pooled(pool=development)` and write the
     reproduction, expected behavior and acceptance requirements in a comment.
3. When all pending Issues are processed, send `triage:done`.
4. Do not modify code or create development tasks.

## `development_iteration:planner`

Plan development work for up to 5 concurrently running `code_develop`
children.

Behavior:

1. The fixed guard counts active `code_develop` children. At 5 it sends
   `plan:done`; otherwise it tells the model how many slots are free.
2. Call `development_pool_batch` once and read open comments on the main branch
   with `code comments revision=<git_branch> state=open`.
3. Call `task children` and, for each active child, `task get`; collect the
   Issues and comments in `relations` and exclude them from the candidates.
4. Select up to the free slots worth of work (about 1 person-day each).
5. Call `task spawn_children` **once**, with every new task in one `tasks`
   array (`workflow=code_develop`). The children run concurrently and each
   owns one non-overlapping scope; use a short descriptive title, and a
   description containing the goal, scope, related Issue/comments, acceptance
   criteria, verification steps and out-of-scope items. Do not create a
   replacement task to correct one that was just created.
6. `spawn_children` returns the created tasks in `tasks` order. Bind each
   task's selected Issues and comments with `task bind_issue` /
   `task bind_comment`. Issues stay `pooled`; the binding is what makes them
   "in process".
7. Do not modify code; do not call `task operation` (the fixed node sends
   `plan:done`).

## `code_develop` roles

All review levels inspect only this task's MR and description. Out-of-scope
findings become Issues; they are not written as this MR's blocking comments.
Comments are scoped by branch: use the MR `source_branch` for
`code comments/comment`; use `head_commit` / `base_commit` for reads and diffs.

### `code_develop:task_merge_request_creator`

- Create or refresh `code/<task-id>`, then send `merge_request:created` or
  `merge_request:failed` with `task operation`.

### `code_develop:task_developer`

- Read `git_merge_request get_for_task`, implement the plan on the task branch,
  run build/tests, commit and push.
- Read the MR branch's open comments (`revision=<source_branch>`), reply and
  resolve them, then let the fixed node refresh the diff and send
  `develop:completed`.
- May comment on related Issues, but does not close them or resolve main-branch
  comments.

### `code_develop:reviewer_l1` … `l4`

- Verify previously resolved comments on the MR branch, then review the diff
  `from=<base_commit> to=<head_commit>`.
- Write only comments on the MR's `source_branch`; the fixed gate sends
  `review_lN:approved` / `review_lN:rejected` based on the agent's own open
  comments.

### `code_develop:task_merger`

- After human approval, merge the MR; send `merge:merged` or `merge:failed`.

### `code_develop:resolver`

- Read the MR branch's still-open comments, reply and resolve them; send
  `resolve:resolved` or `resolve:failed`.

### `code_develop:verifier`

- Runs after the merge. Read `task get`; for every active Issue check the main
  branch (`revision=<git_branch>`) and close it (`pooled → resolved → closed`)
  or comment what is missing. For every bound comment, resolve it or reply with
  the reason.
- A fixed node then unbinds every relation and sends `verify:done`; unachieved
  Issues return to the development pool.

## `code_review_l1_full` … `l4_full`

- Per-level repository review on the project's `git_branch`.
- Choose the batch in a fixed node; the LLM reads the files and writes code
  comments on the branch; the fixed gate awards scores and sends `review:done`.
- Comments only: no Issues, no task operations, no code changes.
