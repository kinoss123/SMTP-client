pub mod policy;
pub mod routes;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::Engine as _;
use common::{AppConfig, QueueStore};
use composer::Rfc5322Composer;
use tower_http::trace::TraceLayer;

use crate::policy::SubmissionPolicy;

/// Upload cap for the multipart form (Gmail's attachment limit).
pub const MAX_UPLOAD_BYTES: usize = 25 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub store: Arc<dyn QueueStore>,
    pub composer: Rfc5322Composer,
    pub config: AppConfig,
    pub policy: SubmissionPolicy,
    /// Serialises `GET status -> manual_retry` in `retry_job`, so two concurrent
    /// retry requests cannot both observe `DEAD_LETTER` and requeue the job twice.
    pub retry_lock: Arc<tokio::sync::Mutex<()>>,
}

pub fn build_router(state: AppState) -> Router {
    let request_timeout = Duration::from_secs(env_u64("WEB_REQUEST_TIMEOUT_SECS", 60));
    let expected_auth = auth_credential_from_env();

    Router::new()
        // Rust Askama HTML Pages
        .route("/", get(routes::pages::dashboard))
        .route("/jobs/:id", get(routes::pages::job_detail))
        .route("/static/style.css", get(routes::pages::stylesheet))
        // REST API Endpoints
        .route("/api/emails", post(routes::api::submit_email_json))
        .route(
            "/api/emails/form",
            post(routes::api::submit_email_multipart),
        )
        .route("/api/jobs", get(routes::api::list_jobs))
        .route("/api/jobs/:id", get(routes::api::get_job))
        .route("/api/jobs/:id/transcript", get(routes::api::get_transcript))
        .route("/api/jobs/:id/retry", post(routes::api::retry_job))
        .route("/api/metrics", get(routes::api::get_metrics))
        // Allow up to 25 MiB multipart uploads (matching Gmail attachment limit) instead of Axum's 2 MiB default
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        // Reject state-changing requests that a browser labelled as cross-origin.
        .layer(middleware::from_fn(same_origin_only))
        // Bound the time a single request (including a slow body upload) may take.
        .layer(middleware::from_fn(
            move |req: Request, next: Next| async move {
                match tokio::time::timeout(request_timeout, next.run(req)).await {
                    Ok(response) => response,
                    Err(_) => text_response(
                        StatusCode::REQUEST_TIMEOUT,
                        "Request timed out while reading or processing the request",
                    ),
                }
            },
        ))
        // Optional HTTP Basic auth (`WEB_AUTH_TOKEN`), outermost so unauthorized
        // requests are cheap. Browsers prompt once and then reuse the credentials for
        // the HTML form and the fetch calls, so no page needs to change.
        .layer(middleware::from_fn(move |req: Request, next: Next| {
            let expected_auth = expected_auth.clone();
            async move {
                let Some(expected) = expected_auth else {
                    return next.run(req).await;
                };
                if req.uri().path() == "/static/style.css" {
                    return next.run(req).await;
                }
                let provided = req
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok());
                if provided == Some(expected.as_str()) {
                    next.run(req).await
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        [
                            (header::WWW_AUTHENTICATE, "Basic realm=\"smtp-web\""),
                            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                        ],
                        "Authentication required",
                    )
                        .into_response()
                }
            }
        }))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Rejects `POST`/`PUT`/`PATCH`/`DELETE` requests whose `Origin` header names a
/// different host. Browsers send `Origin` on cross-origin (and same-origin POST)
/// requests; `curl` and other non-browser clients send none and are unaffected.
///
/// This closes the CSRF hole created by accepting `multipart/form-data` posts
/// (a CORS "simple request" that never gets preflighted).
async fn same_origin_only(req: Request, next: Next) -> Response {
    let method = req.method();
    let is_state_changing = *method == Method::POST
        || *method == Method::PUT
        || *method == Method::PATCH
        || *method == Method::DELETE;

    if is_state_changing {
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);

        if let Some(origin) = origin {
            let host = req
                .headers()
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
                .unwrap_or_default();

            let allowed = !host.is_empty()
                && (origin == format!("http://{host}") || origin == format!("https://{host}"));

            if !allowed {
                return text_response(StatusCode::FORBIDDEN, "Cross-origin request rejected");
            }
        }
    }

    next.run(req).await
}

pub fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

/// Plain-text response with an explicit UTF-8 charset, so error messages that quote
/// user input (subjects, addresses) are never decoded with a legacy charset.
pub(crate) fn text_response(status: StatusCode, body: impl Into<String>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        body.into(),
    )
        .into_response()
}

pub fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(default)
}

/// Reads `WEB_AUTH_TOKEN` / `WEB_AUTH_USER` and returns the `Authorization` header
/// value every request must present. `None` means "no authentication configured".
fn auth_credential_from_env() -> Option<String> {
    let token = std::env::var("WEB_AUTH_TOKEN").ok()?.trim().to_string();
    if token.is_empty() {
        return None;
    }
    let user = std::env::var("WEB_AUTH_USER")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "admin".to_string());
    Some(basic_auth_header_for(&user, &token))
}

fn basic_auth_header_for(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_auth_header_is_standard_base64() {
        assert_eq!(
            basic_auth_header_for("admin", "secret"),
            "Basic YWRtaW46c2VjcmV0"
        );
    }

    #[test]
    fn env_flags_accept_common_spellings() {
        // Not touching the process environment in tests: only the parsing helper is
        // exercised, through a temporary variable with a unique name.
        std::env::set_var("WEB_TEST_FLAG_UNIQUE", "YES");
        assert!(env_flag("WEB_TEST_FLAG_UNIQUE"));
        std::env::set_var("WEB_TEST_FLAG_UNIQUE", "off");
        assert!(!env_flag("WEB_TEST_FLAG_UNIQUE"));
        std::env::remove_var("WEB_TEST_FLAG_UNIQUE");
    }

    #[test]
    fn env_u64_falls_back_on_invalid_or_zero() {
        std::env::set_var("WEB_TEST_U64_UNIQUE", "0");
        assert_eq!(env_u64("WEB_TEST_U64_UNIQUE", 7), 7);
        std::env::set_var("WEB_TEST_U64_UNIQUE", "42");
        assert_eq!(env_u64("WEB_TEST_U64_UNIQUE", 7), 42);
        std::env::remove_var("WEB_TEST_U64_UNIQUE");
    }
}
