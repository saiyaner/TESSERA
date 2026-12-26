use axum::http::header::{HeaderName, HeaderValue};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use shared_protocol::rest::ApiErrorResponse;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden ({code}): {message}")]
    Forbidden { code: &'static str, message: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("bad request ({code}): {message}")]
    BadRequest { code: &'static str, message: String },

    #[error("conflict ({code}): {message}")]
    Conflict { code: &'static str, message: String },

    #[error("unprocessable entity ({code}): {message}")]
    Unprocessable { code: &'static str, message: String },

    #[error("payload too large ({code}): {message}")]
    PayloadTooLarge { code: &'static str, message: String },

    #[error("gone ({code}): {message}")]
    Gone { code: &'static str, message: String },

    #[error("rate limited: {0}")]
    TooManyRequests(String),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("redis error: {0}")]
    Redis(#[from] redis::RedisError),

    #[error("internal error: {0}")]
    Internal(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ErrorMapping {
    status: StatusCode,
    code: &'static str,
    message: &'static str,
}

/// Maps PostgreSQL SQLSTATE codes and TESSERA trigger error codes to safe,
/// client-facing responses without leaking raw SQL, constraint names, or stacks.
fn classify_sqlstate(code: Option<&str>, message: Option<&str>) -> Option<ErrorMapping> {
    match code {
        Some("23505") => Some(ErrorMapping {
            status: StatusCode::CONFLICT,
            code: "ERR_CONFLICT",
            message: "resource already exists",
        }),
        Some("23503") => Some(ErrorMapping {
            status: StatusCode::BAD_REQUEST,
            code: "ERR_INVALID_REFERENCE",
            message: "referenced resource does not exist",
        }),
        Some("23514") => Some(ErrorMapping {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "ERR_CONSTRAINT_VIOLATION",
            message: "request violates validation constraints",
        }),
        Some("P0001") => Some(classify_trigger_error(message.unwrap_or_default())),
        _ => None,
    }
}

fn classify_trigger_error(message: &str) -> ErrorMapping {
    if message.contains("ERR_BRANCH_RELEASE_LOCKED") {
        ErrorMapping {
            status: StatusCode::CONFLICT,
            code: "ERR_BRANCH_RELEASE_LOCKED",
            message: "branch is release-locked and cannot be modified",
        }
    } else if message.contains("ERR_ASSET_VERSION_IMMUTABLE") {
        ErrorMapping {
            status: StatusCode::CONFLICT,
            code: "ERR_ASSET_VERSION_IMMUTABLE",
            message: "asset version is immutable",
        }
    } else if message.contains("ERR_BRANCH_PARENT_CYCLE") {
        ErrorMapping {
            status: StatusCode::CONFLICT,
            code: "ERR_BRANCH_PARENT_CYCLE",
            message: "branch parent assignment would create a cycle",
        }
    } else if message.contains("ERR_AUDIT_LOG_IMMUTABLE") {
        ErrorMapping {
            status: StatusCode::CONFLICT,
            code: "ERR_AUDIT_LOG_IMMUTABLE",
            message: "audit log is immutable",
        }
    } else if message.contains("ERR_AUDIT_ORG_REQUIRED") {
        ErrorMapping {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "ERR_AUDIT_ORG_REQUIRED",
            message: "organization context is required for audit logs",
        }
    } else {
        ErrorMapping {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            code: "ERR_CONSTRAINT_VIOLATION",
            message: "request violates validation constraints",
        }
    }
}

fn db_error_mapping(err: &sqlx::Error) -> Option<ErrorMapping> {
    match err {
        sqlx::Error::Database(db) => {
            let code = db.code();
            classify_sqlstate(code.as_deref(), Some(db.message()))
        }
        _ => None,
    }
}

impl AppError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthorized(_) => "ERR_UNAUTHORIZED",
            Self::Forbidden { code, .. } => code,
            Self::NotFound(_) => "ERR_NOT_FOUND",
            Self::BadRequest { code, .. } => code,
            Self::Conflict { code, .. } => code,
            Self::Unprocessable { code, .. } => code,
            Self::PayloadTooLarge { code, .. } => code,
            Self::Gone { code, .. } => code,
            Self::TooManyRequests(_) => "ERR_RATE_LIMITED",
            Self::Database(err) => db_error_mapping(err)
                .map(|mapping| mapping.code)
                .unwrap_or("ERR_DATABASE"),
            Self::Redis(_) => "ERR_REDIS",
            Self::Internal(_) => "ERR_INTERNAL",
        }
    }

    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden { .. } => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::BadRequest { .. } => StatusCode::BAD_REQUEST,
            Self::Conflict { .. } => StatusCode::CONFLICT,
            Self::Unprocessable { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::PayloadTooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Gone { .. } => StatusCode::GONE,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Database(err) => db_error_mapping(err)
                .map(|mapping| mapping.status)
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Self::Redis(_) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        // Reuse the request-scoped correlation id bound by telemetry middleware
        // so response bodies, error logs, spans, and `x-request-id` all match.
        let request_id =
            crate::telemetry::current_request_id().unwrap_or_else(Uuid::new_v4);
        let (status, code, message) = match &self {
            Self::Database(err) => match db_error_mapping(err) {
                Some(mapping) => {
                    tracing::debug!(
                        %request_id,
                        code = mapping.code,
                        error = %err,
                        "database constraint violation mapped to client error"
                    );
                    (mapping.status, mapping.code, mapping.message.to_string())
                }
                None => {
                    tracing::error!(%request_id, error = %err, "database error");
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "ERR_DATABASE",
                        "internal server error".to_string(),
                    )
                }
            },
            Self::Redis(err) => {
                tracing::error!(%request_id, error = %err, "redis error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "ERR_REDIS",
                    "internal server error".to_string(),
                )
            }
            Self::Internal(detail) => {
                tracing::error!(%request_id, error = %detail, "internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "ERR_INTERNAL",
                    "internal server error".to_string(),
                )
            }
            other => (other.status_code(), other.code(), other.to_string()),
        };

        let body = ApiErrorResponse {
            code: code.to_string(),
            message,
            request_id: Some(request_id),
        };
        let mut response = (status, Json(body)).into_response();
        if let Ok(value) = HeaderValue::from_str(&request_id.to_string()) {
            response
                .headers_mut()
                .insert(HeaderName::from_static("x-request-id"), value);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlstate_constraint_errors_map_to_safe_client_responses() {
        let unique = classify_sqlstate(Some("23505"), Some("duplicate key value violates unique constraint")).unwrap();
        assert_eq!(unique.status, StatusCode::CONFLICT);
        assert_eq!(unique.code, "ERR_CONFLICT");
        assert_eq!(unique.message, "resource already exists");

        let fk = classify_sqlstate(Some("23503"), Some("fk_scenes_workspace")).unwrap();
        assert_eq!(fk.status, StatusCode::BAD_REQUEST);
        assert_eq!(fk.code, "ERR_INVALID_REFERENCE");

        let check = classify_sqlstate(Some("23514"), Some("chk_scenes_budgets_positive")).unwrap();
        assert_eq!(check.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(check.code, "ERR_CONSTRAINT_VIOLATION");

        assert!(classify_sqlstate(Some("08006"), Some("connection failure")).is_none());
        assert!(classify_sqlstate(None, None).is_none());
    }

    #[test]
    fn p0001_trigger_errors_map_without_leaking_sql_details() {
        let locked = classify_sqlstate(
            Some("P0001"),
            Some("ERR_BRANCH_RELEASE_LOCKED: Write operation UPDATE rejected"),
        )
        .unwrap();
        assert_eq!(locked.status, StatusCode::CONFLICT);
        assert_eq!(locked.code, "ERR_BRANCH_RELEASE_LOCKED");
        assert!(!locked.message.contains("UPDATE"));

        let immutable = classify_sqlstate(
            Some("P0001"),
            Some("ERR_ASSET_VERSION_IMMUTABLE: DELETE forbidden (id=1)"),
        )
        .unwrap();
        assert_eq!(immutable.status, StatusCode::CONFLICT);
        assert_eq!(immutable.code, "ERR_ASSET_VERSION_IMMUTABLE");

        let unknown = classify_sqlstate(Some("P0001"), Some("raw plpgsql failure detail")).unwrap();
        assert_eq!(unknown.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(unknown.code, "ERR_CONSTRAINT_VIOLATION");
        assert!(!unknown.message.contains("plpgsql"));
    }

    #[tokio::test]
    async fn internal_errors_return_generic_message_without_leaking_detail() {
        let response = AppError::Internal("SENSITIVE_SQL_STACK".to_string()).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let header_request_id = response
            .headers()
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .expect("x-request-id header on error response")
            .to_string();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(!body.contains("SENSITIVE_SQL_STACK"));
        assert!(body.contains("internal server error"));
        assert!(body.contains("ERR_INTERNAL"));
        assert!(body.contains(&header_request_id));
    }
}
