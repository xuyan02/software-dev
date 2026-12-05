//! The one place a wire string becomes a domain enum.

use foundry_domain::{
    AccountKind, AccountRole, AccountStatus, IssueKind, IssueSeverity, IssueSourceKind,
    IssueStatus, ProjectRole, ProjectStatus,
};
pub(crate) fn default_if_empty(value: &str, fallback: &str) -> String {
    if value.is_empty() {
        fallback.to_string()
    } else {
        value.to_string()
    }
}

pub fn parse_account_kind(value: &str) -> AccountKind {
    match value {
        "agent" => AccountKind::Agent,
        _ => AccountKind::Human,
    }
}

pub fn parse_account_role(value: &str) -> AccountRole {
    match value {
        "admin" => AccountRole::Admin,
        _ => AccountRole::Member,
    }
}

pub fn parse_account_status(value: &str) -> AccountStatus {
    match value {
        "suspended" => AccountStatus::Suspended,
        _ => AccountStatus::Active,
    }
}

pub fn parse_project_role(value: &str) -> ProjectRole {
    match value {
        "viewer" => ProjectRole::Viewer,
        "maintainer" => ProjectRole::Maintainer,
        "owner" => ProjectRole::Owner,
        _ => ProjectRole::Member,
    }
}

pub fn parse_project_status(value: &str) -> ProjectStatus {
    match value {
        "archived" => ProjectStatus::Archived,
        _ => ProjectStatus::Active,
    }
}

pub fn parse_issue_kind(value: &str) -> IssueKind {
    match value {
        "bug" => IssueKind::Bug,
        "question" => IssueKind::Question,
        "idea" => IssueKind::Idea,
        "task_request" => IssueKind::TaskRequest,
        "incident" => IssueKind::Incident,
        _ => IssueKind::Feedback,
    }
}

pub fn parse_issue_source_kind(value: &str) -> IssueSourceKind {
    match value {
        "customer" => IssueSourceKind::Customer,
        "support" => IssueSourceKind::Support,
        "monitoring" => IssueSourceKind::Monitoring,
        "analytics" => IssueSourceKind::Analytics,
        "incident" => IssueSourceKind::Incident,
        "other" => IssueSourceKind::Other,
        _ => IssueSourceKind::Internal,
    }
}

pub fn parse_issue_severity(value: &str) -> Option<IssueSeverity> {
    match value {
        "s1" => Some(IssueSeverity::S1),
        "s2" => Some(IssueSeverity::S2),
        "s3" => Some(IssueSeverity::S3),
        "s4" => Some(IssueSeverity::S4),
        _ => None,
    }
}

pub fn parse_issue_status(value: &str) -> IssueStatus {
    match value {
        "pooled" => IssueStatus::Pooled,
        "in_progress" => IssueStatus::InProgress,
        "resolved" => IssueStatus::Resolved,
        "closed" => IssueStatus::Closed,
        "rejected" => IssueStatus::Rejected,
        "duplicate" => IssueStatus::Duplicate,
        _ => IssueStatus::Open,
    }
}
