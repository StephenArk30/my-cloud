use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("bad request: {0}")]
    BadRequest(String),
    #[error("unauthorized: {0}")]
    Unauthorized(&'static str),
    #[error("forbidden: {0}")]
    Forbidden(&'static str),
    #[error("not found: {0}")]
    NotFound(&'static str),
    #[error("gone: {0}")]
    Gone(&'static str),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("payload too large")]
    PayloadTooLarge,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Join(#[from] tokio::task::JoinError),
    #[error(transparent)]
    Header(#[from] axum::http::header::InvalidHeaderValue),
    #[error("password hash error: {0}")]
    Password(String),
    #[error(transparent)]
    Migrate(#[from] sqlx::migrate::MigrateError),
    #[error("invalid multipart upload: {0}")]
    Multipart(String),
    #[error("internal error: {0}")]
    Internal(String),
}

#[derive(Debug, Serialize)]
struct ErrorBody {
    error: ErrorDetail,
}

#[derive(Debug, Serialize)]
struct ErrorDetail {
    code: &'static str,
    message: String,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message, expose) = match &self {
            Self::Unauthorized(message) => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                (*message).to_owned(),
                true,
            ),
            Self::Forbidden(message) => (
                StatusCode::FORBIDDEN,
                "forbidden",
                (*message).to_owned(),
                true,
            ),
            Self::NotFound(message) => (
                StatusCode::NOT_FOUND,
                "not_found",
                (*message).to_owned(),
                true,
            ),
            Self::Gone(message) => (
                StatusCode::GONE,
                "upload_expired",
                (*message).to_owned(),
                true,
            ),
            Self::Conflict(message) => (StatusCode::CONFLICT, "conflict", message.clone(), true),
            Self::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                self.to_string(),
                true,
            ),
            Self::BadRequest(message) | Self::Multipart(message) => (
                StatusCode::BAD_REQUEST,
                "bad_request",
                message.clone(),
                true,
            ),
            Self::Config(_)
            | Self::Internal(_)
            | Self::Database(_)
            | Self::Io(_)
            | Self::Http(_)
            | Self::Json(_)
            | Self::Join(_)
            | Self::Header(_)
            | Self::Password(_)
            | Self::Migrate(_) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "internal server error".to_owned(),
                false,
            ),
        };
        if !expose {
            tracing::error!(error = %self, "request failed");
        }
        (
            status,
            Json(ErrorBody {
                error: ErrorDetail { code, message },
            }),
        )
            .into_response()
    }
}
