//! Structured HTTP error mapping for `whiter-api`.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use whiter_audit::AuditError;
use whiter_core::CoreError;

const INTERNAL_ERROR_MESSAGE: &str = "internal server error";

#[derive(Debug)]
pub enum ApiError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    QuotaExceeded(String),
    Unsupported(String),
    /// The cluster or another host does not answer.
    Unavailable(String),
    JitApprovalRequired(String),
    TooManyRequests {
        retry_after_secs: u64,
    },
    /// The message is logged on the server and never sent to the client.
    Internal(String),
}

/// Response extension handing the detail of an internal error to the request middleware, which
/// logs it together with the request id.
#[derive(Debug, Clone)]
pub(crate) struct InternalErrorDetail(pub(crate) String);

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    error: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<&'a str>,
}

impl ApiError {
    fn status_and_code(&self) -> (StatusCode, &'static str, &str) {
        match self {
            Self::BadRequest(msg) => (StatusCode::BAD_REQUEST, "bad_request", msg),
            Self::Unauthorized(msg) => (StatusCode::UNAUTHORIZED, "unauthorized", msg),
            Self::Forbidden(msg) => (StatusCode::FORBIDDEN, "forbidden", msg),
            Self::NotFound(msg) => (StatusCode::NOT_FOUND, "not_found", msg),
            Self::Conflict(msg) => (StatusCode::CONFLICT, "conflict", msg),
            Self::QuotaExceeded(msg) => (StatusCode::UNPROCESSABLE_ENTITY, "quota_exceeded", msg),
            Self::Unsupported(msg) => (StatusCode::NOT_IMPLEMENTED, "not_supported", msg),
            Self::Unavailable(msg) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable", msg),
            Self::JitApprovalRequired(msg) => (
                StatusCode::PRECONDITION_REQUIRED,
                "jit_approval_required",
                msg,
            ),
            Self::TooManyRequests { .. } => (
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_requests",
                "too many attempts, retry later",
            ),
            Self::Internal(msg) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error", msg),
        }
    }
}

impl ApiError {
    /// Understands the answer of another host.
    pub(crate) fn from_answer(status: StatusCode, message: String) -> Self {
        match status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => Self::BadRequest(message),
            StatusCode::UNAUTHORIZED => Self::Unauthorized(message),
            StatusCode::FORBIDDEN => Self::Forbidden(message),
            StatusCode::NOT_FOUND => Self::NotFound(message),
            StatusCode::CONFLICT => Self::Conflict(message),
            StatusCode::NOT_IMPLEMENTED => Self::Unsupported(message),
            StatusCode::PRECONDITION_REQUIRED => Self::JitApprovalRequired(message),
            StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS => {
                Self::Unavailable(message)
            }
            _ => Self::Internal(message),
        }
    }

    /// The message as a client may see it.
    pub(crate) fn public_message(&self) -> &str {
        match self {
            Self::Internal(_) => INTERNAL_ERROR_MESSAGE,
            other => other.status_and_code().2,
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (_, code, message) = self.status_and_code();
        write!(f, "{code}: {message}")
    }
}

impl std::error::Error for ApiError {}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if let Self::Internal(detail) = self {
            let mut response = internal_error_response(None);
            response
                .extensions_mut()
                .insert(InternalErrorDetail(detail));
            return response;
        }
        let (status, code, message) = self.status_and_code();
        let body = Json(ErrorBody {
            code,
            error: message,
            request_id: None,
        });
        let mut response = (status, body).into_response();
        if let Self::TooManyRequests { retry_after_secs } = self {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(retry_after_secs));
        }
        response
    }
}

/// Generic 500 body that only identifies the request, so operators can find the logged detail.
pub(crate) fn internal_error_response(request_id: Option<&str>) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ErrorBody {
            code: "internal_error",
            error: INTERNAL_ERROR_MESSAGE,
            request_id,
        }),
    )
        .into_response()
}

impl From<CoreError> for ApiError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Validation(msg) => Self::BadRequest(msg),
            CoreError::QuotaExceeded {
                project_id,
                resource,
            } => Self::QuotaExceeded(format!(
                "quota exceeded for project {project_id}: {resource}"
            )),
            CoreError::Unauthorized(msg) => Self::Unauthorized(msg),
            CoreError::Forbidden(msg) => Self::Forbidden(msg),
            CoreError::JitApprovalRequired(msg) => Self::JitApprovalRequired(msg),
            CoreError::NotFound(msg) => Self::NotFound(msg),
            CoreError::Conflict(msg) => Self::Conflict(msg),
            CoreError::Unsupported(msg) => Self::Unsupported(msg),
            CoreError::Unavailable(msg) => Self::Unavailable(msg),
            CoreError::Storage(msg) | CoreError::Crypto(msg) | CoreError::Hypervisor(msg) => {
                Self::Internal(msg)
            }
        }
    }
}

impl From<AuditError> for ApiError {
    fn from(err: AuditError) -> Self {
        Self::Internal(err.to_string())
    }
}
