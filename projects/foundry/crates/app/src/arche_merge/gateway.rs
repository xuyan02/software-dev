//! The arche server surface the merge-request flow needs, and the gateway
//! used when no readable design space is configured.

use crate::ServiceError;
use async_trait::async_trait;
use foundry_domain::{MergeRequestDiff, Project};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArcheGatewayError {
    Conflict(String),
    NotFound(String),
    Backend(String),
}

impl std::fmt::Display for ArcheGatewayError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Conflict(message) | Self::NotFound(message) | Self::Backend(message) => {
                formatter.write_str(message)
            }
        }
    }
}

impl From<ArcheGatewayError> for ServiceError {
    fn from(error: ArcheGatewayError) -> Self {
        match error {
            // The gateway says `Conflict` for "the branch moved under you", which is not a
            // malformed request: it answers 409 so the caller can refresh and retry.
            ArcheGatewayError::Conflict(message) => Self::MergeConflict(message),
            ArcheGatewayError::NotFound(message) => Self::Validation(message),
            ArcheGatewayError::Backend(message) => Self::Internal(message),
        }
    }
}

/// Branch and diff access for the arche server.
#[async_trait]
pub trait ArcheGateway: Send + Sync {
    async fn branches(&self, project: &Project) -> Result<Vec<String>, ArcheGatewayError>;

    async fn branch_head(
        &self,
        project: &Project,
        branch: &str,
    ) -> Result<Option<String>, ArcheGatewayError>;

    /// Digest of design content at `commit`, excluding review comments.
    async fn content_digest(
        &self,
        project: &Project,
        commit: &str,
    ) -> Result<String, ArcheGatewayError>;

    async fn is_ancestor(
        &self,
        project: &Project,
        ancestor: &str,
        descendant: &str,
    ) -> Result<bool, ArcheGatewayError>;

    async fn diff(
        &self,
        project: &Project,
        from_commit: &str,
        to_commit: &str,
    ) -> Result<MergeRequestDiff, ArcheGatewayError>;

    /// Count design-document comments on `branch` reachable from `commit`.
    async fn comment_count(
        &self,
        project: &Project,
        branch: &str,
        commit: &str,
    ) -> Result<usize, ArcheGatewayError>;

    /// Move `target_branch` to `source_commit` only when the current target
    /// still equals `expected_target` and target is an ancestor of source.
    async fn fast_forward(
        &self,
        project: &Project,
        target_branch: &str,
        expected_target: &str,
        source_commit: &str,
    ) -> Result<(), ArcheGatewayError>;

    async fn delete_branch(&self, project: &Project, branch: &str)
    -> Result<(), ArcheGatewayError>;
}

/// Gateway used when Foundry was started against a arche server it
/// cannot read locally. Listing and merging are unavailable until a remote
/// gateway is configured.
pub struct UnavailableArcheGateway;

#[async_trait]
impl ArcheGateway for UnavailableArcheGateway {
    async fn branches(&self, _project: &Project) -> Result<Vec<String>, ArcheGatewayError> {
        Err(unavailable())
    }

    async fn branch_head(
        &self,
        _project: &Project,
        _branch: &str,
    ) -> Result<Option<String>, ArcheGatewayError> {
        Err(unavailable())
    }

    async fn content_digest(
        &self,
        _project: &Project,
        _commit: &str,
    ) -> Result<String, ArcheGatewayError> {
        Err(unavailable())
    }

    async fn is_ancestor(
        &self,
        _project: &Project,
        _ancestor: &str,
        _descendant: &str,
    ) -> Result<bool, ArcheGatewayError> {
        Err(unavailable())
    }

    async fn diff(
        &self,
        _project: &Project,
        _from_commit: &str,
        _to_commit: &str,
    ) -> Result<MergeRequestDiff, ArcheGatewayError> {
        Err(unavailable())
    }

    async fn comment_count(
        &self,
        _project: &Project,
        _branch: &str,
        _commit: &str,
    ) -> Result<usize, ArcheGatewayError> {
        Err(unavailable())
    }

    async fn fast_forward(
        &self,
        _project: &Project,
        _target_branch: &str,
        _expected_target: &str,
        _source_commit: &str,
    ) -> Result<(), ArcheGatewayError> {
        Err(unavailable())
    }

    async fn delete_branch(
        &self,
        _project: &Project,
        _branch: &str,
    ) -> Result<(), ArcheGatewayError> {
        Err(unavailable())
    }
}

fn unavailable() -> ArcheGatewayError {
    ArcheGatewayError::Backend("本地设计空间不可用；合并请求需要可读写的设计空间服务器".to_string())
}
