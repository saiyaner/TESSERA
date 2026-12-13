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
            Self::Database(_) => "ERR_DATABASE",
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
            Self::Database(_) | Self::Redis(_) | Self::Internal(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let body = ApiErrorResponse {
            code: self.code().to_string(),
            message: self.to_string(),
            request_id: Some(Uuid::new_v4()),
        };
        (status, Json(body)).into_response()
    }
}
