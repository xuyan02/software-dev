use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use fornax_app::{RepoError, ServiceError};
use serde_json::{Value, json};

/// The error type the JSON API answers with.
///
/// The wire shape is `{"error": {"code": "...", "message": "...", ...details}}`: `code` and
/// `message` are always present, and every key of `details` (see [`ApiError::with_details`]) is
/// flattened into that same object rather than nested under a `details` key. Calls that pass
/// details must therefore not use `code` or `message` as a key - they would overwrite the two
/// stable fields.
///
/// [`ApiError::internal`] is the exception to "the message is the response": an unexpected
/// failure keeps the fixed `internal_error` code and a fixed summary, and the real error text
/// only goes to the log.
#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub details: Option<Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    /// A failure the caller cannot act on.
    ///
    /// The text is logged, not returned: the mapped errors carry the storage backend's own
    /// message (`RepoError::Backend`/`ServiceError::Internal` wrap `sqlx` text, which names
    /// tables, constraints and sometimes SQL), and an API client - or an agent that copies a
    /// tool result into a task comment - has no use for it. The response keeps the stable
    /// `internal_error` code and a fixed summary so callers can rely on it.
    pub fn internal(error: impl std::fmt::Display) -> Self {
        tracing::error!(error = %error, "internal error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal error",
        )
    }
}

/// Maps a workflow use-case result to its wire contract.
///
/// Workflow writes are only forbidden for *visible* definitions, so a plain
/// `Forbidden` here always means `workflow_forbidden`.
pub fn workflow_error<T>(result: Result<T, ServiceError>) -> Result<T, ApiError> {
    result.map_err(|error| match error {
        ServiceError::Forbidden(message) => {
            ApiError::new(StatusCode::FORBIDDEN, "workflow_forbidden", message)
        }
        ServiceError::Validation(message) => {
            ApiError::new(StatusCode::BAD_REQUEST, "invalid_request", message)
        }
        ServiceError::WorkflowInvalid(validation) => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "workflow_invalid",
            "workflow definition is invalid",
        )
        .with_details(json!({
            "errors": validation.errors,
            "warnings": validation.warnings,
        })),
        ServiceError::WorkflowTooLarge => ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "workflow_too_large",
            error.to_string(),
        ),
        ServiceError::DraftNotFound(_) => {
            ApiError::new(StatusCode::CONFLICT, "draft_not_found", error.to_string())
        }
        ServiceError::DraftConflict {
            expected,
            current,
            current_updated_at,
        } => ApiError::new(
            StatusCode::CONFLICT,
            "draft_conflict",
            format!("draft revision conflict: expected {expected}, current is {current}"),
        )
        .with_details(json!({
            "current_revision": current,
            "current_updated_at": rfc3339(current_updated_at),
        })),
        other => other.into(),
    })
}

fn rfc3339(at: time::OffsetDateTime) -> String {
    at.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

impl From<ServiceError> for ApiError {
    fn from(error: ServiceError) -> Self {
        if let ServiceError::NotFoundNamed {
            kind: "workflow", ..
        } = &error
        {
            return Self::new(
                StatusCode::NOT_FOUND,
                "workflow_not_found",
                error.to_string(),
            );
        }
        match error {
            ServiceError::NotFound { .. } | ServiceError::NotFoundNamed { .. } => {
                Self::new(StatusCode::NOT_FOUND, "not_found", error.to_string())
            }
            ServiceError::Unpublished(_) => Self::new(
                StatusCode::CONFLICT,
                "workflow_unpublished",
                error.to_string(),
            ),
            ServiceError::Forbidden(_) => {
                Self::new(StatusCode::FORBIDDEN, "forbidden", error.to_string())
            }
            ServiceError::Unauthorized(_) => {
                Self::new(StatusCode::UNAUTHORIZED, "unauthorized", error.to_string())
            }
            ServiceError::Validation(_) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
                error.to_string(),
            ),
            ServiceError::Conflict { .. } => {
                Self::new(StatusCode::CONFLICT, "version_conflict", error.to_string())
            }
            ServiceError::InvalidTransition(_) => Self::new(
                StatusCode::CONFLICT,
                "invalid_transition",
                error.to_string(),
            ),
            // A merge that has to be refreshed or resolved before it can succeed answers
            // 409: the agent runtime tells "conflict resolution" from a plain failure by
            // this status, instead of looking for a word in the message.
            ServiceError::MergeConflict(_) => {
                Self::new(StatusCode::CONFLICT, "merge_conflict", error.to_string())
            }
            ServiceError::Repository(RepoError::NotFound) => {
                Self::new(StatusCode::NOT_FOUND, "not_found", error.to_string())
            }
            ServiceError::Repository(RepoError::Conflict { .. }) => {
                Self::new(StatusCode::CONFLICT, "version_conflict", error.to_string())
            }
            ServiceError::Repository(RepoError::Duplicate(_)) => {
                Self::new(StatusCode::CONFLICT, "duplicate", error.to_string())
            }
            ServiceError::Repository(RepoError::Invalid(_)) => {
                Self::new(StatusCode::CONFLICT, "invalid_input", error.to_string())
            }
            other => Self::internal(other),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut error = json!({
            "code": self.code,
            "message": self.message,
        });
        if let Some(details) = self.details
            && let (Some(object), Value::Object(details)) = (error.as_object_mut(), details)
        {
            object.extend(details);
        }
        (self.status, Json(json!({ "error": error }))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_repository_input_is_a_conflict() {
        let error = ApiError::from(ServiceError::Repository(RepoError::Invalid(
            "agent is already assigned to an active task".to_string(),
        )));
        assert_eq!(error.status, StatusCode::CONFLICT);
        assert_eq!(error.code, "invalid_input");
    }
}
