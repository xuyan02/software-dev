# Agent graphs for the current workflows

A graph is addressed by the role key: `{workflow}:{role}` runs
`agents/{workflow}/{role}.graph`. The table below is the directory: one row per
`.graph` file, so it lists every role that currently runs through a graph.

The platform also has deterministic runtime roles that run no graph -
`*:dispatcher` and the rest of the list in
`docs/domain/builtin-workflows.md` §执行方式 - and they are absent from the table
because no file exists for them. Three roles that the same list calls
deterministic do have graphs: `integration_test:finalizer`,
`code_develop:verifier` and `code_develop:task_merge_request_creator`, whose
round needs the workspace or an LLM step. They are listed like every other
graph, so the table stays a plain file listing rather than a design statement.

Role instructions ship next to the graphs: `prompts/context.md` plus
`prompts/control-plane/<role>/system.md`, where `<role>` is the directory name
the control plane already uses (`visual-l2-reviewer`,
`integration-test-l2`, ...). A graph names them with paths relative to itself
(`../prompts/context.md`, `../prompts/control-plane/...`), so the image's single
`COPY projects/fornax/agents` delivers the graphs **and** their prompts. Every
graph consequently builds from a copy of this directory alone;
`every_graph_builds_from_a_copy_of_the_agent_directory` in `services/agentd`
copies `agents/` to a temporary directory and builds each graph there.

`agent.lib` owns only the shared result schema; each role graph defines its LLM
node and names its prompt files. The prompt text lives in `prompts/**`, never in
Rust. The four full-repository review agents use the four `review_level_l1..l4.md`
content files plus `review_scope_full.md`. The development task has one
reviewer, `code_develop:reviewer`, which uses `code_task_reviewer.md`.

`ctx.state.system_prompt` carries only the runtime identity and skills; role
instructions come from the files.

A stage whose only role is one agent leaves through an operation that role
sends; nothing in the runtime sends it for the role. The review ladder graphs
therefore carry the deterministic decision node from
`docs/domain/quality-grading.md` §6: `baseline` snapshots the open comments,
`gate` counts the ones this round added, reads the project level for the
blocking budget (`min(4, level + 1)`) and sends `review_lN:approved` /
`approved_with_comments` / `rejected`. The design graphs send `design:completed`
from a `submit` node. `services/agentd`'s
`the_graphs_of_a_single_role_stage_name_the_operation_they_send` fails when a
graph loses either.

A node that fails on its own (`error(...)` in a `def fn`) ends the run. The
runtime reports that where the task can see it: `execute_task` sends the current
stage's `{stage}:failed` and then writes a task comment with the redacted
`RunError` text **and with what the platform did with that operation**.
`{stage}:failed` is not a command every workflow accepts, so the comment states
the outcome instead of promising one:

- a workflow that declares `failed` in this stage runs that failure exit
  (`code_develop`'s `merge_request`, `merge` and `resolve`, and the four
  `code_review_lN_full` workflows' `review`);
- a schema-v1 workflow (`crates/domain/src/task/definitions/*.json`, which the
  design flows use) declares no stage `failed`, so the platform reads the
  qualified name as the reserved task-state command: it parks the task in
  `failed`, keeps the stage and a `retry` resumes it;
- a `.workflow` file (schema v2) whose stage declares no `failed` - e.g.
  `code_develop`'s `develop`, `review` and `verify`, or every stage of
  `development_iteration` - refuses the operation, so the task keeps its stage
  and the comment is the visible stop.

Either way a comment lands on the task, so a failed round cannot look like an
idle one. `skills/arche.md` and the interaction reviewer prompts tell the model
not to report node failures itself, because this is the one place that does.
`a_failed_agent_round_reports_a_comment_and_the_failed_operation` and
`a_rejected_failure_operation_still_leaves_a_visible_comment` in
`services/agentd` pin the two outcomes, and
`stage_failed_follows_the_workflow_on_v2_and_parks_the_task_on_v1` pins the
three answers (workflow exit, refusal, task state) against the real rules.

| Role | Graph | Capsule |
| --- | --- | --- |
| `architecture_design:designer` | `architecture_design/designer.graph` | `shell` |
| `architecture_design:l2_reviewer` | `architecture_design/l2_reviewer.graph` | `shell` |
| `architecture_design:l3_reviewer` | `architecture_design/l3_reviewer.graph` | `shell` |
| `architecture_design:l4_reviewer` | `architecture_design/l4_reviewer.graph` | `shell` |
| `architecture_design:l5_reviewer` | `architecture_design/l5_reviewer.graph` | `shell` |
| `code_develop:resolver` | `code_develop/resolver.graph` | `shell` |
| `code_develop:reviewer` | `code_develop/reviewer.graph` | — |
| `code_develop:task_developer` | `code_develop/task_developer.graph` | `shell` |
| `code_develop:task_merge_request_creator` | `code_develop/task_merge_request_creator.graph` | — |
| `code_develop:task_merger` | `code_develop/task_merger.graph` | — |
| `code_develop:verifier` | `code_develop/verifier.graph` | — |
| `code_review_l1_full:reviewer` | `code_review_l1_full/reviewer.graph` | — |
| `code_review_l2_full:reviewer` | `code_review_l2_full/reviewer.graph` | — |
| `code_review_l3_full:reviewer` | `code_review_l3_full/reviewer.graph` | — |
| `code_review_l4_full:reviewer` | `code_review_l4_full/reviewer.graph` | — |
| `detailed_design:designer` | `detailed_design/designer.graph` | `shell` |
| `detailed_design:l2_reviewer` | `detailed_design/l2_reviewer.graph` | `shell` |
| `detailed_design:l3_reviewer` | `detailed_design/l3_reviewer.graph` | `shell` |
| `detailed_design:l4_reviewer` | `detailed_design/l4_reviewer.graph` | `shell` |
| `detailed_design:l5_reviewer` | `detailed_design/l5_reviewer.graph` | `shell` |
| `development_iteration:inspector` | `development_iteration/inspector.graph` | `shell` |
| `development_iteration:planner` | `development_iteration/planner.graph` | — |
| `integration_test:finalizer` | `integration_test/finalizer.graph` | `shell` |
| `integration_test:test_l2` | `integration_test/test_l2.graph` | `shell` |
| `integration_test:test_l3` | `integration_test/test_l3.graph` | `shell` |
| `integration_test:test_l4` | `integration_test/test_l4.graph` | `shell` |
| `integration_test:test_l5` | `integration_test/test_l5.graph` | `shell` |
| `interaction_design:designer` | `interaction_design/designer.graph` | `shell` |
| `interaction_design:l2_reviewer` | `interaction_design/l2_reviewer.graph` | `shell` |
| `interaction_design:l3_reviewer` | `interaction_design/l3_reviewer.graph` | `shell` |
| `interaction_design:l4_reviewer` | `interaction_design/l4_reviewer.graph` | `shell` |
| `interaction_design:l5_reviewer` | `interaction_design/l5_reviewer.graph` | `shell` |
| `requirement_design:designer` | `requirement_design/designer.graph` | `shell` |
| `requirement_design:l2_reviewer` | `requirement_design/l2_reviewer.graph` | `shell` |
| `requirement_design:l3_reviewer` | `requirement_design/l3_reviewer.graph` | `shell` |
| `requirement_design:l4_reviewer` | `requirement_design/l4_reviewer.graph` | `shell` |
| `requirement_design:l5_reviewer` | `requirement_design/l5_reviewer.graph` | `shell` |
| `triage:classifier` | `triage/classifier.graph` | — |
| `triage:waiter` | `triage/waiter.graph` | — |
| `visual_design:designer` | `visual_design/designer.graph` | `shell` |
| `visual_design:l2_reviewer` | `visual_design/l2_reviewer.graph` | `shell` |
| `visual_design:l3_reviewer` | `visual_design/l3_reviewer.graph` | `shell` |
| `visual_design:l4_reviewer` | `visual_design/l4_reviewer.graph` | `shell` |
| `visual_design:l5_reviewer` | `visual_design/l5_reviewer.graph` | `shell` |

`agent-runtime/tests/agent_graphs.rs` builds every file, so a malformed graph
fails the test suite.
