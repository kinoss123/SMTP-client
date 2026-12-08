use chrono::{DateTime, Utc};
use common::{
    DeliveryAttempt, JobRecipient, JobStatus, MailJob, QueueError, QueueMetrics, RecipientType,
    TlsMode, TranscriptDirection, TranscriptEntry,
};
use sqlx::{Row, SqlitePool};

pub(crate) fn parse_dt(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now())
}

pub(crate) fn parse_opt_dt(s: Option<String>) -> Option<DateTime<Utc>> {
    s.and_then(|v| DateTime::parse_from_rfc3339(&v).ok())
        .map(|dt| dt.with_timezone(&Utc))
}

pub async fn fetch_recipients(
    pool: &SqlitePool,
    job_id: &str,
) -> Result<Vec<JobRecipient>, QueueError> {
    let rows = sqlx::query(
        "SELECT id, job_id, recipient_address, recipient_type, delivery_status, last_smtp_code, last_smtp_message
         FROM job_recipients WHERE job_id = ? ORDER BY id ASC",
    )
    .bind(job_id)
    .fetch_all(pool)
    .await
    .map_err(|e| QueueError::Database(e.to_string()))?;

    Ok(rows
        .into_iter()
        .map(|r| JobRecipient {
            id: r.get("id"),
            job_id: r.get("job_id"),
            recipient_address: r.get("recipient_address"),
            recipient_type: RecipientType::from_db(r.get::<String, _>("recipient_type").as_str()),
            delivery_status: r.get("delivery_status"),
            last_smtp_code: r.get("last_smtp_code"),
            last_smtp_message: r.get("last_smtp_message"),
        })
        .collect())
}

pub async fn fetch_job_by_id(pool: &SqlitePool, job_id: &str) -> Result<MailJob, QueueError> {
    let row = sqlx::query(
        "SELECT job_id, message_id, sender_address, subject, raw_payload, target_host, target_port,
                tls_mode, status, attempt_count, max_attempts, locked_by, lease_expires_at,
                next_retry_at, last_error, created_at, updated_at
         FROM mail_jobs WHERE job_id = ?",
    )
    .bind(job_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| QueueError::Database(e.to_string()))?
    .ok_or_else(|| QueueError::NotFound(job_id.to_string()))?;

    let recipients = fetch_recipients(pool, job_id).await?;
    Ok(row_to_mail_job(&row, recipients))
}

pub async fn fetch_jobs_list(pool: &SqlitePool, limit: i64) -> Result<Vec<MailJob>, QueueError> {
    let rows = sqlx::query(
        "SELECT job_id, message_id, sender_address, subject, raw_payload, target_host, target_port,
                tls_mode, status, attempt_count, max_attempts, locked_by, lease_expires_at,
                next_retry_at, last_error, created_at, updated_at
         FROM mail_jobs ORDER BY created_at DESC LIMIT ?",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(|e| QueueError::Database(e.to_string()))?;

    let mut jobs = Vec::with_capacity(rows.len());
    for row in rows {
        let jid: String = row.get("job_id");
        let recipients = fetch_recipients(pool, &jid).await?;
        jobs.push(row_to_mail_job(&row, recipients));
    }
    Ok(jobs)
}

pub async fn fetch_attempts(
    pool: &SqlitePool,
    job_id: &str,
) -> Result<Vec<DeliveryAttempt>, QueueError> {
    let rows = sqlx::query(
        "SELECT attempt_id, job_id, attempt_number, worker_id, target_host, target_port, tls_mode,
                outcome, smtp_reply_code, error_detail, started_at, finished_at
         FROM delivery_attempts WHERE job_id = ? ORDER BY started_at ASC, attempt_number ASC, attempt_id ASC",
    )
    .bind(job_id)
    .fetch_all(pool)
    .await
    .map_err(|e| QueueError::Database(e.to_string()))?;

    Ok(rows
        .into_iter()
        .map(|r| DeliveryAttempt {
            attempt_id: r.get("attempt_id"),
            job_id: r.get("job_id"),
            attempt_number: r.get("attempt_number"),
            worker_id: r.get("worker_id"),
            target_host: r.get("target_host"),
            target_port: r.get::<i64, _>("target_port") as u16,
            tls_mode: r.get("tls_mode"),
            outcome: r.get("outcome"),
            smtp_reply_code: r.get("smtp_reply_code"),
            error_detail: r.get("error_detail"),
            started_at: parse_dt(&r.get::<String, _>("started_at")),
            finished_at: parse_dt(&r.get::<String, _>("finished_at")),
        })
        .collect())
}

pub async fn fetch_latest_transcript(
    pool: &SqlitePool,
    job_id: &str,
) -> Result<Vec<TranscriptEntry>, QueueError> {
    let rows = sqlx::query(
        "SELECT t.sequence_no, t.direction, t.content_redacted, t.timestamp
         FROM smtp_transcripts t
         INNER JOIN delivery_attempts a ON t.attempt_id = a.attempt_id
         WHERE a.job_id = ?
         ORDER BY a.started_at ASC, a.attempt_id ASC, t.sequence_no ASC",
    )
    .bind(job_id)
    .fetch_all(pool)
    .await
    .map_err(|e| QueueError::Database(e.to_string()))?;

    Ok(rows
        .into_iter()
        .map(|r| TranscriptEntry {
            sequence_no: r.get("sequence_no"),
            direction: TranscriptDirection::from_db(&r.get::<String, _>("direction")),
            content: r.get("content_redacted"),
            timestamp: parse_dt(&r.get::<String, _>("timestamp")),
        })
        .collect())
}

pub async fn fetch_metrics(pool: &SqlitePool) -> Result<QueueMetrics, QueueError> {
    let rows = sqlx::query("SELECT status, COUNT(*) as cnt FROM mail_jobs GROUP BY status")
        .fetch_all(pool)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

    let mut m = QueueMetrics::default();
    for r in rows {
        let status: String = r.get("status");
        let cnt: i64 = r.get("cnt");
        m.total += cnt;
        match JobStatus::from_db(&status) {
            JobStatus::Queued => m.queued = cnt,
            JobStatus::Claimed => m.claimed = cnt,
            JobStatus::Delivered => m.delivered = cnt,
            JobStatus::RetryScheduled => m.retry_scheduled = cnt,
            JobStatus::DeadLetter => m.dead_letter = cnt,
        }
    }
    Ok(m)
}

fn row_to_mail_job(row: &sqlx::sqlite::SqliteRow, recipients: Vec<JobRecipient>) -> MailJob {
    MailJob {
        job_id: row.get("job_id"),
        message_id: row.get("message_id"),
        sender_address: row.get("sender_address"),
        subject: row.get("subject"),
        raw_payload: row.get("raw_payload"),
        target_host: row.get("target_host"),
        target_port: row.get::<i64, _>("target_port") as u16,
        tls_mode: TlsMode::from_str_loose(&row.get::<String, _>("tls_mode")),
        status: JobStatus::from_db(&row.get::<String, _>("status")),
        attempt_count: row.get("attempt_count"),
        max_attempts: row.get("max_attempts"),
        locked_by: row.get("locked_by"),
        lease_expires_at: parse_opt_dt(row.get("lease_expires_at")),
        next_retry_at: parse_opt_dt(row.get("next_retry_at")),
        last_error: row.get("last_error"),
        created_at: parse_dt(&row.get::<String, _>("created_at")),
        updated_at: parse_dt(&row.get::<String, _>("updated_at")),
        recipients,
    }
}
