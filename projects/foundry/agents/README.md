# Agent graphs for the current workflows

Every agent role used by `workflows/` has one graph here. `agent.lib` owns only
the shared result schema; each role graph defines its LLM node and names its
system prompt files. The prompt text lives in `prompts/*.md`, never in Rust.

The four full-repository review agents use the four `review_level_l1..l4.md`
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

| Role | Graph | Capsule |
| --- | --- | --- |
| `triage:classifier` | `triage/classifier.graph` | — |
| `development_iteration:planner` | `development_iteration/planner.graph` | — |
| `code_develop:task_merge_request_creator` | `code_develop/task_merge_request_creator.graph` | — |
| `code_develop:task_developer` | `code_develop/task_developer.graph` | `shell` |
| `code_develop:reviewer` | `code_develop/reviewer.graph` | — |
| `code_develop:task_merger` | `code_develop/task_merger.graph` | — |
| `code_develop:resolver` | `code_develop/resolver.graph` | `shell` |
| `code_develop:verifier` | `code_develop/verifier.graph` | — |
| `code_review_l1_full:reviewer` | `code_review_l1_full/reviewer.graph` | — |
| `code_review_l2_full:reviewer` | `code_review_l2_full/reviewer.graph` | — |
| `code_review_l3_full:reviewer` | `code_review_l3_full/reviewer.graph` | — |
| `code_review_l4_full:reviewer` | `code_review_l4_full/reviewer.graph` | — |
| `requirement_design:designer` | `requirement_design/designer.graph` | `shell` |
| `visual_design:designer` | `visual_design/designer.graph` | `shell` |
| `visual_design:l2_reviewer` | `visual_design/l2_reviewer.graph` | `shell` |
| `visual_design:l3_reviewer` | `visual_design/l3_reviewer.graph` | `shell` |
| `visual_design:l4_reviewer` | `visual_design/l4_reviewer.graph` | `shell` |
| `visual_design:l5_reviewer` | `visual_design/l5_reviewer.graph` | `shell` |
| `architecture_design:l3_reviewer` | `architecture_design/l3_reviewer.graph` | `shell` |
| `architecture_design:l4_reviewer` | `architecture_design/l4_reviewer.graph` | `shell` |
| `architecture_design:l5_reviewer` | `architecture_design/l5_reviewer.graph` | `shell` |
| `detailed_design:l2_reviewer` | `detailed_design/l2_reviewer.graph` | `shell` |
| `detailed_design:l3_reviewer` | `detailed_design/l3_reviewer.graph` | `shell` |
| `detailed_design:l4_reviewer` | `detailed_design/l4_reviewer.graph` | `shell` |
| `detailed_design:l5_reviewer` | `detailed_design/l5_reviewer.graph` | `shell` |
| `integration_test:test_l2` | `integration_test/test_l2.graph` | `shell` |
| `integration_test:test_l3` | `integration_test/test_l3.graph` | `shell` |
| `integration_test:test_l4` | `integration_test/test_l4.graph` | `shell` |
| `integration_test:test_l5` | `integration_test/test_l5.graph` | `shell` |
| `integration_test:finalizer` | `integration_test/finalizer.graph` | `shell` |

`agent-runtime/tests/agent_graphs.rs` builds every file, so a malformed graph
fails the test suite.
