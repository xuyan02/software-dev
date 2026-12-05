//! What the platform's templates and provisioning must keep true.

use super::prompts::*;
use super::provision::*;
use super::reconcile::*;
use super::templates::TEMPLATES;
use super::*;
use foundry_domain::{RoleKind, TaskWorkflow};

#[test]
fn every_agent_role_has_a_platform_template() {
    let roles = TEMPLATES
        .iter()
        .map(|template| template.role)
        .collect::<std::collections::HashSet<_>>();
    let mut missing = Vec::new();
    for workflow in foundry_domain::builtin_workflows() {
        if foundry_domain::is_disabled_workflow(workflow.id()) {
            continue;
        }
        for role in workflow.roles() {
            if role.kind != RoleKind::Agent {
                continue;
            }
            let key = format!("{}:{}", workflow.id(), role.name);
            if !roles.contains(key.as_str()) {
                missing.push(key);
            }
        }
    }
    missing.sort();
    assert!(missing.is_empty(), "missing agent templates: {missing:?}");
}

#[test]
fn a_role_that_starts_without_a_model_is_a_declared_role() {
    // `role_needs_model` answers a question about a role that exists. A name left here
    // after its template went away is not harmless: it keeps saying "this capability
    // still runs", and it was exactly how eight removed workflow roles stayed in the
    // supervisor's copy of this list. The dispatcher is the only role without a
    // template - `ensure_project_dispatcher` creates it.
    let declared = TEMPLATES
        .iter()
        .map(|template| template.role)
        .collect::<std::collections::HashSet<_>>();
    for role in ROLES_WITHOUT_MODEL {
        assert!(
            *role == DISPATCHER_ROLE || declared.contains(role),
            "{role} starts without a model but no template declares it"
        );
    }
}

#[test]
fn a_role_with_a_model_stage_needs_a_model_key() {
    // The complement: the roles whose workflow has an LLM stage must not be in the list,
    // or an unconfigured deployment would start them and every model call would fail.
    for role in [
        "code_develop:developer",
        "goal_clarification:clarifier",
        "triage:triage",
        "design:designer",
    ] {
        assert!(role_needs_model(role), "{role} needs a model");
    }
    assert!(!role_needs_model("code_develop:tester"));
    assert!(!role_needs_model(DISPATCHER_ROLE));
}

#[test]
fn design_style_reviewers_load_the_style_skill() {
    for id in [
        "code-summary-style-reviewer",
        "design-consistency-style-reviewer",
    ] {
        let template = template(id).unwrap_or_else(|| panic!("missing template {id}"));
        assert!(
            template.skills.contains(&"style-review"),
            "{id} must load style-review"
        );
        assert!(
            !template.skills.contains(&"design-writing"),
            "{id} must not load the content writing guide"
        );
    }
}

#[test]
fn every_declared_skill_is_a_code_owned_skill() {
    // `agent_definitions.skills` holds IDs, and `compose_system_prompt` fails the run
    // for an ID the code-owned catalog does not know ("a configured skill must never be
    // silently dropped"). Nothing checked the IDs when they were written or reconciled,
    // so a renamed prompt file made every agent that carries it fail on its first run,
    // while the stored definition looked fine. The catalog is the only source of IDs.
    for template in TEMPLATES {
        for id in template.skills {
            assert!(
                foundry_agent_runtime::skill(id).is_some(),
                "{} declares unknown skill {id}",
                template.id
            );
        }
    }
}

#[test]
fn a_template_that_does_not_ask_for_the_shell_does_not_declare_it() {
    // agentd registers the shell tools only for a definition whose `shell` is true, and
    // `reconcile_platform_agent_definitions` writes this list back into
    // `agent_definitions.tools` on every start: a `"shell"` entry under `shell: false`
    // is dropped by the process while the stored definition keeps advertising the
    // capability to everything that reads it (the agents page, `agents_list`).
    for template in TEMPLATES {
        if template.shell {
            continue;
        }
        assert!(
            !template.tools.contains(&"shell"),
            "{} is shell: false but declares the shell tool",
            template.id
        );
    }
}

#[test]
fn writer_template_loads_the_writing_guide() {
    let writer = template("project-document-writer").expect("writer template");
    assert_eq!(writer.role, WRITER_ROLE);
    assert!(writer.tools.contains(&"shell"));
    assert!(!writer.tools.contains(&"document"));
    assert!(writer.skills.contains(&"arche"));
    assert!(writer.skills.contains(&"project-document-writing-guide"));
    assert!(writer.skills.contains(&"project-document-writing"));
}

#[test]
fn clarifier_template_only_asks() {
    let clarifier = template("clarifier").expect("clarifier template");
    assert!(clarifier.tools.contains(&"issue_comment"));
    assert!(!clarifier.skills.contains(&"project-document-writing-guide"));
}

#[test]
fn style_reviewer_loads_the_style_review_skill() {
    let reviewer = template("brief-style-reviewer").expect("style reviewer template");
    assert!(reviewer.tools.contains(&"shell"));
    assert!(!reviewer.tools.contains(&"document"));
    assert!(reviewer.skills.contains(&"arche"));
    assert!(reviewer.skills.contains(&"style-review"));
}

#[test]
fn requirements_reviewer_templates_use_graph_prompts() {
    for id in [
        "requirements-definition-reviewer",
        "requirements-content-reviewer",
        "style-reviewer",
    ] {
        let reviewer = template(id).expect("requirements reviewer template");
        assert!(!reviewer.tools.contains(&"document"), "{id}");
        assert!(reviewer.skills.is_empty(), "{id}");
        assert!(reviewer.system_prompt.is_empty(), "{id}");
    }
}

#[test]
fn requirements_mr_creator_has_its_tools() {
    let creator = template("requirements-mr-creator").expect("requirements MR creator");
    assert!(!creator.shell);
    assert!(creator.tools.contains(&"merge_request"));
    assert!(creator.tools.contains(&"task_operation"));
}

#[test]
fn requirements_analyst_has_no_attached_skills() {
    let analyst = template("requirements-analyst").expect("requirements analyst template");
    assert!(analyst.skills.is_empty());
    assert!(!analyst.tools.contains(&"document"));
    assert!(analyst.system_prompt.contains("arche help requirement"));
    assert!(analyst.system_prompt.contains("arche help requirement-xxx"));
    assert!(
        analyst
            .system_prompt
            .contains("arche comment list --subtree --open")
    );
    assert!(analyst.system_prompt.contains("不需要提交"));
    assert!(!analyst.system_prompt.contains("锚点"));
    assert!(!analyst.system_prompt.contains("不使用 document 工具"));
}

#[test]
fn requirements_reviewers_load_the_review_skill() {
    for id in ["requirements-reviewer", "feasibility-reviewer"] {
        let reviewer = template(id).expect("requirements reviewer template");
        assert!(
            reviewer.skills.contains(&"requirements-arche-review"),
            "{id} should load the review skill"
        );
        assert!(!reviewer.tools.contains(&"document"));
        assert!(
            reviewer
                .system_prompt
                .contains("全部对象读完后才开始写评论"),
            "{id} should require reading every object before commenting"
        );
    }
}

#[test]
fn content_reviewer_loads_the_content_review_skill() {
    let reviewer = template("brief-content-reviewer").expect("content reviewer template");
    assert!(reviewer.tools.contains(&"shell"));
    assert!(reviewer.tools.contains(&"merge_request"));
    assert!(!reviewer.tools.contains(&"document"));
    assert!(reviewer.skills.contains(&"arche"));
    assert!(reviewer.skills.contains(&"project-document-writing-guide"));
    assert!(reviewer.skills.contains(&"project-document-content-review"));
}

#[test]
fn development_and_test_templates_load_their_skills() {
    for (id, role, skill) in [
        ("implementer", "iteration:implementer", "development-record"),
        (
            "development-reviewer",
            "iteration:reviewer",
            "development-review",
        ),
        ("test-executor", "test_execution:executor", "test-execution"),
    ] {
        let template = template(id).expect("development/test template");
        assert_eq!(template.role, role);
        assert!(!template.tools.contains(&"document"));
        assert!(template.skills.contains(&skill));
    }

    let implementer = template("implementer").expect("implementer template");
    assert!(implementer.shell);
    assert!(implementer.tools.contains(&"shell"));
    let reviewer = template("development-reviewer").expect("development reviewer");
    assert!(reviewer.shell);
    assert!(reviewer.tools.contains(&"shell"));
    let executor = template("test-executor").expect("test executor");
    assert!(executor.shell);
    assert!(executor.tools.contains(&"shell"));
    assert!(executor.tools.contains(&"artifact_start"));
    assert!(executor.tools.contains(&"artifact_status"));
    assert!(executor.tools.contains(&"browser"));
    assert!(!executor.tools.contains(&"document"));
}

#[test]
fn template_lookup_can_require_a_role() {
    let reviewer = template_for_role("design-reviewer", "design:design_reviewer")
        .expect("design reviewer template");
    assert_eq!(reviewer.role, "design:design_reviewer");
    assert!(template_for_role("design-reviewer", "design:designer").is_none());
}
