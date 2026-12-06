# Agent graphs for the current workflows

Every agent role used by `workflows/` has one graph here. `agent.lib` owns only
the shared result schema; each role graph defines its LLM node and names its
system prompt files. The prompt text lives in `prompts/*.md`, never in Rust.

The four full-repository review agents use the four `review_level_l1..l4.md`
content files plus `review_scope_full.md`. The development task has one
reviewer, `code_develop:reviewer`, which uses `code_task_reviewer.md`.

`ctx.state.system_prompt` carries only the runtime identity and skills; role
instructions come from the files.

| Role | Graph | Capsule |
| --- | --- | --- |
| `triage:classifier` | `triage/classifier.graph` | — |
| `triage:waiter` | `triage/waiter.graph` | — |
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

`agent-runtime/tests/agent_graphs.rs` builds every file, so a malformed graph
fails the test suite.
