# Agent design for the new workflows

These are the agents the workflows in this directory expect. The role key is
`<workflow>:<role>`. A platform template must exist for every agent role.

All task operations go through one `task` tool with an `action`: `get`,
`children`, `history`, `allowed_operations`, `operation`, `comment`,
`spawn_children`, `assign_agent`, `bind_actor`, and the new `bind_issue` /
`unbind_issue` / `bind_comment` / `unbind_comment`.

The runtime gives every role one shared tool registry (`agentd::build_tools`),
with one deliberate difference: `development_iteration:planner` gets
`create_child` instead of `spawn_children`. So an "Allowed tools" list below
states what a role is expected to call, not what exists in its tool list.
`triage:classifier` must not create Issues even though the shared registry
offers the tool.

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
4. Do not modify code, create design documents, create development tasks, or
   create Issues. The only disposition implemented today is "move to
   development pool".

## `development_iteration:planner`

Plan development work one task at a time; the workflow keeps returning to
planning while the project's `development_concurrency` has a free slot.

Behavior:

1. The fixed guard counts active `code_develop` children and reads the
   project's `development_concurrency`. When no slot is free it sends
   `plan:done`; otherwise it tells the model to create one task.
2. Call `development_pool_batch` once and read open comments on the main branch
   with `code comments revision=<git_branch> state=open`.
3. Call `task children` with `unfinished=true`; each child includes its
   `relations`, so exclude the Issues and comments already bound there.
4. Plan by estimated code change: one task is about **800 changed lines**
   (added + deleted, tests included, excluding `Cargo.lock`, generated files
   and vendored code), with a **300-line floor**. Below that, keep merging
   related Issues/comments. There is **no upper limit**, and a single Issue or
   comment must stay whole in one task rather than being split across tasks.
   Comment work usually groups 6–12 related comments per task. A high-risk
   1–5 line fix may stay below the floor, but the description must say why. Do
   not split mechanically into one task per Issue.
5. Call `task create_child` **once** (`workflow=code_develop`). Use a short
   descriptive title, e.g. "Fix the manifest parsing in check-deny-coverage",
   "Align the memory adapter's duplicate-id semantics" or "Register the agentd
   tools". The description contains the goal, scope, related Issue/comments,
   acceptance criteria, verification steps and out-of-scope items. Do not
   create a replacement task to correct one that was just created.
6. `create_child` returns the created task. Bind its selected Issues and
   comments with `task bind_issue` / `task bind_comment`. Issues stay
   `pooled`; the binding is what makes them "in process".
7. Do not modify code; do not call `task operation` (the fixed node sends
   `plan:done`).

## `code_develop` roles

The task reviewer inspects only this task's MR and description. Out-of-scope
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

### `code_develop:reviewer`

- Verify previously resolved comments on the MR branch, then review the diff
  `from=<base_commit> to=<head_commit>`.
- Write only comments on the MR's `source_branch`; the fixed gate sends
  `review:approved` / `review:rejected` based on the agent's own open comments.

### `code_develop:task_merger`

- After human approval, merge the MR; send `merge:merged` or `merge:failed`.

### `code_develop:resolver`

- Runs only after `merge:failed`. Rebase the task branch onto the target
  branch, resolve mechanical conflicts, run the necessary checks and push.
  Send `resolve:resolved` (the new head returns to `human_review`) or
  `resolve:failed` when the conflict needs real code changes.
- It does not handle code comments or Issues; no open comments should remain
  when a task reaches `merge`.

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
