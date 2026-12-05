# Agent graphs for the current workflows

Every agent role used by `workflows/` has one graph here. `agent.lib` owns only
the shared result schema; each role graph defines its LLM node and names its
system prompt files. The prompt text lives in `prompts/*.md`, never in Rust.

The eight review agents are composed from six prompt files: four
`review_level_l1..l4.md` content files and two `review_scope_task.md` /
`review_scope_full.md` scope files. Each review graph references one level file
and one scope file.

`ctx.state.system_prompt` carries only the runtime identity and skills; role
instructions come from the files.

| Role | Graph | Capsule |
| --- | --- | --- |
| `triage:classifier` | `triage/classifier.graph` | — |
| `development_iteration:planner` | `development_iteration/planner.graph` | — |
| `development_iteration:checker` | `development_iteration/checker.graph` | — |
| `code_develop:task_merge_request_creator` | `code_develop/task_merge_request_creator.graph` | — |
| `code_develop:task_developer` | `code_develop/task_developer.graph` | `shell` |
| `code_develop:reviewer_l1` | `code_develop/reviewer_l1.graph` | — |
| `code_develop:reviewer_l2` | `code_develop/reviewer_l2.graph` | — |
| `code_develop:reviewer_l3` | `code_develop/reviewer_l3.graph` | — |
| `code_develop:reviewer_l4` | `code_develop/reviewer_l4.graph` | — |
| `code_develop:task_merger` | `code_develop/task_merger.graph` | — |
| `code_develop:resolver` | `code_develop/resolver.graph` | — |
| `code_review_l1_full:reviewer` | `code_review_l1_full/reviewer.graph` | — |
| `code_review_l2_full:reviewer` | `code_review_l2_full/reviewer.graph` | — |
| `code_review_l3_full:reviewer` | `code_review_l3_full/reviewer.graph` | — |
| `code_review_l4_full:reviewer` | `code_review_l4_full/reviewer.graph` | — |

`agent-runtime/tests/agent_graphs.rs` builds every file, so a malformed graph
fails the test suite.
