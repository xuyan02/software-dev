//! Preparing the checkout and handing out the items a round still has to do.

use async_trait::async_trait;
use graph_agent::{Context, Node, NodeError, TransitionIndex};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::Shell;
use crate::tool_shell::quote;
use crate::workspace::{self, Project, ShellCommands};

use super::*;

pub(crate) struct PrepareNode {
    pub(crate) shell: Arc<dyn Shell>,
    pub(crate) round: Round,
}

#[async_trait]
impl Node for PrepareNode {
    async fn run(&self, _input: Value, ctx: &mut Context) -> Result<Value, NodeError> {
        let project = project_info(ctx).await?;
        let group = round_input(self.round, ctx)?;
        let base_branch = group
            .as_ref()
            .map(|group| group.target_branch.trim())
            .filter(|branch| !branch.is_empty())
            .unwrap_or(project.arche_branch.as_str())
            .to_owned();
        let source_branch = if group.is_some() {
            ctx.var::<String>("task_id")
                .map(|task_id| format!("design-consistency-groups/{task_id}"))
                .unwrap_or_else(|_| base_branch.clone())
        } else {
            base_branch.clone()
        };

        // The checkout, its health and the source alignment are the shared
        // workspace rules (`crate::workspace`); this stage only adds the group
        // branch on top.
        prepare_checkout(&mut ShellCommands(&self.shell), &project, &base_branch)
            .await
            .map_err(NodeError::failed)?;
        workspace::publish(ctx, &project, None)?;
        ctx.set_var("seen", Vec::<String>::new())?;

        if let Some(group) = group {
            if !group.source_git_commit.is_empty() {
                arche_source(
                    &self.shell,
                    workspace::WORKSPACE,
                    format!("checkout {}", quote(&group.source_git_commit)),
                )
                .await?;
            }
            // Reuse an existing group branch on retry; otherwise create it at
            // the integration base.
            let _ = arche(&self.shell, workspace::WORKSPACE, "pull".to_owned()).await;
            let checkout = arche(
                &self.shell,
                workspace::WORKSPACE,
                format!("checkout {}", quote(&source_branch)),
            )
            .await?;
            if checkout.exit_code != Some(0) {
                let _ = arche(
                    &self.shell,
                    workspace::WORKSPACE,
                    format!("checkout {}", quote(&base_branch)),
                )
                .await;
                arche_ok(
                    &self.shell,
                    workspace::WORKSPACE,
                    format!("branch create {}", quote(&source_branch)),
                )
                .await?;
                arche_ok(
                    &self.shell,
                    workspace::WORKSPACE,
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
            arche_ok(&self.shell, workspace::WORKSPACE, "source sync".to_owned()).await?;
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
pub(crate) struct SelectItemNode {
    pub(crate) shell: Arc<dyn Shell>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct StatusEntry {
    pub(crate) status: char,
    pub(crate) kind: String,
    pub(crate) source: String,
}

pub(crate) fn parse_status(stdout: &str) -> Vec<StatusEntry> {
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
pub(crate) fn pending_items(entries: &[StatusEntry]) -> Vec<WorkItem> {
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

pub(crate) fn rework_sections_for(ctx: &Context, path: &str) -> Vec<String> {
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
pub(crate) fn enqueue_rework(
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

pub(crate) fn take_rework_item(ctx: &mut Context) -> Result<Option<WorkItem>, NodeError> {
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
        let workspace = workspace_path(ctx)?;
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

/// The project this run works on, with the fields this stage cannot work without.
pub(crate) async fn project_info(ctx: &mut Context) -> Result<Project, NodeError> {
    let project = Project::read(ctx).await?;
    project.require_source().map_err(|error| {
        NodeError::failed(format!("{error}; set it before running CodeSummary"))
    })?;
    project.require_arche().map_err(|error| {
        NodeError::failed(format!(
            "{error}; create the project repository before running CodeSummary"
        ))
    })?;
    Ok(project)
}
