//! Policy adapters.
//!
//! `DemoPolicy` encodes the MVP separation of duties:
//!
//! * humans may do anything the domain state machine allows;
//! * agents may create, comment on and triage issues (`CreateIssue`, `CommentIssue`,
//!   `TriageIssue`), and may move an issue along the transitions
//!   [`agent_issue_transition_allowed`] lists - forward to `Pooled`, `InProgress`, `Resolved` or
//!   `Duplicate`, and `Resolved` -> `Closed` - but may not reject an issue or reopen a resolved
//!   one. There is no product-level issue in this model: `ActionContext` carries only the actor,
//!   the action and the resource (`Resource::Issue(Uuid)` has no kind or level), so a rule about
//!   issue kinds is not visible to this policy and, if one is needed, is enforced by the caller
//!   that can see the issue;
//! * the system itself may not initiate user-facing changes.
//!
//! Replace it with an OPA/Cedar client when the policy outgrows code.

use fornax_app::{Action, ActionContext, PolicyDenied, PolicyEngine};
use fornax_domain::{Actor, IssueStatus};

#[derive(Debug, Clone, Copy, Default)]
pub struct DemoPolicy;

impl PolicyEngine for DemoPolicy {
    fn check(&self, context: &ActionContext) -> Result<(), PolicyDenied> {
        match (&context.actor, &context.action) {
            (Actor::Human { .. }, _) => Ok(()),
            (
                Actor::Agent { .. },
                Action::CreateIssue | Action::CommentIssue | Action::TriageIssue,
            ) => Ok(()),
            (Actor::Agent { .. }, Action::TransitionIssue { from, to }) => {
                if agent_issue_transition_allowed(*from, *to) {
                    Ok(())
                } else {
                    Err(PolicyDenied::new(format!(
                        "agents may not move an issue from {from:?} to {to:?}"
                    )))
                }
            }
            (Actor::System, _) => Err(PolicyDenied::new(
                "system actors cannot change work items without a human or agent identity",
            )),
        }
    }
}

/// The `(from, to)` pairs an agent may use: `Open`, `Pooled` and `InProgress` may move to
/// `Pooled`, `InProgress`, `Resolved`, `Closed` or `Duplicate`, and `Resolved` may move to
/// `Closed`.
///
/// Everything else is a human decision: `Rejected` at any point, and the reopen
/// `Resolved` -> `InProgress` (the domain allows it for humans, see
/// `crates/domain/src/issue.rs`), as well as any move out of `Closed` or `Duplicate`.
fn agent_issue_transition_allowed(from: IssueStatus, to: IssueStatus) -> bool {
    use IssueStatus::*;
    matches!(
        (from, to),
        (Open, Pooled | InProgress | Resolved | Duplicate)
            | (Pooled, Pooled | InProgress | Resolved | Closed | Duplicate)
            | (
                InProgress,
                Pooled | InProgress | Resolved | Closed | Duplicate
            )
            | (Resolved, Closed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use fornax_app::Resource;
    use uuid::Uuid;

    fn issue_context(actor: Actor, from: IssueStatus, to: IssueStatus) -> ActionContext {
        ActionContext {
            actor,
            action: Action::TransitionIssue { from, to },
            resource: Resource::Issue(Uuid::now_v7()),
        }
    }

    #[test]
    fn agent_can_work_an_issue_forward() {
        DemoPolicy
            .check(&issue_context(
                Actor::agent("fixer", "developer"),
                IssueStatus::Open,
                IssueStatus::InProgress,
            ))
            .unwrap();
        DemoPolicy
            .check(&issue_context(
                Actor::agent("fixer", "developer"),
                IssueStatus::InProgress,
                IssueStatus::Resolved,
            ))
            .unwrap();
    }

    #[test]
    fn agent_routes_issues_through_the_pools() {
        for (from, to) in [
            (IssueStatus::Open, IssueStatus::Pooled),
            (IssueStatus::Pooled, IssueStatus::InProgress),
            (IssueStatus::InProgress, IssueStatus::Pooled),
            (IssueStatus::InProgress, IssueStatus::Duplicate),
        ] {
            DemoPolicy
                .check(&issue_context(Actor::agent("worker", "worker"), from, to))
                .unwrap_or_else(|error| panic!("{from:?} -> {to:?}: {error:?}"));
        }
    }

    #[test]
    fn agent_can_close_resolved_work_but_not_reject() {
        DemoPolicy
            .check(&issue_context(
                Actor::agent("fixer", "developer"),
                IssueStatus::Resolved,
                IssueStatus::Closed,
            ))
            .unwrap();
        assert!(
            DemoPolicy
                .check(&issue_context(
                    Actor::agent("reviewer", "fixer"),
                    IssueStatus::Open,
                    IssueStatus::Rejected,
                ))
                .is_err()
        );
    }

    /// The verifier checks the merged branch and closes the Issue itself. It
    /// reaches `verify` while the Issue is still `pooled` (active binding), so
    /// closing from there must be allowed; an untriaged `open` Issue may not.
    #[test]
    fn agent_can_close_a_verified_issue() {
        for from in [IssueStatus::Pooled, IssueStatus::InProgress] {
            DemoPolicy
                .check(&issue_context(
                    Actor::agent("verifier", "verifier"),
                    from,
                    IssueStatus::Closed,
                ))
                .unwrap_or_else(|error| panic!("{from:?} -> closed: {error:?}"));
        }
        assert!(
            DemoPolicy
                .check(&issue_context(
                    Actor::agent("verifier", "verifier"),
                    IssueStatus::Open,
                    IssueStatus::Closed,
                ))
                .is_err()
        );
    }

    #[test]
    fn human_can_reject_an_issue() {
        DemoPolicy
            .check(&issue_context(
                Actor::human("pm"),
                IssueStatus::Open,
                IssueStatus::Rejected,
            ))
            .unwrap();
    }
}
