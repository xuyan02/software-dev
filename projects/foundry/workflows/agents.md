# Agent design for the new workflows

These are the agents the workflows in this directory expect. The role key is
`<workflow>:<role>`. A platform template must exist for every agent role.

The runtime gives every role one shared tool registry (`agentd::build_tools`),
so an "Allowed tools" list below states what a role is expected to call, not
what exists in its tool list. Two entries exist for a role that is not
documented here: `trigger_create` / `trigger_list` belong to the
`design_consistency_maintenance` maintenance roles, which create the
periodic-scan triggers. `triage:classifier` must not create Issues or triggers
even though the shared registry offers both tools.

## `triage:classifier`

Long-lived issue triage.

Allowed tools:

- `issue_triage_batch`
- `issue_triage_result`
- `issue_transition`
- `issue_comment`
- `issue_get`
- `issue_list`
- `task_get`
- `task_allowed_operations`
- `task_operation`
- `task_comment`
- `task_history`

Behavior:

1. In `waiting`: call `issue_triage_batch`; if pending is empty, do nothing and
   end the run. If pending is non-empty, send `waiting:issue_arrived`.
2. In `triage`: call `issue_triage_batch` once. For every pending Issue:
   - record triage analysis with `issue_triage_result`;
   - if it is a duplicate, transition to `duplicate` and reference the canonical
     Issue;
   - if it is not directly actionable as code, write a comment explaining the
     missing precondition and keep it in the triage pool;
   - otherwise transition it to `pooled(pool=development)` and write the
     reproduction, expected behavior and acceptance requirements in a comment.
3. When all pending Issues are processed, send `triage:done`.
4. Do not modify code, create design documents, create development tasks,
   create Issues, or create triggers. The only disposition implemented today is
   "move to development pool".

## `development_iteration:planner`

Plan one development round.

Allowed tools:

- `development_pool_batch`
- `code` (read-only: tree/read/diff/comments)
- `issue_get`
- `issue_comment`
- `issue_transition`
- `task_get`
- `task_history`
- `task_spawn_children`
- `task_add_link`
- `task_allowed_operations`
- `task_operation`

Behavior:

1. Call `development_pool_batch` once.
2. Read open code comments on the main branch with `code comments` (scope
   `all`, state `open`) for files that are in scope for this round.
3. Select work that fits one round:
   - group Issues about the same defect into one development task;
   - do not choose work whose design is missing or whose acceptance is unclear;
   - leave work in the pool when it cannot start now;
   - keep the total amount finishable in one round.
4. For each selected unit, call `task_spawn_children` with:
   - `workflow: "code_develop"`
   - a title;
   - a description containing the full development plan: goal, scope, issues,
     comments to resolve, acceptance criteria, verification steps, and
     out-of-scope items;
   - `input.issue_ids` and `input.comment_ids`.
5. Link every related Issue to the created development task with
   `task_add_link`.
6. Transition selected Issues to `in_progress`.
7. Send `dispatch:dispatched`; if there is no work, send `dispatch:nothing`.
8. Do not write code or design documents.

## `development_iteration:checker`

Check the round after all development children have settled.

Allowed tools:

- `task_children`
- `code`
- `issue_get`
- `issue_comment`
- `issue_create`
- `issue_transition`
- `task_get`
- `task_history`
- `task_allowed_operations`
- `task_operation`

Behavior:

1. Read all `code_develop` children created in this round and their
   `input.issue_ids` / `input.comment_ids`.
2. For every child, use `code` to inspect the task's MR, diff, open comments
   and the merged code. Check:
   - the plan in the task description was completed;
   - the MR was merged;
   - task-scoped open comments were resolved;
   - the implementation is not a placeholder, fake, or partial path.
3. For unfinished or incorrect parts:
   - create one Issue per unfinished part with `issue_create`;
   - record the child task, the missing requirement and the evidence;
   - do not mark the original Issue resolved.
4. For passed parts, the checker owns the closing steps:
   - resolve the main-branch code comments that were actually fixed;
   - transition or close the related Issues when the whole Issue is done.
   Development tasks may comment on Issues, but they do not close them or
   resolve main-branch comments.
5. Send `verify:ready` when every child passed, otherwise `verify:blocked`.
6. Do not modify code and do not create development tasks.

## `code_develop` roles

All review levels inspect only this task's MR and description. Out-of-scope
findings become Issues; they are not written as this MR's blocking comments.

### `code_develop:task_merge_request_creator`

- `shell`, `git_merge_request`, `project`, `task_get`, `task_operation`.
- Create or refresh `code/<task-id>`, then send `merge_request:created` or
  `merge_request:failed`.

### `code_develop:task_developer`

- `shell`, `code`, `task_get`, `task_links_list`, `task_comment`,
  `task_history`, `task_allowed_operations`, `task_operation`.
- Read the task MR's open comments, implement the plan, run build/tests, commit
  and push, refresh the MR diff, reply to fixed comments and resolve them, then
  send `develop:completed`.
- May comment on related Issues, but does not close them or resolve
  main-branch comments; the development-iteration checker does that.

### `code_develop:reviewer_l1`

- Task-scoped functional completeness and usability: the project builds and
  starts, and the delivered functionality is complete and usable; no missing
  dependency, startup crash or unusable feature path.

### `code_develop:reviewer_l2`

- Task-scoped main-path coverage: main user journey end to end, no placeholder,
  fake data, disconnected interface or TODO in the main path.

### `code_develop:reviewer_l3`

- Task-scoped completeness and implementation quality: promise fully
  implemented, error/empty/loading/timeout/retry/cancel/permission/concurrency/
  persistence/migration/config/logging paths, each function minimal and
  testable, consistent with the detailed design.

### `code_develop:reviewer_l4`

- Task-scoped style: formatter/linter, naming, domain terms, comments explain
  why, public contracts are clear, no stale/misleading comments.

Every reviewer first verifies its own previously resolved comments in the same
run (close or reopen them), then reviews the task's MR branch. It does not
modify code and does not send an approve/reject operation: a fixed platform
gate rejects when the reviewer still has open comments of its own.

### `code_develop:task_merger`

- Merge the approved MR into the target branch; send `merge:merged` or
  `merge:failed`.

### `code_develop:resolver`

- Read task-scoped open comments after merge, reply with root cause, range and
  verification, resolve them, then send `resolve:resolved`; if anything remains
  unresolved, send `resolve:failed`.

## Full-repository review agents

Roles:

- `code_review_l1_full:reviewer`
- `code_review_l2_full:reviewer`
- `code_review_l3_full:reviewer`
- `code_review_l4_full:reviewer`

All use `code` tree/read/comments, inspect the whole repository directly on the
main branch, and create one Issue per actionable finding with `issue_create`.
The code score policy decides the review range for the round. They must not
modify code and do not send approve/reject operations; the task ends after the
findings are recorded. Four full-repository review tasks run in parallel.

Levels:

- L1: the whole repository builds, starts and is functionally complete and usable.
- L2: main-path coverage across systems and entry points.
- L3: completeness and implementation quality across modules; missing consumers,
  dead implementations, duplicated paths, incomplete migrations and missing
  error paths.
- L4: style, naming, comments, formatter/linter and project consistency.

The review task completes after findings are recorded. A runtime/tool failure is
handled by the platform, not by an agent-sent operation.
