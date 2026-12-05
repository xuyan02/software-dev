//! Sign-in, setup and the inspection/trigger forms.

use foundry_domain::{IssueClassification, IssueConfidence, IssueTriage};
use serde::{Deserialize, Serialize};
// ---------------------------------------------------------------------------
// Authentication
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct NewInspectionForm {
    pub kind: String,
    #[serde(default)]
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateInspectionRequest {
    /// style, logic, cohesion, consistency or design.
    pub kind: String,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CreateTriggerRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub workflow_id: String,
    #[serde(default)]
    pub input: serde_json::Value,
    pub schedule: String,
    #[serde(default)]
    pub title_template: Option<String>,
    #[serde(default)]
    pub description_template: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateTriggerRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
    #[serde(default)]
    pub schedule: Option<String>,
    #[serde(default)]
    pub title_template: Option<String>,
    #[serde(default)]
    pub description_template: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct NewTriggerForm {
    pub name: String,
    pub workflow_id: String,
    pub schedule: String,
    #[serde(default)]
    pub scope: String,
}

#[derive(Debug, Deserialize)]
pub struct TriageIssueRequest {
    pub classification: IssueClassification,
    pub root_cause: String,
    pub confidence: IssueConfidence,
    pub decision: String,
    #[serde(default)]
    pub notes: Option<String>,
}

impl TriageIssueRequest {
    pub fn into_triage(self) -> IssueTriage {
        IssueTriage {
            classification: self.classification,
            root_cause: self.root_cause,
            confidence: self.confidence,
            decision: self.decision,
            notes: self.notes,
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub handle: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
pub struct LoginResponse {
    pub token: String,
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: time::OffsetDateTime,
    pub account: foundry_domain::Account,
}

#[derive(Debug, Deserialize, Default)]
pub struct LoginQuery {
    #[serde(default)]
    pub next: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct LoginForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub next: String,
}

/// Step one of first-run setup: sign in with the initial identity configured in
/// the config file. This identity is only an authorization gate; it is never
/// stored as an account.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SetupLoginForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub password: String,
}

/// Step two of first-run setup: the operator creates the real administrator
/// account after the initial identity has been verified.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SetupAdminForm {
    #[serde(default)]
    pub handle: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub confirm_password: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SelectProjectForm {
    #[serde(default)]
    pub project: String,
}
