//! What the current workflow templates must keep true.

use super::templates::{TEMPLATES, template, template_for_role};

const ROLES: &[&str] = &[
    "triage:classifier",
    "development_iteration:inspector",
    "development_iteration:planner",
    "development_iteration:checker",
    "code_develop:task_merge_request_creator",
    "code_develop:task_developer",
    "code_develop:reviewer_l1",
    "code_develop:reviewer_l2",
    "code_develop:reviewer_l3",
    "code_develop:reviewer_l4",
    "code_develop:task_merger",
    "code_develop:resolver",
    "code_review_l1_full:reviewer",
    "code_review_l2_full:reviewer",
    "code_review_l3_full:reviewer",
    "code_review_l4_full:reviewer",
];

#[test]
fn every_current_role_has_exactly_one_template() {
    for role in ROLES {
        assert_eq!(
            TEMPLATES
                .iter()
                .filter(|template| template.role == *role)
                .count(),
            1,
            "{role}"
        );
    }
    assert_eq!(TEMPLATES.len(), ROLES.len());
}

#[test]
fn only_the_developer_keeps_a_shell_capsule() {
    for template in TEMPLATES.iter() {
        assert_eq!(
            template.shell,
            matches!(
                template.role,
                "code_develop:task_developer" | "development_iteration:inspector"
            ),
            "{}",
            template.id
        );
    }
}

#[test]
fn template_lookup_can_require_a_role() {
    assert!(template_for_role("code-task-developer", "code_develop:task_developer").is_some());
    assert!(template_for_role("code-task-developer", "code_develop:reviewer_l1").is_none());
}

#[test]
fn template_ids_are_unique() {
    let mut ids = TEMPLATES
        .iter()
        .map(|template| template.id)
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), TEMPLATES.len());
}

#[test]
fn the_developer_template_declares_shell() {
    let developer = template("code-task-developer").expect("developer template");
    assert!(developer.tools.contains(&"shell"));
}
