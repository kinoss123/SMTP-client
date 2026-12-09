use askama::Template;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use common::{DeliveryAttempt, MailJob, QueueError, QueueMetrics, TranscriptEntry};
use tracing::error;

use crate::AppState;

const STYLE_CSS: &str = include_str!("../../static/style.css");

#[derive(Template)]
#[template(path = "dashboard.html")]
struct DashboardTemplate {
    metrics: QueueMetrics,
    jobs: Vec<MailJob>,
    default_from: String,
    default_host: String,
    default_port: u16,
    default_tls_mode: String,
}

#[derive(Template)]
#[template(path = "job_detail.html")]
struct JobDetailTemplate {
    job: MailJob,
    attempts: Vec<DeliveryAttempt>,
    transcript_sessions: Vec<TranscriptSession>,
    multi_session: bool,
    /// Stops the page from polling once the job cannot change any more.
    terminal: bool,
}

/// One SMTP session (one delivery attempt) worth of transcript lines.
struct TranscriptSession {
    index: usize,
    lines: Vec<TranscriptEntry>,
}

pub async fn dashboard(State(state): State<AppState>) -> Response {
    let metrics = match state.store.get_metrics().await {
        Ok(metrics) => metrics,
        Err(error) => return page_error("dashboard metrics", error),
    };
    let jobs = match state.store.list_jobs(30).await {
        Ok(jobs) => jobs,
        Err(error) => return page_error("job list", error),
    };

    let tmpl = DashboardTemplate {
        metrics,
        jobs,
        default_from: state.config.smtp.username.clone(),
        default_host: state.config.smtp.host.clone(),
        default_port: state.config.smtp.port,
        default_tls_mode: state.config.smtp.tls_mode.as_str().to_string(),
    };

    render(tmpl, "dashboard")
}

pub async fn job_detail(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let job = match state.store.get_job(&id).await {
        Ok(job) => job,
        Err(QueueError::NotFound(_)) => return not_found(&id),
        Err(error) => return page_error("job", error),
    };
    let attempts = match state.store.get_job_attempts(&id).await {
        Ok(attempts) => attempts,
        Err(error) => return page_error("delivery attempts", error),
    };
    let transcript = match state.store.get_job_transcript(&id).await {
        Ok(transcript) => transcript,
        Err(error) => return page_error("SMTP transcript", error),
    };

    let transcript_sessions = group_transcript(transcript);
    let multi_session = transcript_sessions.len() > 1;

    let tmpl = JobDetailTemplate {
        terminal: job.status.is_terminal(),
        job,
        attempts,
        transcript_sessions,
        multi_session,
    };

    render(tmpl, "job")
}

pub async fn stylesheet() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLE_CSS,
    )
}

fn render<T: Template>(tmpl: T, what: &str) -> Response {
    match tmpl.render() {
        Ok(html) => Html(html).into_response(),
        Err(error) => page_error(&format!("{what} template"), error),
    }
}

/// Surfaces storage failures instead of silently rendering an empty, healthy-looking
/// dashboard (which is what `unwrap_or_default()` used to do).
fn page_error(what: &str, error: impl std::fmt::Display) -> Response {
    error!(error = %error, "Failed to load {what}");
    crate::text_response(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("Cannot render {what}: {error}"),
    )
}

fn not_found(id: &str) -> Response {
    crate::text_response(StatusCode::NOT_FOUND, format!("Job '{id}' not found"))
}

/// Splits transcripts of several attempts (which are concatenated by the store and
/// whose `sequence_no` restarts at 1 for every session) back into per-session blocks.
fn group_transcript(entries: Vec<TranscriptEntry>) -> Vec<TranscriptSession> {
    let mut sessions: Vec<TranscriptSession> = Vec::new();
    let mut current: Vec<TranscriptEntry> = Vec::new();
    let mut last_sequence: Option<i64> = None;

    for entry in entries {
        let starts_new_session =
            last_sequence.is_some_and(|previous| entry.sequence_no <= previous);

        if starts_new_session && !current.is_empty() {
            sessions.push(TranscriptSession {
                index: sessions.len() + 1,
                lines: std::mem::take(&mut current),
            });
        }

        last_sequence = Some(entry.sequence_no);
        current.push(entry);
    }

    if !current.is_empty() {
        sessions.push(TranscriptSession {
            index: sessions.len() + 1,
            lines: current,
        });
    }

    sessions
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::TranscriptDirection;

    fn entry(sequence_no: i64, content: &str) -> TranscriptEntry {
        TranscriptEntry {
            sequence_no,
            direction: TranscriptDirection::Server,
            content: content.to_string(),
            timestamp: chrono::Utc::now(),
        }
    }

    #[test]
    fn single_session_stays_one_block() {
        let sessions = group_transcript(vec![entry(1, "220 hi"), entry(2, "250 ok")]);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].index, 1);
        assert_eq!(sessions[0].lines.len(), 2);
    }

    #[test]
    fn sequence_reset_starts_a_new_session() {
        let sessions = group_transcript(vec![
            entry(1, "220 first"),
            entry(2, "250 ok"),
            entry(1, "220 second"),
            entry(2, "250 ok"),
        ]);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].index, 1);
        assert_eq!(sessions[1].index, 2);
        assert_eq!(sessions[1].lines[0].content, "220 second");
    }

    #[test]
    fn empty_transcript_has_no_sessions() {
        assert!(group_transcript(Vec::new()).is_empty());
    }
}
