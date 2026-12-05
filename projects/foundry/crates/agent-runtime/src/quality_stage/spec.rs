//! What one graded quality stage is: its node names, its check list, the rules text every
//! stage shares and the `StageSpec` the stage families fill in.

pub(super) const PREPARE_NODE: &str = "quality_prepare";
pub(super) const DESIGN_NODE: &str = "quality_design";
pub(super) const SNAPSHOT_NODE: &str = "quality_comment_snapshot";
pub(super) const REVIEW_NODE: &str = "quality_review";
pub(super) const VERIFY_NODE: &str = "quality_verify";
pub(super) const UPLOAD_NODE: &str = "quality_upload";
pub(super) const GATE_NODE: &str = "quality_gate";
pub(super) const COMPLETE_NODE: &str = "task_complete";
pub(super) const DONE_EXIT: &str = "done";

/// Reviewer index 1..=4 guards workflow stage `review_l2`..=`review_l5`.
pub(crate) fn review_stage(level: u8) -> String {
    format!("review_l{}", level + 1)
}

/// The `arche comment` command that lists this stage's open comments.
///
/// The gate, the comment snapshot and the prompt all have to name the same
/// scope; they derive it from `StageSpec::comment_target` through this one
/// function.
pub(crate) fn comment_command(spec: &StageSpec) -> String {
    match spec.comment_target {
        Some(target) => format!("comment list {target} --subtree --open"),
        None => "comment list --open".to_owned(),
    }
}

/// Rules that hold for every quality stage, in one authoritative text.
///
/// Each `*-quality/{design,review}.user.md` used to repeat them; the copies had
/// already drifted (only `interaction-quality` asked for no duplicate open
/// reviews, and `requirement-quality` had lost the workspace/task-branch
/// lines, so its agents were never told where the workspace is). The stage
/// files now only say what is specific to their own space, and the parts that
/// differ between stages are filled in from `StageSpec` here.
pub(crate) const DESIGN_RULES: &str = include_str!("../../prompts/quality/design.rules.md");
pub(crate) const REVIEW_RULES: &str = include_str!("../../prompts/quality/review.rules.md");

/// Fill the `StageSpec`-derived placeholders of a shared rules text.
///
/// `{{workspace}}`, `{{task_branch}}`, `{{design_input}}` and
/// `{{review_input}}` are left untouched: they are context variables that the
/// graph run fills in.
pub(crate) fn stage_rules(rules: &str, spec: &StageSpec) -> String {
    let checks = spec
        .checks
        .iter()
        .map(|check| format!("`{}`", check.command))
        .collect::<Vec<_>>()
        .join("、");
    rules
        .replace("{{stage_label}}", spec.label)
        .replace("{{comment_command}}", &comment_command(spec))
        .replace("{{check_commands}}", &checks)
        .trim_end()
        .to_owned()
}

/// One shell check run before upload.
#[derive(Clone, Copy)]
pub struct CheckSpec {
    pub command: &'static str,
    /// `arche check ...` reports each problem on stdout and exits non-zero when
    /// there is at least one. Commands such as `arche structure check` signal
    /// success through the exit status and may print a success line, so their
    /// bound is the exit status (`empty_output: false`).
    pub empty_output: bool,
}

/// The checks a code-summary group branch must pass before it is submitted.
///
/// Declared next to `StageVerifyNode`, which owns "what counts as passing", so the
/// list has one owner. `codesummary`'s `VerifyNode` runs this same list; before,
/// both spelled the two commands and their pass rule out separately.
pub const CODE_SUMMARY_CHECKS: &[CheckSpec] = &[
    CheckSpec {
        command: "arche check",
        empty_output: true,
    },
    CheckSpec {
        command: "arche structure check",
        empty_output: false,
    },
];

/// Immutable per-stage configuration. The workflow, prompts and standards are
/// still hardcoded by each stage; this only names the deterministic parts.
#[derive(Clone)]
pub struct StageSpec {
    pub workflow: &'static str,
    pub quality_stage: &'static str,
    /// Prefix of the design branch this stage pushes, without the task id.
    pub branch_prefix: &'static str,
    /// Prefix of the merge-request title created for this stage's branch.
    pub title_prefix: &'static str,
    pub checks: &'static [CheckSpec],
    pub comment_target: Option<&'static str>,
    pub pool: &'static str,
    pub next_pool: Option<&'static str>,
    pub label: &'static str,
    pub next_label: &'static str,
    pub next_description: &'static str,
}
