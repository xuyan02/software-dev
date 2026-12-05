//! The CodeSummary graph, exercised with shells that answer the way the CLI does.

use super::*;

use crate::ToolError;
use crate::{Shell, ShellOutput};
use async_trait::async_trait;
use graph_agent::{Context, LlmNode, Node};
use serde_json::{Value, json};
use std::sync::Arc;

struct NoopShell;

/// Answers `arche diff --ref <branch>` the way the CLI does: two header lines, then one
/// row per differing object.
struct DiffShell {
    rows: usize,
    exit_code: i32,
    seen: std::sync::Mutex<Vec<String>>,
}

impl DiffShell {
    fn with_rows(rows: usize) -> Arc<Self> {
        Arc::new(Self {
            rows,
            exit_code: 0,
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn failing() -> Arc<Self> {
        Arc::new(Self {
            rows: 0,
            exit_code: 128,
            seen: std::sync::Mutex::new(Vec::new()),
        })
    }
}

#[async_trait]
impl Shell for DiffShell {
    async fn upload(
        &self,
        _local: &std::path::Path,
        _container_path: &str,
    ) -> Result<(), ToolError> {
        Ok(())
    }

    async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
        self.seen.lock().unwrap().push(command.to_owned());
        let mut stdout = String::from("--- design-consistency/1\n+++ worktree\n");
        for _ in 0..self.rows {
            stdout.push_str("M arche/requirement-system/shop\n");
        }
        Ok(ShellOutput {
            exit_code: Some(self.exit_code),
            stdout,
            stderr: String::new(),
        })
    }
}

#[async_trait]
impl Shell for NoopShell {
    async fn upload(
        &self,
        _local: &std::path::Path,
        _container_path: &str,
    ) -> Result<(), ToolError> {
        Ok(())
    }

    async fn exec(&self, _command: &str) -> Result<ShellOutput, ToolError> {
        Ok(ShellOutput {
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
        })
    }
}

#[tokio::test]
async fn a_branch_with_nothing_relative_to_the_target_has_nothing_to_publish() {
    // The shape `prepare` leaves behind when the group has no design change: the branch
    // was just created from the target, so the comparison is empty and the group takes
    // the `skipped` exit instead of pushing a branch and asking for a merge request the
    // platform refuses (`source branch has no new commit`).
    let shell = DiffShell::with_rows(0);
    assert!(
        !ahead_of_target(&(shell.clone() as Arc<dyn Shell>), "/home/project", "base")
            .await
            .unwrap()
    );
    assert_eq!(
        shell.seen.lock().unwrap().as_slice(),
        ["cd '/home/project' && arche diff --ref 'base'"]
    );

    // A branch a round committed to but whose `arche push` failed differs from the
    // target, so there is something to publish.
    let ahead = DiffShell::with_rows(1);
    assert!(
        ahead_of_target(&(ahead as Arc<dyn Shell>), "/home/project", "base")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_comparison_that_cannot_be_made_fails_instead_of_answering_no_content() {
    // `arche diff --ref` exiting non-zero (an unresolvable reference, a broken workspace)
    // says nothing about the content of the branch. Answering "nothing to publish" made
    // the group end as `unchanged` - the round then integrated, reviewed and merged
    // without the design this group had committed, and never looked at it again.
    let failing = DiffShell::failing();
    let error = ahead_of_target(&(failing as Arc<dyn Shell>), "/home/project", "base")
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("arche diff --ref base failed"),
        "{error}"
    );
}

#[test]
fn summary_and_fix_prompts_render_work_item_fields() {
    let ctx = Context::new();
    let summary = PromptTemplate::parse(SUMMARY_PROMPT)
        .unwrap()
        .render_with_input(
            &ctx,
            &json!({"kind": "file", "path": "src/a.rs", "sections": []}),
        )
        .unwrap();
    assert!(summary.contains("kind=file"));
    assert!(summary.contains("path=src/a.rs"));
    assert!(!summary.contains("Input (JSON)"));

    let fix = PromptTemplate::parse(FIX_PROMPT)
        .unwrap()
        .render_with_input(
            &ctx,
            &json!({"kind": "directory", "path": "src", "sections": ["docs/s"]}),
        )
        .unwrap();
    assert!(fix.contains("kind=directory"));
    assert!(fix.contains("path=src"));
    assert!(fix.contains("Review 未通过"));
    assert!(fix.contains("需要处理的对象"));
    assert!(fix.contains("docs/s"));
    assert!(!fix.contains("Input (JSON)"));
}

#[test]
fn rejected_review_items_are_requeued_for_fix() {
    let mut ctx = Context::new();
    enqueue_rework(&mut ctx, "file", "src/main.rs", &["docs/main".to_string()]).unwrap();
    enqueue_rework(&mut ctx, "directory", "src", &["docs/src".to_string()]).unwrap();
    enqueue_rework(&mut ctx, "file", "src/main.rs", &["docs/main".to_string()]).unwrap();

    let directory = take_rework_item(&mut ctx).unwrap().unwrap();
    assert_eq!(directory.kind, "directory");
    assert_eq!(directory.path, "src");
    assert_eq!(directory.sections, vec!["docs/src"]);

    let file = take_rework_item(&mut ctx).unwrap().unwrap();
    assert_eq!(file.kind, "file");
    assert_eq!(file.path, "src/main.rs");
    assert_eq!(file.sections, vec!["docs/main"]);

    assert!(take_rework_item(&mut ctx).unwrap().is_none());
}

/// Answers `arche status --porcelain --detail` and counts how often it was asked.
struct StatusShell {
    rows: &'static str,
    status_calls: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl Shell for StatusShell {
    async fn upload(
        &self,
        _local: &std::path::Path,
        _container_path: &str,
    ) -> Result<(), ToolError> {
        Ok(())
    }

    async fn exec(&self, command: &str) -> Result<ShellOutput, ToolError> {
        if command.contains(" status ") {
            self.status_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Ok(ShellOutput {
            exit_code: Some(0),
            stdout: self.rows.to_owned(),
            stderr: String::new(),
        })
    }
}

#[tokio::test]
async fn one_status_pass_answers_every_work_item_in_the_round() {
    // Two pending items, three selections: directory, file, then `review_all`. The second
    // and third must be answered from `pending_items`, not by another `arche status` - a
    // round used to pay a full `status --porcelain --detail` per item.
    let shell = Arc::new(StatusShell {
        rows: "M\tTechnicalDirectory\tsrc\tdocs/src\nM\tTechnicalFile\tsrc/main.rs\tdocs/main\n",
        status_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let node = SelectItemNode {
        shell: Arc::clone(&shell) as Arc<dyn Shell>,
    };
    let mut ctx = Context::new();
    ctx.set_var("arche_workspace", "/home/project").unwrap();

    let directory = node.run(Value::Null, &mut ctx).await.unwrap();
    assert_eq!(directory["kind"], "directory");
    assert_eq!(directory["path"], "src");

    let file = node.run(Value::Null, &mut ctx).await.unwrap();
    assert_eq!(file["kind"], "file");
    assert_eq!(file["path"], "src/main.rs");

    let done = node.run(Value::Null, &mut ctx).await.unwrap();
    assert_eq!(done["next"], "review_all");
    assert_eq!(
        shell.status_calls.load(std::sync::atomic::Ordering::SeqCst),
        1
    );
}

#[test]
fn select_item_routes_summary_fix_and_review_all() {
    let node = SelectItemNode {
        shell: Arc::new(NoopShell),
    };
    let ctx = Context::new();
    assert_eq!(
        node.to(
            &json!({"kind": "file", "path": "a.rs", "sections": []}),
            &ctx
        )
        .unwrap()
        .0,
        0
    );
    assert_eq!(
        node.to(
            &json!({"kind": "file", "path": "a.rs", "sections": ["s"]}),
            &ctx
        )
        .unwrap()
        .0,
        1
    );
    assert_eq!(node.to(&json!({"next": "review_all"}), &ctx).unwrap().0, 2);
}

#[test]
fn fix_routes_back_to_the_matching_review() {
    let mut ctx = Context::new();
    ctx.set_var(
        "current_item",
        json!({"kind": "file", "path": "a.rs", "sections": []}),
    )
    .unwrap();
    assert_eq!(FixNode.to(&json!({"ok": true}), &ctx).unwrap().0, 0);
    ctx.set_var(
        "current_item",
        json!({"kind": "directory", "path": "src", "sections": []}),
    )
    .unwrap();
    assert_eq!(FixNode.to(&json!({"ok": true}), &ctx).unwrap().0, 1);
}

#[test]
fn stage_system_includes_shared_skills_and_stage_prompt() {
    assert_eq!(
        stage_system("base\n", "stage"),
        "base\n\n## 当前阶段任务\n\nstage"
    );
    assert_eq!(stage_system("  ", "stage"), "stage");
    assert!(SUMMARY_SYSTEM_PROMPT.contains("当前阶段：总结"));
    assert!(FIX_SYSTEM_PROMPT.contains("当前阶段：修改"));
    assert!(REVIEW_SYSTEM_PROMPT.contains("当前阶段：Review"));
}

#[test]
fn parses_verdict_json() {
    let verdict = parse_verdict(&json!({
        "passed": false,
        "sections": ["technical/namespace/ns/Foo"],
        "files": [{
            "path": "src/a.rs",
            "sections": ["technical/file/src/a.rs"]
        }]
    }));
    assert!(!verdict.passed);
    assert_eq!(verdict.sections, vec!["technical/namespace/ns/Foo"]);
    assert_eq!(verdict.files[0].path, "src/a.rs");
    assert_eq!(verdict.files[0].sections, vec!["technical/file/src/a.rs"]);
}

#[test]
fn parses_porcelain_status() {
    let entries = parse_status(
        "M\tTechnicalFile\tsrc/a.rs\ttechnical/file/src/a.rs\n\
             A\tTechnicalDirectory\tsrc\ttechnical/directory/src\n",
    );
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].status, 'M');
    assert_eq!(entries[0].kind, "file");
    assert_eq!(entries[0].source, "src/a.rs");
    assert_eq!(entries[1].status, 'A');
    assert_eq!(entries[1].kind, "directory");
}

#[test]
fn builds_the_codesummary_graph() {
    let graph = build_graph(Arc::new(NoopShell), Round::Project).expect("graph");
    assert_eq!(graph.id(), "codesummary");
}

/// The round is the caller's answer, not something the input decides: a group round whose
/// input names no file fails, instead of quietly taking the project path - which would commit
/// a group's work to the shared `arche_branch` and create no merge request at all.
#[test]
fn a_group_round_needs_the_files_it_summarizes() {
    let context = Context::new();
    let error =
        round_input(Round::Group, &context).expect_err("a group round without files was accepted");
    assert!(
        error.to_string().contains("names no file"),
        "unexpected error: {error}"
    );
    assert!(
        round_input(Round::Project, &context)
            .expect("the project round needs no group input")
            .is_none(),
        "the project round took a group input"
    );
}
