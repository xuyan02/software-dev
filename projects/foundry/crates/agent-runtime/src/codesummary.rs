//! CodeSummary agent graph.
//!
//! The agent reads a source checkout through its persistent shell, creates and
//! updates Arche design objects, reviews each summary, and verifies the staged
//! result before committing and pushing.

use crate::tool_shell::quote;
use crate::{AgentRunRequest, RunError, RunResult, Shell, ShellOutput};
use async_trait::async_trait;
use graph_agent::{
    Agent, Context, Graph, LlmConfig, LlmNode, LlmParams, LlmRuntime, ModelGateway,
    ModelProfileRef, Node, NodeError, PromptTemplate, ToolRegistry, TransitionIndex,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const SUMMARY_SYSTEM_PROMPT: &str = include_str!("../prompts/code-summary/summary.system.md");

const FIX_SYSTEM_PROMPT: &str = include_str!("../prompts/code-summary/fix.system.md");

const REVIEW_SYSTEM_PROMPT: &str = include_str!("../prompts/code-summary/review.system.md");

const SUMMARY_PROMPT: &str = include_str!("../prompts/code-summary/summary.user.md");

const FIX_PROMPT: &str = include_str!("../prompts/code-summary/fix.user.md");
const REVIEW_FILE_PROMPT: &str = include_str!("../prompts/code-summary/review-file.user.md");
const REVIEW_DIR_PROMPT: &str = include_str!("../prompts/code-summary/review-dir.user.md");
const REVIEW_ALL_PROMPT: &str = include_str!("../prompts/code-summary/review-all.user.md");

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
struct WorkItem {
    kind: String,
    path: String,
    /// Document sections that carry the blocking review comments for this item.
    #[serde(default)]
    sections: Vec<String>,
}

impl WorkItem {
    fn file(path: impl Into<String>) -> Self {
        Self {
            kind: "file".to_owned(),
            path: path.into(),
            sections: Vec::new(),
        }
    }

    fn directory(path: impl Into<String>) -> Self {
        Self {
            kind: "directory".to_owned(),
            path: path.into(),
            sections: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
struct ReviewItem {
    path: String,
    #[serde(default)]
    sections: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct Verdict {
    passed: bool,
    #[serde(default)]
    sections: Vec<String>,
    #[serde(default)]
    files: Vec<ReviewItem>,
    #[serde(default)]
    directories: Vec<ReviewItem>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct GroupInput {
    #[serde(default)]
    directories: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    target_branch: String,
    #[serde(default)]
    source_git_commit: String,
}

fn group_input(ctx: &Context) -> Option<GroupInput> {
    ctx.var::<Value>("task_input")
        .ok()
        .and_then(|value| serde_json::from_value(value).ok())
        .filter(|input: &GroupInput| !input.files.is_empty())
}

/// What one run of this graph summarizes, said by the caller instead of inferred from the shape
/// of the task input.
///
/// The two rounds write to opposite places: a group commits to its own
/// `design-consistency-groups/<task-id>` branch and hands it over as a merge request, while the
/// project round commits straight to the project's `arche_branch` and creates no merge request at
/// all. That decision used to be `group_input(ctx).is_some()`, so a group task whose input lost its
/// `files` field (a renamed field, a dispatcher that sent an empty array) did not fail - it took
/// the project path, committed a group's work to the shared branch and skipped the merge request,
/// and nothing downstream could tell the difference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Round {
    /// The project's own `arche_branch`: no group branch, no merge request.
    Project,
    /// One design-consistency group: its own branch and its own merge request.
    Group,
}

/// The group the round summarizes, for a group round, and `None` for the project round.
///
/// A group round whose input names no file fails here instead of falling back to the project
/// round ([`Round`]): the two write to different branches, so "the mode could not be told" is not
/// something to decide by default.
fn round_input(round: Round, ctx: &Context) -> Result<Option<GroupInput>, NodeError> {
    match round {
        Round::Group => {
            let input = group_input(ctx).ok_or_else(|| {
                NodeError::failed(
                    "this round summarizes one group, and its input names no file to summarize: \
                     `files` is missing or empty",
                )
            })?;
            Ok(Some(input))
        }
        Round::Project => Ok(None),
    }
}

#[derive(Debug, Clone)]
struct ProjectInfo {
    id: String,
    git_repository: String,
    git_branch: String,
    arche_url: String,
    arche_branch: String,
}

fn stage_system(base: &str, stage: &str) -> String {
    let base = base.trim();
    if base.is_empty() {
        stage.to_owned()
    } else {
        format!("{base}\n\n## 当前阶段任务\n\n{stage}")
    }
}

pub async fn run(
    model: Arc<dyn ModelGateway>,
    tools: Arc<ToolRegistry>,
    shell: Option<Arc<dyn Shell>>,
    round: Round,
    request: AgentRunRequest,
) -> Result<RunResult, RunError> {
    let shell =
        shell.ok_or_else(|| RunError::Graph("CodeSummary requires an agent shell".to_owned()))?;
    let graph = build_graph(Arc::clone(&shell), round)?;
    let llm = Arc::new(LlmRuntime::new(
        model,
        tools,
        Arc::new(crate::skills::NoSkills),
    ));
    let agent = Agent::new("codesummary", graph, llm);

    let mut context = Context::new();
    context
        .set_var("task_id", request.task_id.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    if let Some(project_id) = &request.project_id {
        context
            .set_var("project_id", project_id.clone())
            .map_err(|error| RunError::Graph(error.to_string()))?;
    }
    context
        .set_var("task_input", request.task_input.clone())
        .map_err(|error| RunError::Graph(error.to_string()))?;
    // The agent definition carries the shared skills (arche, design-writing,
    // code-summary). CodeSummary has no per-node skill loading, so every LLM node
    // receives the same skill prompt plus its own stage prompt.
    let summary_system =
        PromptTemplate::parse(stage_system(&request.system_prompt, SUMMARY_SYSTEM_PROMPT))
            .map_err(|error| RunError::Graph(error.to_string()))?;
    let fix_system = PromptTemplate::parse(stage_system(&request.system_prompt, FIX_SYSTEM_PROMPT))
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let review_system =
        PromptTemplate::parse(stage_system(&request.system_prompt, REVIEW_SYSTEM_PROMPT))
            .map_err(|error| RunError::Graph(error.to_string()))?;
    for (node, system) in [
        ("summarize", &summary_system),
        ("fix", &fix_system),
        ("review_file", &review_system),
        ("review_dir", &review_system),
        ("review_all", &review_system),
    ] {
        context.set_llm_config(
            node,
            LlmConfig {
                model: ModelProfileRef::new(""),
                shared_system: system.clone(),
                tools: vec![
                    "project".to_owned(),
                    "shell".to_owned(),
                    "read_file".to_owned(),
                    "write_file".to_owned(),
                    "edit_file".to_owned(),
                ],
                params: LlmParams::default(),
            },
        );
    }
    context.set_tool_context(graph_agent::ToolContext {
        run_id: request.task_id.clone(),
        agent_id: Some(request.agent_id.clone()),
        task_id: Some(request.task_id.clone()),
        project_id: request.project_id.clone(),
    });

    // Project and task ids are built-in context variables, not graph input.
    let output = agent
        .run(context, Value::Null)
        .await
        .map_err(|error| RunError::Graph(error.to_string()))?;
    let text = match &output.output {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    if output.exit.as_str() == "failed" {
        return Err(RunError::Graph(text));
    }
    Ok(RunResult {
        final_message: Some(text),
    })
}

fn build_graph(shell: Arc<dyn Shell>, round: Round) -> Result<Graph, RunError> {
    let builder = Graph::builder("codesummary")
        .entry("prepare")
        .exit("done")
        .exit("failed")
        .node(
            "prepare",
            PrepareNode {
                shell: Arc::clone(&shell),
                round,
            },
        )
        .node(
            "select_item",
            SelectItemNode {
                shell: Arc::clone(&shell),
            },
        )
        .llm_node("summarize", SummaryNode)
        .llm_node("fix", FixNode)
        .llm_node("review_file", ReviewFileNode)
        .node(
            "apply_file",
            ApplyFileNode {
                shell: Arc::clone(&shell),
            },
        )
        .llm_node("review_dir", ReviewDirNode)
        .node(
            "apply_dir",
            ApplyDirNode {
                shell: Arc::clone(&shell),
            },
        )
        .llm_node("review_all", ReviewAllNode)
        .node(
            "apply_all",
            ApplyAllNode {
                shell: Arc::clone(&shell),
            },
        )
        .node("verify", VerifyNode { shell, round })
        .edge("prepare", 0, "select_item")
        .edge("select_item", 0, "summarize")
        .edge("select_item", 1, "fix")
        .edge("select_item", 2, "review_all")
        .edge("summarize", 0, "review_file")
        .edge("summarize", 1, "review_dir")
        .edge("fix", 0, "review_file")
        .edge("fix", 1, "review_dir")
        .edge("review_file", 0, "apply_file")
        .edge("apply_file", 0, "select_item")
        .edge("apply_file", 1, "fix")
        .edge("apply_file", 2, "failed")
        .edge("review_dir", 0, "apply_dir")
        .edge("apply_dir", 0, "select_item")
        .edge("apply_dir", 1, "fix")
        .edge("apply_dir", 2, "failed")
        .edge("review_all", 0, "verify")
        .edge("review_all", 1, "apply_all")
        .edge("apply_all", 0, "select_item")
        .edge("apply_all", 1, "failed")
        .edge("verify", 0, "done")
        .edge("verify", 1, "failed");
    builder
        .build()
        .map_err(|error| RunError::Graph(error.to_string()))
}

// ---------------------------------------------------------------------------
// Shell helpers
// ---------------------------------------------------------------------------

async fn exec(shell: &Arc<dyn Shell>, command: String) -> Result<ShellOutput, NodeError> {
    match tokio::time::timeout(Duration::from_secs(300), shell.exec(&command)).await {
        Ok(Ok(output)) => Ok(output),
        Ok(Err(error)) => Err(NodeError::failed(error.to_string())),
        Err(_) => Err(NodeError::failed(format!(
            "shell command timed out: {command}"
        ))),
    }
}

async fn arche(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<ShellOutput, NodeError> {
    let command = format!("cd {} && arche {}", quote(workspace), args);
    exec(shell, command).await
}

async fn arche_ok(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<String, NodeError> {
    let output = arche(shell, workspace, args.clone()).await?;
    if output.exit_code != Some(0) {
        return Err(NodeError::failed(format!(
            "arche {args} failed:\n{}",
            output.stderr
        )));
    }
    Ok(output.stdout)
}

async fn arche_source(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    args: String,
) -> Result<String, NodeError> {
    let output = arche(shell, workspace, format!("source {args}")).await?;
    if output.exit_code != Some(0) {
        return Err(NodeError::failed(format!(
            "arche source {args} failed:\n{}",
            output.stderr
        )));
    }
    Ok(output.stdout)
}

fn workspace(ctx: &Context) -> Result<String, NodeError> {
    Ok(ctx.var("arche_workspace")?)
}

fn json_result<T: Serialize>(value: &T) -> Result<Value, NodeError> {
    serde_json::to_value(value).map_err(|error| NodeError::failed(error.to_string()))
}

fn parse_verdict(value: &Value) -> Verdict {
    serde_json::from_value(value.clone()).unwrap_or_else(|_| Verdict {
        passed: false,
        sections: Vec::new(),
        files: Vec::new(),
        directories: Vec::new(),
    })
}

fn no_progress(ctx: &mut Context, signature: String) -> Result<bool, NodeError> {
    let mut seen = ctx.var::<Vec<String>>("seen").unwrap_or_default();
    if seen.contains(&signature) {
        return Ok(true);
    }
    seen.push(signature);
    ctx.set_var("seen", seen)?;
    Ok(false)
}

// ---------------------------------------------------------------------------
// Nodes
// ---------------------------------------------------------------------------

struct PrepareNode {
    shell: Arc<dyn Shell>,
    round: Round,
}

#[async_trait]
impl Node for PrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let project = project_info(ctx).await?;
        let workspace = "/home/project".to_owned();
        let arche_workspace = workspace.clone();
        exec(&self.shell, format!("mkdir -p {}", quote(&workspace))).await?;

        let exists = exec(
            &self.shell,
            format!("test -d {}/.arche", quote(&arche_workspace)),
        )
        .await?
        .exit_code
            == Some(0);

        let group = round_input(self.round, ctx)?;
        let base_branch = group
            .as_ref()
            .map(|group| group.target_branch.trim())
            .filter(|branch| !branch.is_empty())
            .unwrap_or(project.arche_branch.as_str())
            .to_string();
        let source_branch = if group.is_some() {
            ctx.var::<String>("task_id")
                .map(|task_id| format!("design-consistency-groups/{task_id}"))
                .unwrap_or_else(|_| base_branch.clone())
        } else {
            base_branch.clone()
        };

        if exists {
            let reset = arche(&self.shell, &arche_workspace, "reset --hard".to_owned()).await?;
            let checkout = arche(
                &self.shell,
                &arche_workspace,
                format!("checkout {}", quote(&base_branch)),
            )
            .await?;
            if reset.exit_code != Some(0) || checkout.exit_code != Some(0) {
                exec(&self.shell, format!("rm -rf {}", quote(&arche_workspace))).await?;
                clone_workspace(&self.shell, &arche_workspace, &project, &base_branch).await?;
            } else {
                let _ = arche(&self.shell, &arche_workspace, "fetch".to_owned()).await;
                let _ = arche(&self.shell, &arche_workspace, "pull".to_owned()).await;
                let _ = arche_ok(
                    &self.shell,
                    &arche_workspace,
                    format!("source set-url {}", quote(&project.git_repository)),
                )
                .await;
                arche_source(&self.shell, &arche_workspace, "fetch".to_owned()).await?;
                arche_source(
                    &self.shell,
                    &arche_workspace,
                    format!("checkout {}", quote(&project.git_branch)),
                )
                .await?;
            }
        } else {
            clone_workspace(&self.shell, &arche_workspace, &project, &base_branch).await?;
        }

        ctx.set_var("workspace", workspace.clone())?;
        ctx.set_var("arche_workspace", arche_workspace.clone())?;
        ctx.set_var("project_id", project.id.clone())?;
        ctx.set_var("git_branch", project.git_branch.clone())?;
        ctx.set_var("git_repository", project.git_repository.clone())?;
        ctx.set_var("arche_url", project.arche_url.clone())?;
        ctx.set_var("seen", Vec::<String>::new())?;

        if let Some(group) = group {
            if !group.source_git_commit.is_empty() {
                arche_source(
                    &self.shell,
                    &arche_workspace,
                    format!("checkout {}", quote(&group.source_git_commit)),
                )
                .await?;
            }
            // Reuse an existing group branch on retry; otherwise create it at
            // the integration base.
            let _ = arche(&self.shell, &arche_workspace, "pull".to_owned()).await;
            let checkout = arche(
                &self.shell,
                &arche_workspace,
                format!("checkout {}", quote(&source_branch)),
            )
            .await?;
            if checkout.exit_code != Some(0) {
                let _ = arche(
                    &self.shell,
                    &arche_workspace,
                    format!("checkout {}", quote(&base_branch)),
                )
                .await;
                arche_ok(
                    &self.shell,
                    &arche_workspace,
                    format!("branch create {}", quote(&source_branch)),
                )
                .await?;
                arche_ok(
                    &self.shell,
                    &arche_workspace,
                    format!("checkout {}", quote(&source_branch)),
                )
                .await?;
            }
            let mut directories = group.directories.clone();
            for file in &group.files {
                let mut path = file.as_str();
                while let Some((parent, _)) = path.rsplit_once('/') {
                    if parent.is_empty() {
                        break;
                    }
                    directories.push(parent.to_string());
                    path = parent;
                }
            }
            directories.sort();
            directories.dedup();
            directories.sort_by_key(|path| (path.matches('/').count(), path.clone()));
            ctx.set_var("group_directories", directories.clone())?;
            ctx.set_var("group_pending_directories", directories)?;
            ctx.set_var("group_files", group.files.clone())?;
            ctx.set_var("group_pending", group.files.clone())?;
            ctx.set_var("group_target_branch", group.target_branch.clone())?;
            ctx.set_var("group_source_branch", source_branch.clone())?;
            // Whether this run created the group branch or found it is deliberately not
            // recorded: "the branch is here" does not mean "an earlier round published it"
            // (a failed `arche push` leaves the same local branch behind) and it does not
            // mean "this round has content to review" either. `VerifyNode` asks the
            // platform's merge-request record for this task instead.
            ctx.set_var("design_branch", source_branch.clone())?;
        } else {
            ctx.set_var("design_branch", project.arche_branch.clone())?;
            // Align File/Directory objects with the source tree. Pending work
            // is derived from Arche status, not from an in-memory queue.
            arche_ok(&self.shell, &arche_workspace, "source sync".to_owned()).await?;
        }

        Ok(json!({"next":"select"}))
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

/// Pick the next pending File/Directory from Arche status.
struct SelectItemNode {
    shell: Arc<dyn Shell>,
}

#[derive(Debug, Clone, Deserialize)]
struct StatusEntry {
    status: char,
    kind: String,
    source: String,
}

fn parse_status(stdout: &str) -> Vec<StatusEntry> {
    stdout
        .lines()
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let status = fields.next()?.chars().next()?;
            let kind = match fields.next()? {
                "TechnicalFile" => "file".to_owned(),
                "TechnicalDirectory" => "directory".to_owned(),
                other => other.to_owned(),
            };
            let source = fields.next()?.to_owned();
            let _qname = fields.next()?;
            Some(StatusEntry {
                status,
                kind,
                source,
            })
        })
        .collect()
}

/// The work one `status` pass offers, in the order it must be done.
///
/// Directories first, shallowest first: nested files attach their sections under the directory
/// design tree, so parent directory sections must exist and be summarized before their children.
/// A changed concept under a file still belongs to that file, so anything that is neither a
/// directory nor a file is summarized as the file it belongs to.
fn pending_items(entries: &[StatusEntry]) -> Vec<WorkItem> {
    let live = |entry: &&StatusEntry| entry.status != 'D' && !entry.source.is_empty();
    let mut directories: Vec<&StatusEntry> = entries
        .iter()
        .filter(|entry| entry.kind == "directory" && live(entry))
        .collect();
    directories.sort_by(|left, right| {
        left.source
            .matches('/')
            .count()
            .cmp(&right.source.matches('/').count())
            .then_with(|| left.source.cmp(&right.source))
    });
    let mut items: Vec<WorkItem> = directories
        .into_iter()
        .map(|entry| WorkItem::directory(entry.source.clone()))
        .collect();
    items.extend(
        entries
            .iter()
            .filter(|entry| entry.kind == "file" && live(entry))
            .map(|entry| WorkItem::file(entry.source.clone())),
    );
    items.extend(
        entries
            .iter()
            .filter(|entry| entry.kind != "directory" && entry.kind != "file" && live(entry))
            .map(|entry| WorkItem::file(entry.source.clone())),
    );
    items
}

fn rework_sections_for(ctx: &Context, path: &str) -> Vec<String> {
    ctx.var::<std::collections::BTreeMap<String, Vec<String>>>("rework_sections")
        .unwrap_or_default()
        .get(path)
        .cloned()
        .unwrap_or_default()
}

/// Put a rejected file or directory back on the work queue. `review_all`
/// unstages it from the index, so a later `arche status` no longer offers it as
/// pending; without this explicit queue the summary graph would go straight
/// back to `review_all`, see the same open comment, and fail with
/// `{"failed":true}`.
fn enqueue_rework(
    ctx: &mut Context,
    kind: &str,
    path: &str,
    sections: &[String],
) -> Result<(), NodeError> {
    let mut by_path = ctx
        .var::<std::collections::BTreeMap<String, Vec<String>>>("rework_sections")
        .unwrap_or_default();
    by_path.insert(path.to_owned(), sections.to_vec());
    ctx.set_var("rework_sections", by_path)?;

    let (key, queue) = if kind == "directory" {
        (
            "rework_directories",
            ctx.var::<Vec<String>>("rework_directories")
                .unwrap_or_default(),
        )
    } else {
        (
            "rework_files",
            ctx.var::<Vec<String>>("rework_files").unwrap_or_default(),
        )
    };
    let mut queue = queue;
    if !queue.iter().any(|queued| queued == path) {
        queue.push(path.to_owned());
    }
    ctx.set_var(key, queue)?;
    Ok(())
}

fn take_rework_item(ctx: &mut Context) -> Result<Option<WorkItem>, NodeError> {
    for (key, kind) in [
        ("rework_directories", "directory"),
        ("rework_files", "file"),
    ] {
        let mut queue = ctx.var::<Vec<String>>(key).unwrap_or_default();
        if queue.is_empty() {
            continue;
        }
        let path = queue.remove(0);
        ctx.set_var(key, queue)?;
        let mut item = if kind == "directory" {
            WorkItem::directory(path.clone())
        } else {
            WorkItem::file(path.clone())
        };
        item.sections = rework_sections_for(ctx, &path);
        return Ok(Some(item));
    }
    Ok(None)
}

#[async_trait]
impl Node for SelectItemNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        if let Some(item) = take_rework_item(ctx)? {
            tracing::info!(kind = %item.kind, path = %item.path, "selected rework item");
            ctx.set_var("current_item", item.clone())?;
            return json_result(&item);
        }
        if let Ok(mut directories) = ctx.var::<Vec<String>>("group_pending_directories")
            && let Some(path) = directories.first().cloned()
        {
            directories.remove(0);
            ctx.set_var("group_pending_directories", directories)?;
            let mut item = WorkItem::directory(path);
            item.sections = rework_sections_for(ctx, &item.path);
            ctx.set_var("current_item", item.clone())?;
            tracing::info!(kind = %item.kind, path = %item.path, "selected group work item");
            return json_result(&item);
        }
        if let Ok(mut pending) = ctx.var::<Vec<String>>("group_pending") {
            if pending.is_empty() {
                ctx.set_var("current_item", Value::Null)?;
                return Ok(json!({"next":"review_all"}));
            }
            let path = pending.remove(0);
            ctx.set_var("group_pending", pending)?;
            let mut item = WorkItem::file(path);
            item.sections = rework_sections_for(ctx, &item.path);
            ctx.set_var("current_item", item.clone())?;
            tracing::info!(kind = %item.kind, path = %item.path, "selected group work item");
            return json_result(&item);
        }
        // One `status` per pass, not one per work item. `status --porcelain --detail` answers
        // "what is still pending" by diffing the whole index/worktree against HEAD and listing
        // every changed object, so re-running it before each item made a round cost
        // O(items x objects): a repository with 5,000 source files paid a full diff for every
        // file it summarized. Consuming the pending set does not change it - `apply_file` and
        // `apply_dir` only remove the item they just finished - so it is computed once, kept in
        // `pending_items`, and recomputed only when that queue runs out.
        if let Ok(mut pending) = ctx.var::<Vec<WorkItem>>("pending_items") {
            let Some(mut item) = (!pending.is_empty()).then(|| pending.remove(0)) else {
                ctx.set_var("current_item", Value::Null)?;
                return Ok(json!({"next":"review_all"}));
            };
            ctx.set_var("pending_items", pending)?;
            item.sections = rework_sections_for(ctx, &item.path);
            ctx.set_var("current_item", item.clone())?;
            tracing::info!(kind = %item.kind, path = %item.path, "selected work item");
            return json_result(&item);
        }

        let status = arche_ok(
            &self.shell,
            &workspace,
            "status --porcelain --detail".to_owned(),
        )
        .await?;
        let mut pending = pending_items(&parse_status(&status));
        if pending.is_empty() {
            ctx.set_var("pending_items", Vec::<WorkItem>::new())?;
            ctx.set_var("current_item", Value::Null)?;
            return Ok(json!({"next":"review_all"}));
        }
        let mut item = pending.remove(0);
        ctx.set_var("pending_items", pending)?;
        item.sections = rework_sections_for(ctx, &item.path);
        ctx.set_var("current_item", item.clone())?;
        tracing::info!(kind = %item.kind, path = %item.path, "selected work item");
        json_result(&item)
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        if output.get("kind").is_none() {
            return Ok(TransitionIndex(2));
        }
        let has_sections = output
            .get("sections")
            .and_then(Value::as_array)
            .is_some_and(|sections| !sections.is_empty());
        Ok(TransitionIndex(if has_sections { 1 } else { 0 }))
    }

    fn transition_count(&self) -> usize {
        3
    }
}

async fn clone_workspace(
    shell: &Arc<dyn Shell>,
    arche_workspace: &str,
    project: &ProjectInfo,
    branch: &str,
) -> Result<(), NodeError> {
    exec(shell, format!("rm -rf {}", quote(arche_workspace))).await?;
    let output = exec(
        shell,
        format!(
            "arche clone {} {} --branch {}",
            quote(&project.arche_url),
            quote(arche_workspace),
            quote(branch)
        ),
    )
    .await?;
    if output.exit_code != Some(0) {
        return Err(NodeError::failed(format!(
            "arche clone failed:\n{}",
            output.stderr
        )));
    }
    arche_source(shell, arche_workspace, "fetch".to_owned()).await?;
    arche_source(
        shell,
        arche_workspace,
        format!("checkout {}", quote(&project.git_branch)),
    )
    .await?;
    Ok(())
}

async fn project_info(ctx: &mut Context) -> Result<ProjectInfo, NodeError> {
    let registry = ctx.tool_registry()?.clone();
    let output = registry
        .call("project", json!({ "action": "get" }), ctx.tool_context())
        .await
        .map_err(|error| NodeError::failed(error.message))?;
    if output.is_error {
        return Err(NodeError::failed(output.content));
    }
    let text = output.content;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| NodeError::failed(format!("project json: {error}")))?;
    let field = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let project = ProjectInfo {
        id: field("id"),
        git_repository: field("git_repository"),
        git_branch: field("git_branch"),
        arche_url: field("arche_url"),
        arche_branch: field("arche_branch"),
    };
    if project.git_repository.is_empty() {
        return Err(NodeError::failed(
            "project has no git repository; set it before running CodeSummary".to_string(),
        ));
    }
    if project.arche_url.is_empty() {
        return Err(NodeError::failed(
            "project has no Arche repository; create the project repository before running CodeSummary"
                .to_string(),
        ));
    }
    Ok(project)
}

struct SummaryNode;

impl LlmNode for SummaryNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(SUMMARY_PROMPT).expect("valid summary prompt"))
    }

    fn to(&self, _output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        let item = current_work_item(ctx)?;
        Ok(TransitionIndex(match item.kind.as_str() {
            "file" => 0,
            "directory" => 1,
            _ => return Err(NodeError::failed("unknown work item kind")),
        }))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

fn current_work_item(ctx: &Context) -> Result<WorkItem, NodeError> {
    ctx.var("current_item")
        .map_err(|error| NodeError::failed(error.to_string()))
}

struct FixNode;

impl LlmNode for FixNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::parse(FIX_PROMPT).expect("valid fix prompt"))
    }

    fn to(&self, _output: &Value, ctx: &Context) -> Result<TransitionIndex, NodeError> {
        let item = current_work_item(ctx)?;
        Ok(TransitionIndex(match item.kind.as_str() {
            "file" => 0,
            "directory" => 1,
            _ => return Err(NodeError::failed("unknown work item kind")),
        }))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

struct ReviewFileNode;

impl LlmNode for ReviewFileNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(REVIEW_FILE_PROMPT).expect("valid review prompt"))
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

struct ApplyFileNode {
    shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ApplyFileNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let verdict = parse_verdict(&input);
        let workspace = workspace(ctx)?;
        let shell = Arc::clone(&self.shell);
        let mut item = current_work_item(ctx)?;
        tracing::info!(
            file = %item.path,
            passed = verdict.passed,
            sections = ?verdict.sections,
            "file review finished"
        );

        if verdict.passed {
            arche_ok(
                &shell,
                &workspace,
                format!("add --file {}", quote(&item.path)),
            )
            .await?;
            return Ok(json!({"next":"select"}));
        }

        item.sections = verdict.sections.clone();
        ctx.set_var("current_item", item.clone())?;
        let signature = format!("file:{}:{:?}", item.path, item.sections);
        if no_progress(ctx, signature)? {
            return Ok(json!({"failed":true}));
        }
        json_result(&item)
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            match output.get("next").and_then(Value::as_str) {
                Some("select") => 0,
                _ if output.get("failed").and_then(Value::as_bool) == Some(true) => 2,
                _ => 1,
            },
        ))
    }

    fn transition_count(&self) -> usize {
        3
    }
}

struct ReviewDirNode;

impl LlmNode for ReviewDirNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE
            .get_or_init(|| PromptTemplate::parse(REVIEW_DIR_PROMPT).expect("valid review prompt"))
    }

    fn to(&self, _output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(0))
    }

    fn transition_count(&self) -> usize {
        1
    }
}

struct ApplyDirNode {
    shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ApplyDirNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let verdict = parse_verdict(&input);
        let workspace = workspace(ctx)?;
        let shell = Arc::clone(&self.shell);
        let mut item = current_work_item(ctx)?;
        tracing::info!(
            directory = %item.path,
            passed = verdict.passed,
            sections = ?verdict.sections,
            "directory review finished"
        );

        if verdict.passed {
            arche_ok(
                &shell,
                &workspace,
                format!("add --directory {}", quote(&item.path)),
            )
            .await?;
            return Ok(json!({"next":"select"}));
        }

        item.sections = verdict.sections.clone();
        ctx.set_var("current_item", item.clone())?;
        let signature = format!("dir:{}:{:?}", item.path, item.sections);
        if no_progress(ctx, signature)? {
            return Ok(json!({"failed":true}));
        }
        json_result(&item)
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            match output.get("next").and_then(Value::as_str) {
                Some("select") => 0,
                _ if output.get("failed").and_then(Value::as_bool) == Some(true) => 2,
                _ => 1,
            },
        ))
    }

    fn transition_count(&self) -> usize {
        3
    }
}

struct ReviewAllNode;

impl LlmNode for ReviewAllNode {
    fn system(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(""))
    }

    fn user(&self) -> &PromptTemplate {
        static TEMPLATE: std::sync::OnceLock<PromptTemplate> = std::sync::OnceLock::new();
        TEMPLATE.get_or_init(|| PromptTemplate::literal(REVIEW_ALL_PROMPT))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("passed").and_then(Value::as_bool) == Some(true) {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

struct ApplyAllNode {
    shell: Arc<dyn Shell>,
}

#[async_trait]
impl Node for ApplyAllNode {
    async fn run(&self, input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let verdict = parse_verdict(&input);
        let workspace = workspace(ctx)?;
        let signature = format!("all:{input}");
        if no_progress(ctx, signature)? {
            return Err(NodeError::failed(
                "review_all returned the same blocking verdict again; no rework progress"
                    .to_owned(),
            ));
        }

        let mut any = false;
        for item in &verdict.files {
            arche_ok(
                &self.shell,
                &workspace,
                format!("unstage --file {}", quote(&item.path)),
            )
            .await?;
            enqueue_rework(ctx, "file", &item.path, &item.sections)?;
            any = true;
        }
        for item in &verdict.directories {
            arche_ok(
                &self.shell,
                &workspace,
                format!("unstage --directory {}", quote(&item.path)),
            )
            .await?;
            enqueue_rework(ctx, "directory", &item.path, &item.sections)?;
            any = true;
        }
        if !any {
            return Err(NodeError::failed(
                "review_all rejected but returned no files or directories to rework".to_owned(),
            ));
        }
        Ok(json!({"next":"select"}))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("next").and_then(Value::as_str) == Some("select") {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

struct VerifyNode {
    shell: Arc<dyn Shell>,
    round: Round,
}

#[async_trait]
impl Node for VerifyNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let workspace = workspace(ctx)?;
        arche_ok(&self.shell, &workspace, "add -A".to_owned()).await?;
        if let Err(error) = verify_worktree(&self.shell, &workspace).await {
            return Ok(json!({"failed":true, "error": error}));
        }

        let status = arche(&self.shell, &workspace, "status".to_owned())
            .await?
            .stdout;
        let has_staged = status.contains("Changes to be committed:");
        let mut commit = String::new();
        if has_staged {
            let source = arche_source(&self.shell, &workspace, "changes".to_owned()).await?;
            let short = source
                .lines()
                .find_map(|line| line.strip_prefix("commit: "))
                .map(|value| value.chars().take(12).collect::<String>())
                .unwrap_or_default();
            let git_branch = ctx.var::<String>("git_branch").unwrap_or_default();
            let message = format!("CodeSummary: {git_branch}@{short}");
            let output = arche(
                &self.shell,
                &workspace,
                format!("commit -m {} --author code-summary", quote(&message)),
            )
            .await?;
            if output.exit_code != Some(0) {
                return Err(NodeError::failed(format!(
                    "arche commit failed:\n{}",
                    output.stderr
                )));
            }
            commit = output.stdout.trim().to_owned();
            let pushed = arche(&self.shell, &workspace, "push".to_owned()).await?;
            if pushed.exit_code != Some(0) {
                return Err(NodeError::failed(format!(
                    "arche push failed:\n{}",
                    pushed.stderr
                )));
            }
        }
        // A group only reaches the review stage through a published branch. "Nothing staged"
        // means "nothing to submit" only for a group that never submitted anything: the
        // summary stage is re-entered (a style/content review sends it back, `failed` retries
        // into it, conflict resolution re-enters it), and `prepare` checks the group branch
        // out again, so the design committed last round is already in the branch and the
        // model re-summarising the same sources stages nothing.
        //
        // What the local worktree cannot answer is whether that branch ever reached the
        // platform: a local branch is here whether or not the round that created it managed
        // to `arche push` (a failed push fails the run and retries into this stage with the
        // commit already in the branch). The merge-request record for this task is the one
        // witness of "an earlier round handed this branch over", so it is what decides.
        let group_mode = self.round == Round::Group;
        let submitted_before = if group_mode {
            submitted_merge_request(ctx).await?
        } else {
            None
        };
        // A group branch with no merge request and nothing staged may be a branch whose push
        // never landed (the commit is in the branch, the platform never saw it), or a branch
        // that carries nothing to submit at all - `prepare` creates it from the target branch
        // when the group has no design change to make, or when an earlier group already
        // summarised its files. The local branch cannot tell the two apart: it exists in both
        // cases. What separates them is the content the branch holds *relative to the target
        // branch*: publishing the second kind pushed a branch whose head equals the target's
        // and then asked for a merge request, which the platform refuses
        // (`source branch has no new commit`), failing the group - and with it the whole
        // maintenance round - every round, and making the `skipped` exit (`result =
        // 'unchanged'`) unreachable.
        let mut publish = false;
        if group_mode && !has_staged && submitted_before.is_none() {
            let target_branch = ctx.var::<String>("group_target_branch")?;
            publish = ahead_of_target(&self.shell, &workspace, &target_branch).await?;
            if publish {
                let pushed = arche(&self.shell, &workspace, "push".to_owned()).await?;
                if pushed.exit_code != Some(0) {
                    return Err(NodeError::failed(format!(
                        "arche push failed:\n{}",
                        pushed.stderr
                    )));
                }
            }
        }
        // Whether this round put new content into the branch. It is what tells a resubmission
        // (`submitted` with the same head the review already saw, which re-reviews the same
        // design) apart from a submission, and the task caps the resubmissions on it: without
        // that, a rejection the summariser answers with "nothing to change" loops
        // `summary -> review -> summary` for as long as the task exists - one LLM run per
        // round, and the maintenance task above waiting on a group that never ends.
        let submit = group_mode && (has_staged || publish || submitted_before.is_some());
        let changed = has_staged || publish;
        if submit {
            let registry = ctx.tool_registry()?.clone();
            let task_id = ctx.var::<String>("task_id")?;
            let source_branch = ctx.var::<String>("group_source_branch")?;
            let target_branch = ctx.var::<String>("group_target_branch")?;
            registry
                .call(
                    "merge_request",
                    json!({
                        "action": "create_for_task",
                        "task_id": task_id,
                        "source_branch": source_branch,
                        "target_branch": target_branch,
                        "title": format!("CodeSummary: {source_branch}"),
                        "description": "Code summary group submitted for Arche design review",
                    }),
                    ctx.tool_context(),
                )
                .await
                .map_err(|error| {
                    NodeError::failed(format!("merge request creation failed: {}", error.message))
                })?;
        }
        Ok(json!({
            "next": "done",
            "commit": commit,
            "staged": has_staged,
            "changed": changed,
            "submitted": submit,
        }))
    }

    fn to(&self, output: &Value, _ctx: &Context) -> Result<TransitionIndex, NodeError> {
        Ok(TransitionIndex(
            if output.get("next").and_then(Value::as_str) == Some("done") {
                0
            } else {
                1
            },
        ))
    }

    fn transition_count(&self) -> usize {
        2
    }
}

/// The merge request the platform already recorded for this group task, if there is one.
///
/// The tool answers `{"merge_request": null}` for a task without a request; any other failure
/// means the record could not be read, which is a different thing and fails the run.
async fn submitted_merge_request(ctx: &Context) -> Result<Option<Value>, NodeError> {
    let registry = ctx.tool_registry()?.clone();
    let task_id = ctx.var::<String>("task_id")?;
    let output = registry
        .call(
            "merge_request",
            json!({"action": "get_for_task", "task_id": task_id}),
            ctx.tool_context(),
        )
        .await
        .map_err(|error| {
            NodeError::failed(format!(
                "cannot read the group merge request: {}",
                error.message
            ))
        })?;
    if output.is_error {
        return Err(NodeError::failed(format!(
            "cannot read the group merge request: {}",
            output.content
        )));
    }
    let value: Value = serde_json::from_str(&output.content)
        .map_err(|error| NodeError::failed(format!("merge request answer is not JSON: {error}")))?;
    Ok(value
        .get("merge_request")
        .filter(|request| !request.is_null())
        .cloned())
}

/// Whether the checked-out branch holds design content `reference` does not - i.e. whether
/// there is anything to publish. `arche diff --ref` compares the worktree, which equals the
/// branch head once the round has committed, against the reference branch's snapshot, and
/// prints one row per differing object after its two header lines.
///
/// This is the question the publish decision needs: "the branch exists" is true both for a
/// branch left by a round whose push failed and for the branch `prepare` just created from
/// the target, and only the first one has something to submit.
///
/// The answer has three values, not two: content, no content, and "the comparison could not
/// be made" - `arche` itself failed (shell error, the 300 s timeout) or the reference does
/// not resolve in this workspace. Folding the third into "no content" made the caller take
/// the `skipped` exit (`result = 'unchanged'`), so a transient failure ended the group as
/// "this group's design already matches the code" and the round carried on to integration and
/// merge without the design the group had committed to its branch. A failed comparison has to
/// fail the node: that ends the group in `failed`, which is visible and retryable, instead of
/// silently dropping the content.
async fn ahead_of_target(
    shell: &Arc<dyn Shell>,
    workspace: &str,
    reference: &str,
) -> Result<bool, NodeError> {
    let output = arche(shell, workspace, format!("diff --ref {}", quote(reference))).await?;
    if output.exit_code != Some(0) {
        let detail = if output.stderr.trim().is_empty() {
            output.stdout.trim()
        } else {
            output.stderr.trim()
        };
        return Err(NodeError::failed(format!(
            "arche diff --ref {reference} failed, so whether the branch has content to publish \
             is unknown:\n{detail}"
        )));
    }
    Ok(output.stdout.lines().count() > 2)
}

async fn verify_worktree(shell: &Arc<dyn Shell>, workspace: &str) -> Result<(), String> {
    for command in ["check", "structure check"] {
        let output = arche(shell, workspace, command.to_owned())
            .await
            .map_err(|error| error.to_string())?;
        // `arche check` always exits 0; validation errors are printed to
        // stdout. `arche structure check` still reports failure through its
        // exit status and prints `ok` on success.
        let passed = output.exit_code == Some(0)
            && (command != "check"
                || (output.stdout.trim().is_empty() && output.stderr.trim().is_empty()));
        if !passed {
            let message = if output.stderr.trim().is_empty() {
                output.stdout.trim().to_owned()
            } else {
                format!("{}\n{}", output.stdout.trim(), output.stderr.trim())
                    .trim()
                    .to_owned()
            };
            return Err(format!("arche {command} failed: {message}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolError;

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
        let error = round_input(Round::Group, &context)
            .expect_err("a group round without files was accepted");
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
}
