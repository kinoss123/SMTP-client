//! Route-level tests for the submission API and the rendered pages.
//!
//! Each test builds a real router backed by an in-memory SQLite queue, so the full
//! path is exercised: policy -> composer -> queue store -> handler response.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use common::{AppConfig, AuthMethod, SmtpConfig, TimeoutConfig, TlsMode, WorkerConfig};
use composer::Rfc5322Composer;
use queue_store::SqliteQueueStore;
use serde_json::{json, Value};
use tower::ServiceExt;
use web_server::policy::SubmissionPolicy;
use web_server::{build_router, AppState};

const ACCOUNT: &str = "me@example.com";
const HOST: &str = "smtp.example.com";

fn test_config() -> AppConfig {
    AppConfig {
        database_url: "sqlite::memory:".to_string(),
        web_bind_addr: "127.0.0.1:0".to_string(),
        smtp: SmtpConfig {
            host: HOST.to_string(),
            port: 587,
            tls_mode: TlsMode::StartTls,
            client_domain: "test.local".to_string(),
            auth_method: AuthMethod::Plain,
            username: ACCOUNT.to_string(),
            password: "secret".to_string(),
            oauth2_token: None,
            timeouts: TimeoutConfig::default(),
        },
        worker: WorkerConfig {
            worker_id: "test-worker".to_string(),
            poll_interval: Duration::from_millis(100),
            lease_duration: Duration::from_secs(30),
            rate_limit_per_min: 30,
            max_retry_attempts: 5,
            backoff_base_secs: 10,
            backoff_max_secs: 300,
            backoff_jitter_secs: 5,
        },
    }
}

async fn test_app() -> Router {
    // Optional Basic auth is read from the process environment when the router is
    // built; remove it so the suite is deterministic.
    let _ = std::env::remove_var("WEB_AUTH_TOKEN");

    let store = SqliteQueueStore::connect("sqlite::memory:")
        .await
        .expect("in-memory queue");
    let config = test_config();
    let policy = SubmissionPolicy::new(
        config.smtp.host.clone(),
        config.smtp.port,
        config.smtp.tls_mode,
        config.smtp.username.clone(),
    );

    build_router(AppState {
        store: Arc::new(store),
        composer: Rfc5322Composer::new(),
        config,
        policy,
        retry_lock: Arc::new(tokio::sync::Mutex::new(())),
    })
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = app.clone().oneshot(request).await.expect("router response");
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("response body")
        .to_vec();
    (status, headers, body)
}

fn get(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .body(Body::empty())
        .expect("request")
}

fn post_json(uri: &str, payload: &Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(serde_json::to_vec(payload).expect("json")))
        .expect("request")
}

fn header_str(headers: &HeaderMap, name: axum::http::HeaderName) -> String {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

fn body_text(body: &[u8]) -> String {
    String::from_utf8(body.to_vec()).expect("utf-8 body")
}

fn submission() -> Value {
    json!({
        "from": ACCOUNT,
        "to": ["you@example.com"],
        "cc": [],
        "bcc": ["hidden@example.com"],
        "subject": "Báo cáo đồ án",
        "text_body": "hello from the test suite",
    })
}

async fn enqueue(app: &Router, payload: &Value) -> Value {
    let (status, _, body) = send(app, post_json("/api/emails", payload)).await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "unexpected response: {}",
        body_text(&body)
    );
    serde_json::from_slice(&body).expect("202 json")
}

#[tokio::test]
async fn valid_submission_is_queued_and_readable() {
    let app = test_app().await;
    let accepted = enqueue(&app, &submission()).await;

    assert_eq!(accepted["status"], "ACCEPTED");
    assert_eq!(accepted["target"], json!(format!("{HOST}:587")));
    assert_eq!(accepted["tls_mode"], "STARTTLS");
    let job_id = accepted["job_id"].as_str().expect("job id").to_string();

    let (status, _, body) = send(&app, get(&format!("/api/jobs/{job_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    let job: Value = serde_json::from_slice(&body).expect("job json");

    assert_eq!(job["status"], "QUEUED");
    assert_eq!(job["subject"], "Báo cáo đồ án");
    assert_eq!(job["sender_address"], ACCOUNT);
    assert_eq!(job["attempt_count"].as_i64(), Some(0));
    assert_eq!(job["recipients"].as_array().unwrap().len(), 2);

    let raw = job["raw_payload"].as_str().expect("mime payload");
    assert!(raw.contains("To: <you@example.com>"), "{raw}");
    assert!(!raw.contains("Bcc:"), "Bcc must not appear in headers");
    assert!(raw.contains("Subject:"), "{raw}");
}

#[tokio::test]
async fn foreign_target_host_is_rejected() {
    let app = test_app().await;
    let mut payload = submission();
    payload["target_host"] = json!("attacker.example");
    payload["target_port"] = json!(25);
    payload["tls_mode"] = json!("PLAIN");

    let (status, headers, body) = send(&app, post_json("/api/emails", &payload)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        header_str(&headers, header::CONTENT_TYPE),
        "application/json"
    );
    let error: Value = serde_json::from_slice(&body).expect("error json");
    assert!(
        error["error"].as_str().unwrap().contains("not allowed"),
        "{error}"
    );
}

#[tokio::test]
async fn plaintext_tls_to_a_remote_host_is_rejected() {
    let app = test_app().await;
    let mut payload = submission();
    payload["tls_mode"] = json!("PLAIN");

    let (status, _, body) = send(&app, post_json("/api/emails", &payload)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body_text(&body).contains("PLAIN"), "{}", body_text(&body));
}

#[tokio::test]
async fn sender_must_match_the_configured_account() {
    let app = test_app().await;
    let mut payload = submission();
    payload["from"] = json!("someone-else@example.com");

    let (status, _, body) = send(&app, post_json("/api/emails", &payload)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body_text(&body).contains("does not match"),
        "{}",
        body_text(&body)
    );
}

#[tokio::test]
async fn more_than_one_hundred_recipients_are_rejected() {
    let app = test_app().await;
    let recipients = vec!["you@example.com"; 101];
    let mut payload = submission();
    payload["to"] = json!(recipients);

    let (status, _, body) = send(&app, post_json("/api/emails", &payload)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body_text(&body).contains("too many recipients"),
        "{}",
        body_text(&body)
    );
}

#[tokio::test]
async fn retry_accepts_only_dead_letters() {
    let app = test_app().await;
    let accepted = enqueue(&app, &submission()).await;
    let job_id = accepted["job_id"].as_str().unwrap();

    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/jobs/{job_id}/retry"))
        .body(Body::empty())
        .unwrap();
    let (status, _, body) = send(&app, request).await;

    assert_eq!(status, StatusCode::CONFLICT);
    let error: Value = serde_json::from_slice(&body).expect("error json");
    assert_eq!(error["status"], "QUEUED");
    assert!(error["error"].as_str().unwrap().contains("DEAD_LETTER"));
}

#[tokio::test]
async fn unknown_jobs_and_transcripts_return_404() {
    let app = test_app().await;

    let (status, _, _) = send(&app, get("/api/jobs/does-not-exist")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _, _) = send(&app, get("/api/jobs/does-not-exist/transcript")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn known_job_has_an_empty_transcript_before_delivery() {
    let app = test_app().await;
    let accepted = enqueue(&app, &submission()).await;
    let job_id = accepted["job_id"].as_str().unwrap();

    let (status, _, body) = send(&app, get(&format!("/api/jobs/{job_id}/transcript"))).await;
    assert_eq!(status, StatusCode::OK);
    let transcript: Value = serde_json::from_slice(&body).expect("transcript json");
    assert_eq!(transcript, json!([]));
}

#[tokio::test]
async fn jobs_list_returns_summaries_without_the_payload() {
    let app = test_app().await;
    enqueue(&app, &submission()).await;

    let (status, _, body) = send(&app, get("/api/jobs")).await;
    assert_eq!(status, StatusCode::OK);
    let text = body_text(&body);
    assert!(!text.contains("raw_payload"), "list must not leak payloads");

    let jobs: Vec<Value> = serde_json::from_str(&text).expect("summary list");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["status"], "QUEUED");
    assert_eq!(jobs[0]["recipient_count"].as_i64(), Some(2));
    assert_eq!(jobs[0]["target_host"], HOST);
}

#[tokio::test]
async fn dashboard_renders_values_not_template_tags() {
    let app = test_app().await;
    let mut payload = submission();
    payload["subject"] = json!("Hello from the test suite");
    enqueue(&app, &payload).await;

    let (status, headers, body) = send(&app, get("/")).await;
    assert_eq!(status, StatusCode::OK);
    assert!(header_str(&headers, header::CONTENT_TYPE).starts_with("text/html"));
    let html = body_text(&body);

    assert!(html.contains("Total jobs"), "dashboard chrome missing");
    assert!(html.contains("Hello from the test suite"));
    assert!(html.contains("QUEUED"));
    assert!(!html.contains("{{"), "template values were not rendered");
    assert!(!html.contains("{%"), "template blocks were not rendered");
}

#[tokio::test]
async fn dashboard_escapes_html_in_the_subject() {
    let app = test_app().await;
    let mut payload = submission();
    payload["subject"] = json!("<script>alert('x')</script>");
    enqueue(&app, &payload).await;

    let (_, _, body) = send(&app, get("/")).await;
    let html = body_text(&body);
    assert!(!html.contains("<script>alert("), "subject was not escaped");
    assert!(
        html.contains("&lt;script&gt;alert("),
        "escaped subject missing"
    );
}

#[tokio::test]
async fn multipart_submission_with_attachment_is_queued() {
    let app = test_app().await;
    let boundary = "smtp-client-test-boundary";
    let fields = [
        ("from", ACCOUNT),
        ("to", "you@example.com"),
        ("subject", "with attachment"),
        ("text_body", "hello"),
        ("target_host", "127.0.0.1"),
        ("target_port", "2525"),
        ("tls_mode", "PLAIN"),
    ];

    let mut multipart = String::new();
    for (name, value) in fields {
        multipart.push_str(&format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        ));
    }
    multipart.push_str(&format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"notes.txt\"\r\nContent-Type: text/plain\r\n\r\nhello\r\n"
    ));
    multipart.push_str(&format!("--{boundary}--\r\n"));

    let request = Request::builder()
        .method("POST")
        .uri("/api/emails/form")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart))
        .unwrap();
    let (status, headers, body) = send(&app, request).await;

    assert_eq!(status, StatusCode::SEE_OTHER, "{}", body_text(&body));
    let location = header_str(&headers, header::LOCATION);
    let job_id = location
        .strip_prefix("/jobs/")
        .unwrap_or_else(|| panic!("unexpected redirect target: {location}"));
    assert!(!job_id.is_empty(), "{location}");

    // The redirect points at the HTML inspector; the composed message is exposed by
    // the JSON API, so fetch that with the id taken from the redirect.
    let (status, _, body) = send(&app, get(&format!("/api/jobs/{job_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    let job: Value = serde_json::from_slice(&body).expect("job json");
    assert_eq!(job["target_host"], "127.0.0.1");
    assert_eq!(job["tls_mode"], "PLAIN");
    let raw = job["raw_payload"].as_str().unwrap();
    assert!(raw.contains("notes.txt"), "{raw}");
    assert!(
        raw.contains("aGVsbG8="),
        "attachment was not base64 encoded"
    );
}

#[tokio::test]
async fn multipart_errors_are_plain_text_utf8() {
    let app = test_app().await;
    let boundary = "error-boundary";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"from\"\r\n\r\n{ACCOUNT}\r\n--{boundary}--\r\n"
    );
    let request = Request::builder()
        .method("POST")
        .uri("/api/emails/form")
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart))
        .unwrap();

    let (status, headers, body) = send(&app, request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        header_str(&headers, header::CONTENT_TYPE),
        "text/plain; charset=utf-8"
    );
    assert!(body_text(&body).contains("recipient"));
}

#[tokio::test]
async fn malformed_json_is_a_client_error() {
    let app = test_app().await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/emails")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{ \"from\": "))
        .unwrap();

    let (status, _, _) = send(&app, request).await;
    assert!(
        status.is_client_error(),
        "expected 4xx for malformed json, got {status}"
    );
}

#[tokio::test]
async fn inspector_renders_a_queued_job() {
    let app = test_app().await;
    let accepted = enqueue(&app, &submission()).await;
    let job_id = accepted["job_id"].as_str().unwrap();

    let (status, headers, body) = send(&app, get(&format!("/jobs/{job_id}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert!(header_str(&headers, header::CONTENT_TYPE).starts_with("text/html"));
    let html = body_text(&body);
    assert!(
        html.contains("Delivery attempts"),
        "inspector chrome missing"
    );
    assert!(html.contains("SMTP transcript"));
    assert!(html.contains("you@example.com"));
    assert!(!html.contains("{{"), "template values were not rendered");
    assert!(!html.contains("{%"), "template blocks were not rendered");

    let (status, _, _) = send(&app, get("/jobs/does-not-exist")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn serves_the_stylesheet() {
    let app = test_app().await;
    let (status, headers, body) = send(&app, get("/static/style.css")).await;

    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_str(&headers, header::CONTENT_TYPE),
        "text/css; charset=utf-8"
    );
    let css = body_text(&body);
    assert!(
        css.contains("--unslop-color-accent"),
        "stylesheet not embedded"
    );
    assert!(css.contains("@media (prefers-reduced-motion: reduce)"));
}

#[tokio::test]
async fn metrics_track_queued_jobs() {
    let app = test_app().await;
    enqueue(&app, &submission()).await;

    let (status, _, body) = send(&app, get("/api/metrics")).await;
    assert_eq!(status, StatusCode::OK);
    let metrics: Value = serde_json::from_slice(&body).expect("metrics json");

    assert_eq!(metrics["total"].as_i64(), Some(1));
    assert_eq!(metrics["queued"].as_i64(), Some(1));
    assert_eq!(metrics["delivered"].as_i64(), Some(0));
    assert_eq!(metrics["dead_letter"].as_i64(), Some(0));
}
