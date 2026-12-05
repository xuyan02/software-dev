# Workflow sources

These are the first workflow definitions written in the new `.workflow` DSL.
They compile to `schema_version: 2` bodies and are checked by
`crates/domain/tests/workflows.rs`.

| file | workflow | purpose |
|---|---|---|
| `software_development.workflow` | `software_development` | root: creates `triage` and `development_iteration` |
| `triage.workflow` | `triage` | long-lived triage loop; currently moves work to the development pool |
| `development_iteration.workflow` | `development_iteration` | plan, wait for development children, verify |
| `code_develop.workflow` | `code_develop` | one development task: MR, develop, L1-L4, human review, merge, resolve |
| `code_optimization.workflow` | `code_optimization` | full-repository pass: creates four review children and waits |
| `code_review_l1_full.workflow` | `code_review_l1_full` | full-repository functional completeness review |
| `code_review_l2_full.workflow` | `code_review_l2_full` | full-repository main-path review |
| `code_review_l3_full.workflow` | `code_review_l3_full` | full-repository completeness/implementation review |
| `code_review_l4_full.workflow` | `code_review_l4_full` | full-repository style review |

## Roles

| workflow | role | kind | assignment |
|---|---|---|---|
| `triage` | `classifier` | agent | `triage` |
| `development_iteration` | `planner` | agent | `development_iteration` |
| `development_iteration` | `checker` | agent | `development_iteration` |
| `code_develop` | `task_merge_request_creator` | agent | `code_develop` |
| `code_develop` | `task_developer` | agent | `code_develop` |
| `code_develop` | `reviewer_l1` | agent | `code_develop` |
| `code_develop` | `reviewer_l2` | agent | `code_develop` |
| `code_develop` | `reviewer_l3` | agent | `code_develop` |
| `code_develop` | `reviewer_l4` | agent | `code_develop` |
| `code_develop` | `acceptor` | human | `code_reviewer` |
| `code_develop` | `task_merger` | agent | `code_develop` |
| `code_develop` | `resolver` | agent | `code_develop` |
| `code_review_l1_full` | `reviewer` | agent | `code_review_l1_full` |
| `code_review_l2_full` | `reviewer` | agent | `code_review_l2_full` |
| `code_review_l3_full` | `reviewer` | agent | `code_review_l3_full` |
| `code_review_l4_full` | `reviewer` | agent | `code_review_l4_full` |

## Trigger

`code_optimization` is meant to be a project default trigger:

```text
workflow:    code_optimization
name:        代码优化
schedule:    every:10080
title:       代码优化
description: 全仓检查并上报代码问题。
```

It is not created by the root workflow; it is a project-scoped trigger, like
the existing development/daily triggers.

## Runtime prerequisites

These definitions already use only implemented DSL/runtime features:

- Lua operations and actions
- `enter("stage")`
- `create_child` in `created`
- `wait_for_children`
- child state inspection through `count_*` and the `children` table

Platform templates for the new roles are in `platform_agents/templates.rs`.

The `code` tool is backed by the control plane's read-only code service and the
task code-comment store. `tree`/`read`/`diff` read the hosted bare repository
without a checkout; `comments`/`comment`/`reply`/`resolve`/`close`/`reopen`
operate on task-scoped code comments at a path and line. The default revision is
the task's open merge-request head, otherwise the project branch.

Per-file quality scores are keyed by Git blob SHA and review level (L1-L4).
Full-repository reviewers use `code candidates` to take a low-score batch,
`code scores` to award reviewed files, and `code prune_scores` after all
batches. `file_quality_scores` stores 0..25 points per blob and level.

## Validation

```bash
cargo test -p foundry-domain --test workflows
```

This parses every `.workflow` file, compiles the Lua, and runs the publish
validator.
