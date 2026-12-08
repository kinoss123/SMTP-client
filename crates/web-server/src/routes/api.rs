use axum::extract::multipart::Field;
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use common::{Attachment, EmailRequest, JobStatus, MailJob, MessageComposer, QueueError, TlsMode};
use serde::Serialize;
use serde_json::json;

use crate::policy::{MAX_MESSAGE_BYTES, MAX_RECIPIENTS};
use crate::AppState;

type WebError = (StatusCode, String);

fn bad_request(message: impl Into<String>) -> WebError {
    (StatusCode::BAD_REQUEST, message.into())
}

fn internal_error(error: impl std::fmt::Display) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": error.to_string() })),
    )
        .into_response()
}

fn queue_error(error: QueueError) -> Response {
    match error {
        QueueError::NotFound(id) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("job not found: {id}") })),
        )
            .into_response(),
        other => internal_error(other),
    }
}

/// `POST /api/emails` — JSON email submission -> `202 Accepted`.
pub async fn submit_email_json(
    State(state): State<AppState>,
    Json(req): Json<EmailRequest>,
) -> Response {
    match enqueue_request(&state, req).await {
        Ok(job) => (
            StatusCode::ACCEPTED,
            Json(json!({
                "status": "ACCEPTED",
                "job_id": job.job_id,
                "message_id": job.message_id,
                "target": format!("{}:{}", job.target_host, job.target_port),
                "tls_mode": job.tls_mode.as_str()
            })),
        )
            .into_response(),
        Err((status, message)) => (status, Json(json!({ "error": message }))).into_response(),
    }
}

/// `POST /api/emails/form` — Multipart Web UI form submission (with optional file attachments).
pub async fn submit_email_multipart(
    State(state): State<AppState>,
    multipart: Multipart,
) -> Response {
    match collect_multipart(&state, multipart).await {
        Ok(job) => Redirect::to(&format!("/jobs/{}", job.job_id)).into_response(),
        Err((status, message)) => crate::text_response(status, message),
    }
}

/// Validates, composes, size-checks and enqueues one submission.
async fn enqueue_request(state: &AppState, mut req: EmailRequest) -> Result<MailJob, WebError> {
    // Normalise both entry points: the multipart parser already does this, the JSON
    // API may receive `Name <addr>` forms straight from a client.
    req.from = normalize_address(&req.from);
    req.to = normalize_addresses(&req.to);
    req.cc = normalize_addresses(&req.cc);
    req.bcc = normalize_addresses(&req.bcc);

    let recipient_count = req.to.len() + req.cc.len() + req.bcc.len();
    if recipient_count == 0 {
        return Err(bad_request(
            "At least one recipient (to, cc or bcc) is required",
        ));
    }
    if recipient_count > MAX_RECIPIENTS {
        return Err(bad_request(format!(
            "too many recipients ({recipient_count}); the server limit is {MAX_RECIPIENTS} per message"
        )));
    }

    if req.from.is_empty() {
        return Err(bad_request(
            "a From address is required (set SMTP_USERNAME or fill the From field)",
        ));
    }
    state.policy.check_sender(&req.from).map_err(bad_request)?;

    // Resolve and validate the target before composing: a disallowed target must
    // fail fast instead of after buffering/encoding a multi-megabyte payload.
    let target = state
        .policy
        .resolve_target(req.target_host.as_deref(), req.target_port, req.tls_mode)
        .map_err(bad_request)?;

    let composed = state
        .composer
        .compose(&req)
        .map_err(|e| bad_request(format!("Validation error: {e}")))?;

    if composed.raw_payload.len() > MAX_MESSAGE_BYTES {
        return Err(bad_request(format!(
            "composed message is {} bytes; the limit is {} MB (Base64-encoded attachments are ~33% larger than the uploaded file)",
            composed.raw_payload.len(),
            MAX_MESSAGE_BYTES / 1_000_000
        )));
    }

    state
        .store
        .enqueue(
            &composed,
            &target.host,
            target.port,
            target.tls_mode,
            state.config.worker.max_retry_attempts,
        )
        .await
        .map_err(|e| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Queue error: {e}"),
            )
        })
}

async fn collect_multipart(
    state: &AppState,
    mut multipart: Multipart,
) -> Result<MailJob, WebError> {
    let mut from = state.config.smtp.username.clone();
    let mut to_raw = String::new();
    let mut cc_raw = String::new();
    let mut bcc_raw = String::new();
    let mut subject = String::new();
    let mut text_body = String::new();
    let mut html_body = String::new();
    let mut target_host = String::new();
    let mut target_port: Option<u16> = None;
    let mut tls_mode: Option<TlsMode> = None;
    let mut attachments = Vec::new();

    loop {
        let field = match multipart.next_field().await {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => {
                return Err((
                    error.status(),
                    format!(
                        "Upload / multipart error: {error} (max upload size is {} MiB)",
                        crate::MAX_UPLOAD_BYTES / (1024 * 1024)
                    ),
                ));
            }
        };
        let name = field.name().unwrap_or_default().to_string();

        match name.as_str() {
            "from" => from = field_text(field, "from").await?,
            "to" => to_raw = field_text(field, "to").await?,
            "cc" => cc_raw = field_text(field, "cc").await?,
            "bcc" => bcc_raw = field_text(field, "bcc").await?,
            "subject" => subject = field_text(field, "subject").await?,
            "text_body" => text_body = field_text(field, "text_body").await?,
            "html_body" => html_body = field_text(field, "html_body").await?,
            "target_host" => target_host = field_text(field, "target_host").await?,
            "target_port" => {
                let raw = field_text(field, "target_port").await?;
                let raw = raw.trim();
                if !raw.is_empty() {
                    target_port = Some(raw.parse::<u16>().map_err(|_| {
                        bad_request(format!("invalid port '{raw}': expected a number 1-65535"))
                    })?);
                }
            }
            "tls_mode" => {
                let raw = field_text(field, "tls_mode").await?;
                tls_mode = parse_tls_mode(&raw)?;
            }
            "attachment" => {
                let filename = field.file_name().unwrap_or_default().to_string();
                let content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let bytes = field.bytes().await.map_err(|error| {
                    (
                        error.status(),
                        format!("Failed to read attachment '{filename}': {error}"),
                    )
                })?;
                if !filename.is_empty() && !bytes.is_empty() {
                    attachments.push(Attachment {
                        filename,
                        content_type,
                        data: bytes.to_vec(),
                    });
                }
            }
            // Unknown fields are ignored on purpose: the browser form and API
            // clients may send extra metadata (e.g. CSRF-style hidden inputs).
            _ => {}
        }
    }

    let req = EmailRequest {
        from,
        to: split_addresses(&to_raw),
        cc: split_addresses(&cc_raw),
        bcc: split_addresses(&bcc_raw),
        subject,
        text_body,
        html_body: if html_body.trim().is_empty() {
            None
        } else {
            Some(html_body)
        },
        attachments,
        target_host: if target_host.trim().is_empty() {
            None
        } else {
            Some(target_host)
        },
        target_port,
        tls_mode,
    };

    enqueue_request(state, req).await
}

async fn field_text(field: Field<'_>, name: &str) -> Result<String, WebError> {
    field.text().await.map_err(|error| {
        (
            error.status(),
            format!("Failed to read form field '{name}': {error}"),
        )
    })
}

fn parse_tls_mode(raw: &str) -> Result<Option<TlsMode>, WebError> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    match value.to_ascii_uppercase().as_str() {
        "STARTTLS" | "587" => Ok(Some(TlsMode::StartTls)),
        "IMPLICIT_TLS" | "SSL" | "SMTPS" | "465" => Ok(Some(TlsMode::ImplicitTls)),
        "PLAIN" | "NONE" => Ok(Some(TlsMode::Plain)),
        _ => Err(bad_request(format!(
            "unknown TLS mode '{value}': expected STARTTLS, IMPLICIT_TLS or PLAIN"
        ))),
    }
}

/// One row of `GET /api/jobs`. Deliberately excludes `raw_payload`: returning the
/// full MIME body of 50 jobs can produce multi-hundred-megabyte responses.
#[derive(Debug, Clone, Serialize)]
pub struct JobSummary {
    pub job_id: String,
    pub message_id: String,
    pub sender_address: String,
    pub subject: String,
    pub target_host: String,
    pub target_port: u16,
    pub tls_mode: &'static str,
    pub status: &'static str,
    pub attempt_count: i64,
    pub max_attempts: i64,
    pub last_error: Option<String>,
    pub recipient_count: usize,
    pub created_at: String,
    pub updated_at: String,
}

impl From<&MailJob> for JobSummary {
    fn from(job: &MailJob) -> Self {
        Self {
            job_id: job.job_id.clone(),
            message_id: job.message_id.clone(),
            sender_address: job.sender_address.clone(),
            subject: job.subject.clone(),
            target_host: job.target_host.clone(),
            target_port: job.target_port,
            tls_mode: job.tls_mode.as_str(),
            status: job.status.as_str(),
            attempt_count: job.attempt_count,
            max_attempts: job.max_attempts,
            last_error: job.last_error.clone(),
            recipient_count: job.recipients.len(),
            created_at: job.created_at.to_rfc3339(),
            updated_at: job.updated_at.to_rfc3339(),
        }
    }
}

pub async fn list_jobs(State(state): State<AppState>) -> Response {
    match state.store.list_jobs(50).await {
        Ok(jobs) => {
            let summaries: Vec<JobSummary> = jobs.iter().map(JobSummary::from).collect();
            (StatusCode::OK, Json(summaries)).into_response()
        }
        Err(error) => internal_error(error),
    }
}

pub async fn get_job(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.store.get_job(&id).await {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(error) => queue_error(error),
    }
}

pub async fn get_transcript(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    // Without this, an unknown id would answer `200 []` while `/api/jobs/:id`
    // answers `404` for the same id.
    if let Err(error) = state.store.get_job(&id).await {
        return queue_error(error);
    }
    match state.store.get_job_transcript(&id).await {
        Ok(lines) => (StatusCode::OK, Json(lines)).into_response(),
        Err(error) => internal_error(error),
    }
}

pub async fn retry_job(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    // Two quick clicks (or two clients) must not both pass the state check below and
    // requeue the job twice; a DEAD_LETTER job cannot be claimed by a worker until
    // one of them flips it back to QUEUED, so serialising here closes the window.
    let _guard = state.retry_lock.lock().await;

    let job = match state.store.get_job(&id).await {
        Ok(job) => job,
        Err(error) => return queue_error(error),
    };

    // `manual_retry` in queue-store has no state guard: it unconditionally sets the
    // job back to QUEUED and clears the lease. Requeueing a CLAIMED job would let a
    // second worker deliver the same message while the first one is still talking to
    // the server, so the guard has to live here until the store enforces it.
    if job.status != JobStatus::DeadLetter {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "job is {}; only DEAD_LETTER jobs can be retried",
                    job.status.as_str()
                ),
                "status": job.status.as_str()
            })),
        )
            .into_response();
    }

    match state.store.manual_retry(&id).await {
        Ok(job) => (StatusCode::OK, Json(job)).into_response(),
        Err(error) => queue_error(error),
    }
}

pub async fn get_metrics(State(state): State<AppState>) -> Response {
    match state.store.get_metrics().await {
        Ok(metrics) => (StatusCode::OK, Json(metrics)).into_response(),
        Err(error) => internal_error(error),
    }
}

/// Splits a comma/semicolon separated address list without breaking quoted display
/// names (`"Doe, John" <j@example.com>`), then reduces each entry to its bare
/// `addr-spec` because the composer only accepts bare addresses.
fn split_addresses(raw: &str) -> Vec<String> {
    let mut addresses = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut escaped = false;

    for ch in raw.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => {
                current.push(ch);
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            ',' | ';' if !in_quotes => {
                push_address(&mut addresses, &current);
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    push_address(&mut addresses, &current);
    addresses
}

fn push_address(addresses: &mut Vec<String>, raw: &str) {
    let normalized = normalize_address(raw);
    if !normalized.is_empty() {
        addresses.push(normalized);
    }
}

fn normalize_addresses(list: &[String]) -> Vec<String> {
    list.iter()
        .map(|address| normalize_address(address))
        .filter(|address| !address.is_empty())
        .collect()
}

/// `"Doe, John" <j@example.com>` -> `j@example.com`; bare addresses are unchanged.
fn normalize_address(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.ends_with('>') {
        if let Some(open) = trimmed.rfind('<') {
            return trimmed[open + 1..trimmed.len() - 1].trim().to_string();
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_plain_address_lists() {
        assert_eq!(
            split_addresses("a@example.com, b@example.com; c@example.com"),
            vec!["a@example.com", "b@example.com", "c@example.com"]
        );
        assert!(split_addresses("  , ; ").is_empty());
    }

    #[test]
    fn keeps_commas_inside_quoted_display_names() {
        assert_eq!(
            split_addresses("\"Doe, John\" <john@example.com>, jane@example.com"),
            vec!["john@example.com", "jane@example.com"]
        );
    }

    #[test]
    fn normalizes_display_name_addresses() {
        assert_eq!(
            normalize_address(" Jane <jane@example.com> "),
            "jane@example.com"
        );
        assert_eq!(normalize_address("jane@example.com"), "jane@example.com");
        assert_eq!(normalize_address("<jane@example.com>"), "jane@example.com");
    }

    #[test]
    fn normalizes_json_style_address_lists() {
        assert_eq!(
            normalize_addresses(&["A <a@example.com>".to_string(), "  ".to_string()]),
            vec!["a@example.com"]
        );
    }

    #[test]
    fn parses_tls_modes_strictly() {
        assert_eq!(parse_tls_mode("").unwrap(), None);
        assert_eq!(parse_tls_mode("starttls").unwrap(), Some(TlsMode::StartTls));
        assert_eq!(parse_tls_mode("465").unwrap(), Some(TlsMode::ImplicitTls));
        assert_eq!(parse_tls_mode("plain").unwrap(), Some(TlsMode::Plain));
        assert!(parse_tls_mode("ssl3").is_err());
    }

    #[test]
    fn summaries_do_not_leak_the_payload() {
        use common::{JobRecipient, RecipientType};

        let job = MailJob {
            job_id: "job-1".into(),
            message_id: "<m@example.com>".into(),
            sender_address: "me@example.com".into(),
            subject: "hello".into(),
            raw_payload: "From: me@example.com\r\n\r\nbody".into(),
            target_host: "smtp.gmail.com".into(),
            target_port: 587,
            tls_mode: TlsMode::StartTls,
            status: JobStatus::Queued,
            attempt_count: 0,
            max_attempts: 5,
            locked_by: None,
            lease_expires_at: None,
            next_retry_at: None,
            last_error: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            recipients: vec![JobRecipient {
                id: 1,
                job_id: "job-1".into(),
                recipient_address: "you@example.com".into(),
                recipient_type: RecipientType::To,
                delivery_status: "PENDING".into(),
                last_smtp_code: None,
                last_smtp_message: None,
            }],
        };

        let summary = JobSummary::from(&job);
        assert_eq!(summary.status, "QUEUED");
        assert_eq!(summary.recipient_count, 1);
        assert_eq!(summary.target_port, 587);
        let serialized = serde_json::to_string(&summary).unwrap();
        assert!(!serialized.contains("raw_payload"));
        assert!(!serialized.contains("body"));
    }
}
