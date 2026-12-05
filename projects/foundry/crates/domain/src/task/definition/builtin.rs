use super::ast::WorkflowBody;
use super::interpreter::DefinitionWorkflow;
use super::reviews::{self, Handover};
use super::validate::validate;
use crate::RoleKind;
use std::collections::BTreeSet;
use std::sync::OnceLock;

const PROJECT: &str = include_str!("../definitions/project.json");
const EMPTY: &str = include_str!("../definitions/empty.json");
const GOAL_CLARIFICATION: &str = include_str!("../definitions/goal_clarification.json");
const REQUIREMENTS_DISCOVERY: &str = include_str!("../definitions/requirements_discovery.json");
const REQUIREMENTS_ANALYSIS: &str = include_str!("../definitions/requirements_analysis.json");
const REQUIREMENT_DESIGN: &str = include_str!("../definitions/requirement_design.json");
const INTERACTION_DESIGN: &str = include_str!("../definitions/interaction_design.json");
const VISUAL_DESIGN: &str = include_str!("../definitions/visual_design.json");
const VISUAL_DESIGN_ITERATION: &str = include_str!("../definitions/visual_design_iteration.json");
const ARCHITECTURE_DESIGN: &str = include_str!("../definitions/architecture_design.json");
const DETAILED_DESIGN: &str = include_str!("../definitions/detailed_design.json");
const TEST_PLANNING: &str = include_str!("../definitions/test_planning.json");
const TEST_EXECUTION: &str = include_str!("../definitions/test_execution.json");
const INTEGRATION_TEST: &str = include_str!("../definitions/integration_test.json");
const ROADMAP: &str = include_str!("../definitions/roadmap.json");
const ITERATION: &str = include_str!("../definitions/iteration.json");
const RELEASE: &str = include_str!("../definitions/release.json");
const PROJECT_REVIEW: &str = include_str!("../definitions/project_review.json");
const ARCHE_MERGE: &str = include_str!("../definitions/arche_merge.json");
const CODE_SUMMARY_GROUP: &str = include_str!("../definitions/code_summary_group.json");
const DESIGN_BASELINE: &str = include_str!("../definitions/design_baseline.json");
const DESIGN_ITERATION: &str = include_str!("../definitions/design_iteration.json");
const DEVELOPMENT_ITERATION: &str = include_str!("../definitions/development_iteration.json");
const DESIGN_CONSISTENCY_MAINTENANCE: &str =
    include_str!("../definitions/design_consistency_maintenance.json");
const ISSUE_TRIAGE: &str = include_str!("../definitions/issue_triage.json");
const TRIAGE: &str = include_str!("../definitions/triage.json");
const DESIGN_CHANGE: &str = include_str!("../definitions/design_change.json");
const DESIGN_CORRECTION: &str = include_str!("../definitions/design_correction.json");
const DESIGN: &str = include_str!("../definitions/design.json");
const CODE_DEVELOP: &str = include_str!("../definitions/code_develop.json");
const STYLE_INSPECTION: &str = include_str!("../definitions/style_inspection.json");
const LOGIC_INSPECTION: &str = include_str!("../definitions/logic_inspection.json");
const COHESION_INSPECTION: &str = include_str!("../definitions/cohesion_inspection.json");
const CONSISTENCY_INSPECTION: &str = include_str!("../definitions/consistency_inspection.json");
const DESIGN_INSPECTION: &str = include_str!("../definitions/design_inspection.json");
const DAILY_CHECK: &str = include_str!("../definitions/daily_check.json");
const MAINTENANCE_DEVELOPMENT: &str = include_str!("../definitions/maintenance_development.json");
const SOFTWARE_DEVELOPMENT: &str = include_str!("../definitions/software_development.json");
const FEEDBACK_CYCLE: &str = include_str!("../definitions/feedback_cycle.json");
const REQUIREMENTS_AUDIT: &str = include_str!("../definitions/requirements_audit.json");
const DESIGN_AUDIT: &str = include_str!("../definitions/design_audit.json");
const CODE_AUDIT: &str = include_str!("../definitions/code_audit.json");
const TEST_AUDIT: &str = include_str!("../definitions/test_audit.json");
const PRODUCT_AUDIT: &str = include_str!("../definitions/product_audit.json");
const REQUIREMENTS_ITERATION: &str = include_str!("../definitions/requirements_iteration.json");
const INTERACTION_DESIGN_ITERATION: &str =
    include_str!("../definitions/interaction_design_iteration.json");
const ARCHITECTURE_DESIGN_ITERATION: &str =
    include_str!("../definitions/architecture_design_iteration.json");
const DETAILED_DESIGN_ITERATION: &str =
    include_str!("../definitions/detailed_design_iteration.json");
const TEST_ITERATION: &str = include_str!("../definitions/test_iteration.json");
const AUTONOMOUS_SOFTWARE_DEVELOPMENT: &str =
    include_str!("../definitions/autonomous_software_development.json");

/// Workflows that grade quality with the shared review ladder
/// ([`reviews::expand`]): which stage a rejection returns to, and which stage the last
/// level hands over to.
///
/// The levels themselves, their roles, operations and transitions are declared once in
/// `reviews.rs`; this table is only "this workflow uses the ladder, and these are the
/// two stage names it cannot know".
const REVIEWED: &[(&str, &str, &str)] = &[
    // workflow, reject_to, then
    ("requirement_design", "design", "merge_request"),
    ("interaction_design", "design", "merge_request"),
    ("visual_design", "design", "merge_request"),
    ("architecture_design", "design", "merge_request"),
    ("detailed_design", "design", "merge_request"),
    ("code_develop", "develop", "human_review"),
];

pub(super) const SOURCES: &[(&str, &str, &str)] = &[
    ("empty", "Empty (no-op)", EMPTY),
    ("project", "Project lifecycle", PROJECT),
    ("goal_clarification", "项目文档撰写", GOAL_CLARIFICATION),
    (
        "requirements_discovery",
        "Requirements discovery",
        REQUIREMENTS_DISCOVERY,
    ),
    (
        "requirements_analysis",
        "Requirements analysis",
        REQUIREMENTS_ANALYSIS,
    ),
    (
        "requirement_design",
        "Requirement design",
        REQUIREMENT_DESIGN,
    ),
    (
        "interaction_design",
        "Interaction design",
        INTERACTION_DESIGN,
    ),
    ("visual_design", "Visual design", VISUAL_DESIGN),
    (
        "architecture_design",
        "Architecture design",
        ARCHITECTURE_DESIGN,
    ),
    ("detailed_design", "Detailed design", DETAILED_DESIGN),
    ("test_planning", "Test planning", TEST_PLANNING),
    ("test_execution", "Test execution", TEST_EXECUTION),
    ("integration_test", "Integration test", INTEGRATION_TEST),
    ("roadmap", "Roadmap", ROADMAP),
    ("iteration", "Iteration", ITERATION),
    ("release", "Release", RELEASE),
    ("project_review", "Project review", PROJECT_REVIEW),
    ("arche_merge", "Arche merge", ARCHE_MERGE),
    (
        "code_summary_group",
        "Code summary group",
        CODE_SUMMARY_GROUP,
    ),
    (
        "design_consistency_maintenance",
        "Technical design consistency",
        DESIGN_CONSISTENCY_MAINTENANCE,
    ),
    ("design_baseline", "Design baseline", DESIGN_BASELINE),
    ("design_iteration", "Design iteration", DESIGN_ITERATION),
    (
        "development_iteration",
        "Development iteration",
        DEVELOPMENT_ITERATION,
    ),
    (
        "software_development",
        "Software development",
        SOFTWARE_DEVELOPMENT,
    ),
    (
        "maintenance_development",
        "Maintenance development",
        MAINTENANCE_DEVELOPMENT,
    ),
    (
        "feedback_cycle",
        "Continuous feedback cycle",
        FEEDBACK_CYCLE,
    ),
    (
        "requirements_audit",
        "Requirements audit",
        REQUIREMENTS_AUDIT,
    ),
    ("design_audit", "Design audit", DESIGN_AUDIT),
    ("code_audit", "Code audit", CODE_AUDIT),
    ("test_audit", "Test audit", TEST_AUDIT),
    ("product_audit", "Product audit", PRODUCT_AUDIT),
    (
        "requirements_iteration",
        "Requirements design iteration",
        REQUIREMENTS_ITERATION,
    ),
    (
        "interaction_design_iteration",
        "Interaction design iteration",
        INTERACTION_DESIGN_ITERATION,
    ),
    (
        "visual_design_iteration",
        "Visual design iteration",
        VISUAL_DESIGN_ITERATION,
    ),
    (
        "architecture_design_iteration",
        "Architecture design iteration",
        ARCHITECTURE_DESIGN_ITERATION,
    ),
    (
        "detailed_design_iteration",
        "Detailed design iteration",
        DETAILED_DESIGN_ITERATION,
    ),
    ("test_iteration", "Test iteration", TEST_ITERATION),
    (
        "autonomous_software_development",
        "Autonomous software development",
        AUTONOMOUS_SOFTWARE_DEVELOPMENT,
    ),
    ("daily_check", "Daily check", DAILY_CHECK),
    ("issue_triage", "Issue triage", ISSUE_TRIAGE),
    ("triage", "Issue triage", TRIAGE),
    ("design_change", "Design change", DESIGN_CHANGE),
    ("design_correction", "Design correction", DESIGN_CORRECTION),
    ("design", "Design", DESIGN),
    ("code_develop", "Code development", CODE_DEVELOP),
    (
        "style_inspection",
        "Code style inspection",
        STYLE_INSPECTION,
    ),
    (
        "logic_inspection",
        "Code logic inspection",
        LOGIC_INSPECTION,
    ),
    (
        "cohesion_inspection",
        "Code cohesion inspection",
        COHESION_INSPECTION,
    ),
    (
        "consistency_inspection",
        "Code-design consistency inspection",
        CONSISTENCY_INSPECTION,
    ),
    ("design_inspection", "Design inspection", DESIGN_INSPECTION),
];

/// Builtin workflows currently offered as project root tasks.
pub const ENABLED_ROOT_WORKFLOWS: &[&str] = &["software_development"];

/// Builtin workflows temporarily disabled. They stay in the catalog so
/// existing tasks can resolve their pinned versions, but they are hidden from
/// workflow listings and reject creation through the user-facing entries
/// (`TaskService::create_task`/`spawn_children` and `TriggerService::create`).
///
/// A stage's own `create_child` is internal: it is how `design_consistency_maintenance`
/// (disabled) starts its `code_summary_group` children (also disabled). That is the
/// contract, so a workflow may keep declaring children of a disabled workflow; the list
/// only governs what a person or a dispatcher can start from outside.
pub const DISABLED_WORKFLOWS: &[&str] = &[
    // A second, older copy of the `software_development` lifecycle. Nothing creates it -
    // it is not a root workflow and no other stage names it - and its stages create
    // `test_planning`/`iteration` children, so an "enabled" entry here only offered a
    // workflow nobody can run to the end. Disabled with the siblings it depends on; it
    // stays in the catalog so a task pinned to it still resolves.
    "autonomous_software_development",
    // The other copy of that lifecycle: `project` is not a root workflow
    // (`ENABLED_ROOT_WORKFLOWS`) and nothing creates it - not another stage, not a
    // trigger, not the console - so an enabled entry only offered a lifecycle whose
    // children (`test_planning`/`iteration`) are themselves disabled. It stays in the
    // catalog so a task pinned to it still resolves.
    "project",
    "code_summary_group",
    "design_consistency_maintenance",
    "issue_triage",
    "design_change",
    "roadmap",
    // `release` is NOT disabled: the test verifier creates it as a child through
    // `task_spawn_children`, which refuses a disabled workflow, so disabling it cut the only
    // path from a finished test iteration to a release.
    "project_review",
    "requirements_discovery",
    "iteration",
    "test_planning",
];

pub fn is_enabled_root_workflow(id: &str) -> bool {
    ENABLED_ROOT_WORKFLOWS.contains(&id)
}

pub fn is_disabled_workflow(id: &str) -> bool {
    DISABLED_WORKFLOWS.contains(&id)
}

/// Every human identity declared by a builtin workflow role.
pub fn human_identities() -> Vec<String> {
    static IDENTITIES: OnceLock<Vec<String>> = OnceLock::new();
    IDENTITIES.get_or_init(collect_human_identities).clone()
}

fn collect_human_identities() -> Vec<String> {
    let mut identities = BTreeSet::new();
    for workflow in builtin_workflows() {
        for role in &workflow.body_ref().roles {
            if role.kind == RoleKind::Human {
                identities.insert(role.assignment.clone());
            }
        }
    }
    identities.into_iter().collect()
}

pub fn builtin_title(id: &str) -> Option<&'static str> {
    SOURCES
        .iter()
        .find(|(builtin_id, _, _)| *builtin_id == id)
        .map(|(_, title, _)| *title)
}

/// Parse, validate and construct the platform workflows.
///
/// The catalog is embedded JSON owned by this crate and cannot change at runtime, so it
/// is parsed, validated and turned into ASTs once per process; callers share the result.
/// A parse or validation failure is a build-content error and panics on the first call
/// rather than silently running a partial catalog.
pub fn builtin_workflows() -> &'static [DefinitionWorkflow] {
    static CATALOG: OnceLock<Vec<DefinitionWorkflow>> = OnceLock::new();
    CATALOG.get_or_init(build_catalog)
}

fn build_catalog() -> Vec<DefinitionWorkflow> {
    let mut bodies: Vec<(&str, WorkflowBody)> = SOURCES
        .iter()
        .map(|(id, _, source)| {
            let body = serde_json::from_str(source)
                .unwrap_or_else(|error| panic!("builtin workflow {id} is not valid JSON: {error}"));
            (*id, body)
        })
        .collect();

    for (id, body) in &mut bodies {
        if let Some((_, reject_to, then)) = REVIEWED.iter().find(|(workflow, _, _)| workflow == id)
        {
            reviews::expand(id, body, &Handover { reject_to, then });
        }
    }

    let ids: Vec<&str> = bodies.iter().map(|(id, _)| *id).collect();
    let is_known = |id: &str| ids.contains(&id);

    for (id, body) in &bodies {
        let validation = validate(body, &is_known);
        assert!(
            validation.errors.is_empty(),
            "builtin workflow {id} is invalid: {:?}",
            validation.errors
        );
    }

    bodies
        .into_iter()
        .map(|(id, body)| DefinitionWorkflow::new(id, body))
        .collect()
}
