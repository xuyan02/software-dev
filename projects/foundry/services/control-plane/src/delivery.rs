//! Merge-request reconciliation and automatic design merges.
//!
//! Everything here performs external I/O - `git push` to the project's upstream,
//! the provider's HTTP API, and the scan that repairs merge requests an LLM
//! reviewer forgot to create - so it runs on its own loop instead of sharing the
//! task dispatcher's second.

use foundry_adapter_postgres::{PostgresStore, REVIEW_SCAN_LIMIT};
use foundry_app::{
    CreateArcheMergeRequest, MergeRequestService, ProjectRepository, TaskUseCases, TaskViewer,
};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::arche::branch_for_workflow;

/// How often the reconciliation below retries a task it cannot open a merge request for at
/// the loop's own rate (once per second) before it slows down and says so on the task.
const MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS: u32 = 20;

/// Once the fast retries are used up, how long the reconciliation waits before trying the
/// same task again. The failures it reports need a human to change the repository (create
/// the source branch, push a commit, rebase), so giving up for good would leave the task in
/// `human_review` with no merge request and no path back: the person fixes the branch, and
/// the next back-off tick picks the task up. `agentd` and this process can restart at any
/// time, which would otherwise be the only way to re-arm the count.
const ARCHIVE_MERGE_REQUEST_BACKOFF: Duration = Duration::from_secs(300);

/// One task's attempts at getting its missing merge request created: the count decides when
/// the failure is recorded on the task (once, at the cap), the timestamp provides the
/// back-off above.
#[derive(Default)]
struct MissingMergeRequestAttempts {
    attempts: u32,
    last_attempt: Option<Instant>,
}

/// Every task that changes the Arche repository must have a merge request before
/// a human can approve it. Reviewers normally create it; this reconciliation
/// closes the gap when an LLM reviewer forgets.
///
/// The failures `create_for_task` reports here are validation failures that do not heal on
/// their own (`源分支不存在`, `source branch has no new commit`, `rebase before opening the
/// merge request`, `当前账号不是这个任务的活动 actor`) - exactly the cases this function
/// exists for. It runs once per second, so an unconditional retry hammered the gateway and
/// wrote one `warn` per second per stuck task, and the person waiting on the task saw only
/// "waiting for approval with nothing to approve". Attempts are counted per task, the fast
/// retries stop after `MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS`, the retries then continue at
/// `ARCHIVE_MERGE_REQUEST_BACKOFF`, and the failure is recorded on the task itself *once* -
/// on the attempt that reaches the cap - so the notice stays the first thing a reader sees
/// instead of one of hundreds of identical copies.
async fn ensure_arche_merge_requests(
    store: &PostgresStore,
    merge_requests: &MergeRequestService,
    tasks: &Arc<dyn TaskUseCases>,
    attempts: &mut std::collections::HashMap<uuid::Uuid, MissingMergeRequestAttempts>,
) {
    let rows = match store.arche_human_review_tasks(REVIEW_SCAN_LIMIT).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!(%error, "cannot list arche human review tasks");
            return;
        }
    };
    // Only tasks that are still waiting need a count: one that got its merge request (or
    // left `human_review`) starts from zero if it ever comes back.
    let waiting: Vec<uuid::Uuid> = rows.iter().map(|row| row.0).collect();
    attempts.retain(|id, _| waiting.contains(id));
    for (task_id, project_id, workflow, acceptor_id) in rows {
        let Ok(Some(project)) = ProjectRepository::get(store, project_id).await else {
            continue;
        };
        match merge_requests
            .for_task_review(&project, task_id, TaskViewer::system())
            .await
        {
            Ok(Some(_)) => continue,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, %task_id, "cannot read task merge request");
                continue;
            }
        }
        let Some(source_branch) = branch_for_workflow(&workflow, task_id) else {
            continue;
        };
        // Slow down instead of stopping: the whole point of the notice below is that a
        // person changes the repository, and this is the only path that creates the missing
        // merge request, so it has to keep looking.
        if let Some(previous) = attempts.get(&task_id)
            && previous.attempts >= MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS
            && previous
                .last_attempt
                .is_some_and(|last| last.elapsed() < ARCHIVE_MERGE_REQUEST_BACKOFF)
        {
            continue;
        }
        let title = format!("Arche repository change: {}", project.name);
        let description = format!("{workflow} 任务的设计空间修改，等待人类审批合入。");
        if let Err(error) = merge_requests
            .create_for_task(
                &project,
                task_id,
                acceptor_id,
                CreateArcheMergeRequest {
                    title,
                    description,
                    source_branch: source_branch.clone(),
                    target_branch: project.arche_branch.clone(),
                },
            )
            .await
        {
            // The count stops at the cap, and the notice below is tied to *reaching* it
            // rather than to every attempt: the slow retries go on for as long as the task
            // stays in `human_review` (that is the point of the back-off), so writing the
            // same comment on each of them grew the task's comment list without bound
            // (one every 300 s, ~288 a day) and buried the first failure - the one that
            // names the branch a person has to fix - under hundreds of copies. Now the
            // notice (and the `error` line) appears exactly once per task, on the attempt
            // that reaches the cap, and a later successful creation re-arms it.
            let (attempt, reached_cap_now) = {
                let state = attempts.entry(task_id).or_default();
                state.last_attempt = Some(Instant::now());
                let before = state.attempts;
                state.attempts = (state.attempts + 1).min(MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS);
                (state.attempts, before < MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS)
            };
            if reached_cap_now && attempt >= MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS {
                tracing::error!(
                    %error,
                    %task_id,
                    workflow,
                    attempt,
                    "cannot create the missing arche merge request; retrying slowly"
                );
                let notice = format!(
                    "无法为这个任务创建设计空间合并请求（已尝试 {attempt} 次，最后一次原因：{error}）。\n\
                     任务停在 `human_review`，但没有可审批的合并请求；请在项目里检查源分支 `{source_branch}` \
                     是否存在、是否包含目标分支 `{target}` 的最新提交。控制面每 {seconds} 秒会再试一次，\
                     修好分支后不需要重启服务，也不需要重新运行审批。",
                    target = project.arche_branch,
                    seconds = ARCHIVE_MERGE_REQUEST_BACKOFF.as_secs(),
                );
                if let Err(comment_error) = tasks
                    .add_comment(
                        project_id,
                        task_id,
                        acceptor_id,
                        notice,
                        TaskViewer::system(),
                    )
                    .await
                {
                    tracing::warn!(
                        %comment_error,
                        %task_id,
                        "cannot record the missing arche merge request on the task"
                    );
                }
            } else if attempt >= MAX_ARCHIVE_MERGE_REQUEST_ATTEMPTS {
                // Already at the cap: the task carries the notice, and a retry every
                // `ARCHIVE_MERGE_REQUEST_BACKOFF` is not news.
                tracing::debug!(
                    %error,
                    %task_id,
                    workflow,
                    attempt,
                    "cannot create missing arche merge request; retrying slowly"
                );
            } else {
                tracing::warn!(
                    %error,
                    %task_id,
                    workflow,
                    attempt,
                    "cannot create missing arche merge request; retrying"
                );
            }
            continue;
        }
        attempts.remove(&task_id);
    }
}

/// How often the automatic design merge is retried before it gives up (and
/// leaves the merge request open for a human).
const MAX_AUTO_MERGE_ATTEMPTS: u32 = 20;

/// Reconciles recorded merge requests with the repositories and advances the
/// automatic design merges.
///
/// Every step here performs external I/O: `git push` to the project's upstream,
/// the provider's HTTP API, and the repository scan that repairs missing merge
/// requests. Those take seconds to minutes and can retry, so this loop is
/// separate from the task dispatcher below: a slow repository delays only the
/// next delivery round, never the wake-up of ready tasks.
pub(crate) async fn run_merge_request_delivery(
    store: Arc<PostgresStore>,
    merge_requests: Arc<MergeRequestService>,
    tasks: Arc<dyn TaskUseCases>,
) {
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    // Some failures never heal on their own: the source branch moved after the merge
    // request was recorded, the target branch is no longer the expected head, or the
    // approved content changed. The loop retries once per second, so these used to be
    // retried for ever at `debug!` - which this process filters out - and the task
    // stayed in `human_review` with nothing anywhere saying why. Attempts are counted
    // per merge request and reported at `warn` (then once at `error`), so a stuck
    // auto-merge is visible and stops hammering the repository.
    let mut merge_attempts: std::collections::HashMap<uuid::Uuid, u32> =
        std::collections::HashMap::new();
    // Same reason as `merge_attempts`, for the reconciliation above.
    let mut missing_merge_requests: std::collections::HashMap<
        uuid::Uuid,
        MissingMergeRequestAttempts,
    > = std::collections::HashMap::new();
    loop {
        interval.tick().await;
        ensure_arche_merge_requests(
            store.as_ref(),
            merge_requests.as_ref(),
            &tasks,
            &mut missing_merge_requests,
        )
        .await;
        match store.pending_auto_design_merges(REVIEW_SCAN_LIMIT).await {
            Ok(rows) => {
                let pending: Vec<uuid::Uuid> = rows.iter().map(|row| row.1).collect();
                merge_attempts.retain(|id, _| pending.contains(id));
                for (project_id, merge_request_id, owner_id) in rows {
                    let attempts = merge_attempts.entry(merge_request_id).or_insert(0);
                    if *attempts >= MAX_AUTO_MERGE_ATTEMPTS {
                        continue;
                    }
                    *attempts += 1;
                    let attempt = *attempts;
                    let Ok(Some(project)) =
                        ProjectRepository::get(store.as_ref(), project_id).await
                    else {
                        continue;
                    };
                    let mut failed: Option<String> = None;
                    if let Err(error) = merge_requests
                        .approve(&project, merge_request_id, owner_id)
                        .await
                    {
                        failed = Some(format!("approval: {error}"));
                    }
                    if failed.is_none()
                        && let Err(error) = merge_requests
                            .merge(&project, merge_request_id, owner_id)
                            .await
                    {
                        failed = Some(format!("merge: {error}"));
                    }
                    if let Some(reason) = failed {
                        if attempt >= MAX_AUTO_MERGE_ATTEMPTS {
                            tracing::error!(
                                project_id = %project_id,
                                merge_request_id = %merge_request_id,
                                attempt,
                                reason,
                                "auto design merge keeps failing; no longer retrying it"
                            );
                        } else {
                            tracing::warn!(
                                project_id = %project_id,
                                merge_request_id = %merge_request_id,
                                attempt,
                                reason,
                                "auto design merge failed; retrying"
                            );
                        }
                    }
                }
            }
            Err(error) => tracing::warn!(%error, "auto design merge scan failed"),
        }
    }
}
