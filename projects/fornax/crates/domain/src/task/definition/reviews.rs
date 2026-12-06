//! The quality-review ladder.
//!
//! "A level-N review is a role, three operations and three transitions" is one
//! contract shared by every workflow that grades quality. It used to be copied into
//! each definition (`requirement_design`, `interaction_design`, `visual_design`,
//! `architecture_design`, `detailed_design`, `code_develop`), so adding a level,
//! changing what `approved_with_comments` means or moving the return stage meant
//! editing every copy — and the copies had already drifted (`code_develop` graded L4
//! as "completeness and implementation quality", the design workflows as
//! "completeness").
//!
//! The ladder is declared once, here, and expanded into a workflow's stages when the
//! builtin catalog is assembled ([`expand`]). A reviewed workflow declares only the two
//! stage names the ladder cannot know: where a rejection returns to, and where an
//! approval hands over to.
//!
//! The expansion is a catalog authoring step, not a schema feature: user-authored
//! workflows declare their stages explicitly in their JSON body, and nothing reads a
//! "ladder" field out of a stored body.

use super::ast::{OperationSpec, TransitionSpec, VarSpec, WorkflowBody, WorkflowStage};
use crate::script::VarType;
use crate::{RoleKind, RoleSpec};

/// One rung of the ladder: the level number and the criterion that level judges.
struct Level {
    number: u8,
    /// What the level checks, as it reads inside a sentence: "L3 main-path coverage is
    /// satisfied."
    criterion: &'static str,
}

/// The ladder, in the order the levels run.
///
/// This list is the single place a level is declared: the stage name, the role name,
/// the operations (approve / approve with comments / reject) and the transitions of
/// every reviewed workflow come from it.
const LEVELS: &[Level] = &[
    Level {
        number: 2,
        criterion: "basic usability",
    },
    Level {
        number: 3,
        criterion: "main-path coverage",
    },
    Level {
        number: 4,
        criterion: "completeness and implementation quality",
    },
    Level {
        number: 5,
        criterion: "style",
    },
];

/// The stage of review level `number`, `review_l2`..=`review_l5`.
pub fn stage_name(number: u8) -> String {
    format!("review_l{number}")
}

/// The role that sends review level `number`, `l2_reviewer`..=`l5_reviewer`.
pub fn role_name(number: u8) -> String {
    format!("l{number}_reviewer")
}

/// The two stage names the ladder takes from the workflow that uses it.
pub struct Handover<'a> {
    /// The stage a rejection at any level returns to.
    pub reject_to: &'a str,
    /// The stage the last level hands over to when it approves.
    pub then: &'a str,
}

/// Expands the ladder into `body`, in place.
///
/// The stages are inserted right after the stage that hands over to the first level,
/// so a reader of the JSON still sees the review stages where they run; the roles are
/// appended, because role order carries no meaning (a script names its roles, and the
/// catalog's human identities are a set).
///
/// Panics when `body` has no stage that transitions into the first level: that is a
/// broken builtin definition, and the catalog is embedded content that must be complete
/// (`build_catalog` already treats parse/validation failures as build-content errors).
pub fn expand(workflow: &str, body: &mut WorkflowBody, handover: &Handover<'_>) {
    for level in LEVELS {
        body.roles.push(RoleSpec::new(
            role_name(level.number),
            RoleKind::Agent,
            workflow,
        ));
    }

    let entry = stage_name(LEVELS[0].number);
    let after_entry = body
        .stages
        .iter()
        .rposition(|stage| {
            stage
                .transitions
                .iter()
                .any(|transition| transition.to == entry)
        })
        .unwrap_or_else(|| {
            panic!("builtin workflow {workflow} has no stage that hands over to {entry}")
        });
    for (index, level) in LEVELS.iter().enumerate() {
        let next = match LEVELS.get(index + 1) {
            Some(next) => stage_name(next.number),
            None => handover.then.to_string(),
        };
        body.stages.insert(
            after_entry + 1 + index,
            review_stage(level, &next, handover.reject_to),
        );
    }
}

/// One level's stage: the reviewer role is the only active role, its three answers are
/// the only operations, and each answer is one transition.
fn review_stage(level: &Level, next: &str, reject_to: &str) -> WorkflowStage {
    let role = role_name(level.number);
    let decision = |action: &str| format!("decision = '{action}'");
    WorkflowStage {
        name: stage_name(level.number),
        active_roles: vec![role.clone()],
        vars: [(
            "decision".to_string(),
            VarSpec {
                var_type: VarType::String,
                display_name: "Decision".to_string(),
                initial: None,
                reset_on_retry: false,
            },
        )]
        .into_iter()
        .collect(),
        operations: vec![
            OperationSpec {
                name: "approved".to_string(),
                display_name: "Approve".to_string(),
                description: format!(
                    "The L{} criterion ({}) is satisfied.",
                    level.number, level.criterion
                ),
                roles: vec![role.clone()],
                action: decision("approved"),
            },
            OperationSpec {
                name: "approved_with_comments".to_string(),
                display_name: "Approve with comments".to_string(),
                description: format!(
                    "L{} is outside the blocking budget; the comments are recorded.",
                    level.number
                ),
                roles: vec![role.clone()],
                action: decision("approved_with_comments"),
            },
            OperationSpec {
                name: "rejected".to_string(),
                display_name: "Reject".to_string(),
                description: format!(
                    "The L{} criterion ({}) is not satisfied.",
                    level.number, level.criterion
                ),
                roles: vec![role],
                action: decision("rejected"),
            },
        ],
        events: Vec::new(),
        created: Vec::new(),
        wait_for_children: None,
        wait_for_children_max_active: None,
        wait_for_children_setting: None,
        actions: Vec::new(),
        transitions: vec![
            TransitionSpec {
                on: "decision == 'approved'".to_string(),
                action: String::new(),
                to: next.to_string(),
            },
            TransitionSpec {
                on: "decision == 'approved_with_comments'".to_string(),
                action: String::new(),
                to: next.to_string(),
            },
            TransitionSpec {
                on: "decision == 'rejected'".to_string(),
                action: String::new(),
                to: reject_to.to_string(),
            },
        ],
        reject_to: None,
        retry_to: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TaskWorkflow;
    use crate::builtin_workflows;

    /// Every workflow the catalog expands a ladder into, with its body.
    fn reviewed() -> Vec<(&'static str, &'static WorkflowBody)> {
        builtin_workflows()
            .iter()
            .map(|workflow| (workflow.id(), workflow.body_ref()))
            .filter(|(_, body)| body.stages.iter().any(|stage| stage.name == stage_name(2)))
            .collect()
    }

    #[test]
    fn every_reviewed_workflow_runs_one_stage_per_level() {
        let reviewed = reviewed();
        assert_eq!(
            reviewed.len(),
            6,
            "the reviewed workflows are the ones `builtin::REVIEWED` names: {:?}",
            reviewed.iter().map(|(id, _)| *id).collect::<Vec<_>>()
        );

        for (workflow, body) in reviewed {
            for (index, level) in LEVELS.iter().enumerate() {
                let name = stage_name(level.number);
                let stage = body
                    .stage(&name)
                    .unwrap_or_else(|| panic!("{workflow} is missing {name}"));
                let role = role_name(level.number);
                assert_eq!(stage.active_roles, vec![role.clone()], "{workflow} {name}");
                assert_eq!(
                    stage.vars.keys().collect::<Vec<_>>(),
                    vec!["decision"],
                    "{workflow} {name}"
                );
                assert!(
                    body.roles.iter().any(|spec| spec.name == role
                        && spec.kind == RoleKind::Agent
                        && spec.assignment == workflow),
                    "{workflow} {name}: the ladder role is not declared for this workflow"
                );

                let next = match LEVELS.get(index + 1) {
                    Some(next) => stage_name(next.number),
                    None => stage
                        .transitions
                        .iter()
                        .find(|transition| transition.on == "decision == 'approved'")
                        .expect("an approved answer")
                        .to
                        .clone(),
                };
                assert!(
                    body.stage(&next).is_some(),
                    "{workflow} {name} approves into {next}, which is not a stage"
                );

                let operation = |name: &str| {
                    stage
                        .operations
                        .iter()
                        .find(|operation| operation.name == name)
                        .unwrap_or_else(|| panic!("{workflow} {name} has no {name} operation"))
                };
                for answer in ["approved", "approved_with_comments"] {
                    let operation = operation(answer);
                    assert_eq!(operation.roles, vec![role.clone()], "{workflow} {name}");
                    assert_eq!(
                        operation.action,
                        format!("decision = '{answer}'"),
                        "{workflow} {name}"
                    );
                }
                assert_eq!(stage.operations.len(), 3, "{workflow} {name}");

                // Both approving answers go the same way; a rejection goes back to a
                // declared stage.
                let approved = stage
                    .transitions
                    .iter()
                    .filter(|transition| transition.on.starts_with("decision == 'approved"))
                    .map(|transition| transition.to.clone())
                    .collect::<Vec<_>>();
                assert_eq!(approved, vec![next.clone(), next], "{workflow} {name}");
                let rejected = &stage
                    .transitions
                    .iter()
                    .find(|transition| transition.on == "decision == 'rejected'")
                    .unwrap_or_else(|| panic!("{workflow} {name} has no rejection"))
                    .to;
                assert!(
                    body.stage(rejected).is_some()
                        || body.initial_stage.as_deref() == Some(rejected),
                    "{workflow} {name} rejects into {rejected}, which is not a stage"
                );
            }
        }
    }

    #[test]
    fn the_ladder_is_the_only_declaration_of_a_review_stage() {
        // A definition that starts listing `review_lN` again is a second copy of the
        // ladder, which is what this module exists to remove: `builtin::SOURCES` must
        // only hand over to the first level.
        for (id, _, source) in super::super::builtin::SOURCES {
            assert!(
                !source.contains("\"name\": \"review_l"),
                "builtin workflow {id} declares a review stage itself"
            );
            for later in 3..=5 {
                assert!(
                    !source.contains(&format!("review_l{later}")),
                    "builtin workflow {id} names a review stage past the first level"
                );
            }
        }
    }

    #[test]
    fn a_level_hands_over_to_the_workflow_after_the_last_stage() {
        // Two ladders with different handovers, expanded into the same tiny body: the
        // function must not carry a default for either end.
        let body = |then: &str, reject_to: &str| {
            let mut body: WorkflowBody = serde_json::from_str(
                r#"{
                    "schema_version": 1,
                    "roles": [{"name": "designer", "kind": "agent", "assignment": "w"}],
                    "initial_stage": "design",
                    "stages": [
                        {
                            "name": "design",
                            "active_roles": ["designer"],
                            "operations": [],
                            "transitions": [{"on": "done", "to": "review_l2"}]
                        },
                        {"name": "after"},
                        {"name": "back"}
                    ]
                }"#,
            )
            .unwrap();
            expand("w", &mut body, &Handover { reject_to, then });
            body
        };

        let one = body("after", "back");
        assert_eq!(
            one.stages
                .iter()
                .map(|stage| stage.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "design",
                "review_l2",
                "review_l3",
                "review_l4",
                "review_l5",
                "after",
                "back"
            ]
        );
        let last = one.stage("review_l5").unwrap();
        assert_eq!(
            last.transitions
                .iter()
                .filter(|transition| transition.on.starts_with("decision == 'approved"))
                .map(|transition| transition.to.as_str())
                .collect::<Vec<_>>(),
            vec!["after", "after"]
        );
        assert_eq!(
            last.transitions
                .iter()
                .find(|transition| transition.on == "decision == 'rejected'")
                .unwrap()
                .to,
            "back"
        );

        let other = body("back", "after");
        assert_eq!(
            other
                .stage("review_l5")
                .unwrap()
                .transitions
                .iter()
                .find(|transition| transition.on == "decision == 'approved'")
                .unwrap()
                .to,
            "back"
        );
    }
}
