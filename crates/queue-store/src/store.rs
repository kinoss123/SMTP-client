use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use common::{
    ComposedEmail, DeliveryAttempt, MailJob, QueueError, QueueMetrics, QueueStore, TlsMode,
    TranscriptEntry,
};
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::queries;

const INIT_SQL: &str = include_str!("../migrations/001_init.sql");

/// SQLite WAL Persistent Queue & State Store (TV5).
#[derive(Clone)]
pub struct SqliteQueueStore {
    pool: SqlitePool,
}

impl SqliteQueueStore {
    /// Connects to SQLite (enabling WAL mode + 5s busy timeout for multi-worker concurrency)
    /// and initializes all 4 tables automatically.
    pub async fn connect(database_url: &str) -> Result<Self, QueueError> {
        let opts = SqliteConnectOptions::from_str(database_url)
            .map_err(|e| QueueError::Database(e.to_string()))?
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(Duration::from_secs(5));

        let pool = SqlitePoolOptions::new()
            .max_connections(10)
            .connect_with(opts)
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        for stmt in INIT_SQL.split(';') {
            let trimmed = stmt.trim();
            if !trimmed.is_empty() {
                sqlx::query(trimmed)
                    .execute(&pool)
                    .await
                    .map_err(|e| QueueError::Database(e.to_string()))?;
            }
        }

        Ok(Self { pool })
    }

    async fn insert_attempt_and_transcript(
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
    ) -> Result<(), QueueError> {
        sqlx::query(
            "INSERT INTO delivery_attempts
             (attempt_id, job_id, attempt_number, worker_id, target_host, target_port, tls_mode,
              outcome, smtp_reply_code, error_detail, started_at, finished_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&attempt.attempt_id)
        .bind(&attempt.job_id)
        .bind(attempt.attempt_number)
        .bind(&attempt.worker_id)
        .bind(&attempt.target_host)
        .bind(attempt.target_port as i64)
        .bind(&attempt.tls_mode)
        .bind(&attempt.outcome)
        .bind(attempt.smtp_reply_code)
        .bind(&attempt.error_detail)
        .bind(attempt.started_at.to_rfc3339())
        .bind(attempt.finished_at.to_rfc3339())
        .execute(&mut **tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        for entry in transcript {
            sqlx::query(
                "INSERT INTO smtp_transcripts
                 (attempt_id, sequence_no, direction, content_redacted, timestamp)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(&attempt.attempt_id)
            .bind(entry.sequence_no)
            .bind(entry.direction.as_str())
            .bind(&entry.content)
            .bind(entry.timestamp.to_rfc3339())
            .execute(&mut **tx)
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;
        }

        Ok(())
    }
}

#[async_trait]
impl QueueStore for SqliteQueueStore {
    async fn enqueue(
        &self,
        composed: &ComposedEmail,
        target_host: &str,
        target_port: u16,
        tls_mode: TlsMode,
        max_attempts: i64,
    ) -> Result<MailJob, QueueError> {
        let job_id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        sqlx::query(
            "INSERT INTO mail_jobs
             (job_id, message_id, sender_address, subject, raw_payload, target_host, target_port,
              tls_mode, status, attempt_count, max_attempts, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'QUEUED', 0, ?, ?, ?)",
        )
        .bind(&job_id)
        .bind(&composed.message_id)
        .bind(&composed.envelope_from)
        .bind(&composed.subject)
        .bind(&composed.raw_payload)
        .bind(target_host)
        .bind(target_port as i64)
        .bind(tls_mode.as_str())
        .bind(max_attempts)
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        for rcpt in &composed.recipients {
            sqlx::query(
                "INSERT INTO job_recipients (job_id, recipient_address, recipient_type, delivery_status)
                 VALUES (?, ?, ?, 'PENDING')",
            )
            .bind(&job_id)
            .bind(&rcpt.address)
            .bind(rcpt.recipient_type.as_str())
            .execute(&mut *tx)
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;
        }

        tx.commit()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        queries::fetch_job_by_id(&self.pool, &job_id).await
    }

    async fn claim_next_job(
        &self,
        worker_id: &str,
        lease_duration: Duration,
    ) -> Result<Option<MailJob>, QueueError> {
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let lease_until = (now + chrono::Duration::from_std(lease_duration).unwrap_or_default())
            .to_rfc3339();

        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        // Pick oldest eligible QUEUED or due RETRY_SCHEDULED job.
        let candidate = sqlx::query(
            "SELECT job_id FROM mail_jobs
             WHERE status IN ('QUEUED', 'RETRY_SCHEDULED')
               AND (next_retry_at IS NULL OR next_retry_at <= ?)
             ORDER BY created_at ASC
             LIMIT 1",
        )
        .bind(&now_str)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        let Some(row) = candidate else {
            tx.rollback().await.ok();
            return Ok(None);
        };
        let job_id: String = row.get("job_id");

        // Atomic conditional update to prevent double-claiming across workers.
        let res = sqlx::query(
            "UPDATE mail_jobs
             SET status = 'CLAIMED',
                 locked_by = ?,
                 lease_expires_at = ?,
                 attempt_count = attempt_count + 1,
                 updated_at = ?
             WHERE job_id = ?
               AND status IN ('QUEUED', 'RETRY_SCHEDULED')",
        )
        .bind(worker_id)
        .bind(&lease_until)
        .bind(&now_str)
        .bind(&job_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        if res.rows_affected() == 0 {
            tx.rollback().await.ok();
            return Ok(None);
        }

        tx.commit()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        let job = queries::fetch_job_by_id(&self.pool, &job_id).await?;
        Ok(Some(job))
    }

    async fn reap_expired_leases(&self) -> Result<u64, QueueError> {
        let now_str = Utc::now().to_rfc3339();

        let res_dlq = sqlx::query(
            "UPDATE mail_jobs
             SET status = 'DEAD_LETTER',
                 locked_by = NULL,
                 lease_expires_at = NULL,
                 last_error = 'Worker lease expired after max_attempts',
                 updated_at = ?
             WHERE status = 'CLAIMED'
               AND lease_expires_at < ?
               AND attempt_count >= max_attempts",
        )
        .bind(&now_str)
        .bind(&now_str)
        .execute(&self.pool)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        let res_retry = sqlx::query(
            "UPDATE mail_jobs
             SET status = 'RETRY_SCHEDULED',
                 locked_by = NULL,
                 lease_expires_at = NULL,
                 next_retry_at = ?,
                 last_error = 'Worker lease expired; reclaimed for retry',
                 updated_at = ?
             WHERE status = 'CLAIMED'
               AND lease_expires_at < ?
               AND attempt_count < max_attempts",
        )
        .bind(&now_str)
        .bind(&now_str)
        .bind(&now_str)
        .execute(&self.pool)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        Ok(res_dlq.rows_affected() + res_retry.rows_affected())
    }

    async fn record_success(
        &self,
        job_id: &str,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
        accepted_recipients: &[String],
    ) -> Result<(), QueueError> {
        let now_str = Utc::now().to_rfc3339();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        Self::insert_attempt_and_transcript(&mut tx, attempt, transcript).await?;

        sqlx::query(
            "UPDATE mail_jobs
             SET status = 'DELIVERED',
                 locked_by = NULL,
                 lease_expires_at = NULL,
                 next_retry_at = NULL,
                 last_error = NULL,
                 updated_at = ?
             WHERE job_id = ?",
        )
        .bind(&now_str)
        .bind(job_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        for rcpt in accepted_recipients {
            sqlx::query(
                "UPDATE job_recipients
                 SET delivery_status = 'DELIVERED', last_smtp_code = 250, last_smtp_message = 'OK'
                 WHERE job_id = ? AND recipient_address = ?",
            )
            .bind(job_id)
            .bind(rcpt)
            .execute(&mut *tx)
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;
        }

        tx.commit()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;
        Ok(())
    }

    async fn record_retry(
        &self,
        job_id: &str,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
        next_retry_at: DateTime<Utc>,
        error_msg: &str,
    ) -> Result<(), QueueError> {
        let now_str = Utc::now().to_rfc3339();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        Self::insert_attempt_and_transcript(&mut tx, attempt, transcript).await?;

        sqlx::query(
            "UPDATE mail_jobs
             SET status = 'RETRY_SCHEDULED',
                 locked_by = NULL,
                 lease_expires_at = NULL,
                 next_retry_at = ?,
                 last_error = ?,
                 updated_at = ?
             WHERE job_id = ?",
        )
        .bind(next_retry_at.to_rfc3339())
        .bind(error_msg)
        .bind(&now_str)
        .bind(job_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        tx.commit()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;
        Ok(())
    }

    async fn record_dead_letter(
        &self,
        job_id: &str,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
        error_msg: &str,
    ) -> Result<(), QueueError> {
        let now_str = Utc::now().to_rfc3339();
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;

        Self::insert_attempt_and_transcript(&mut tx, attempt, transcript).await?;

        sqlx::query(
            "UPDATE mail_jobs
             SET status = 'DEAD_LETTER',
                 locked_by = NULL,
                 lease_expires_at = NULL,
                 next_retry_at = NULL,
                 last_error = ?,
                 updated_at = ?
             WHERE job_id = ?",
        )
        .bind(error_msg)
        .bind(&now_str)
        .bind(job_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        tx.commit()
            .await
            .map_err(|e| QueueError::Database(e.to_string()))?;
        Ok(())
    }

    async fn manual_retry(&self, job_id: &str) -> Result<MailJob, QueueError> {
        let now_str = Utc::now().to_rfc3339();
        let res = sqlx::query(
            "UPDATE mail_jobs
             SET status = 'QUEUED',
                 attempt_count = 0,
                 locked_by = NULL,
                 lease_expires_at = NULL,
                 next_retry_at = NULL,
                 last_error = NULL,
                 updated_at = ?
             WHERE job_id = ?",
        )
        .bind(&now_str)
        .bind(job_id)
        .execute(&self.pool)
        .await
        .map_err(|e| QueueError::Database(e.to_string()))?;

        if res.rows_affected() == 0 {
            return Err(QueueError::NotFound(job_id.to_string()));
        }

        queries::fetch_job_by_id(&self.pool, job_id).await
    }

    async fn list_jobs(&self, limit: i64) -> Result<Vec<MailJob>, QueueError> {
        queries::fetch_jobs_list(&self.pool, limit).await
    }

    async fn get_job(&self, job_id: &str) -> Result<MailJob, QueueError> {
        queries::fetch_job_by_id(&self.pool, job_id).await
    }

    async fn get_job_attempts(&self, job_id: &str) -> Result<Vec<DeliveryAttempt>, QueueError> {
        queries::fetch_attempts(&self.pool, job_id).await
    }

    async fn get_job_transcript(&self, job_id: &str) -> Result<Vec<TranscriptEntry>, QueueError> {
        queries::fetch_latest_transcript(&self.pool, job_id).await
    }

    async fn get_metrics(&self) -> Result<QueueMetrics, QueueError> {
        queries::fetch_metrics(&self.pool).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::{JobStatus, RecipientInput, RecipientType};

    fn sample_composed() -> ComposedEmail {
        ComposedEmail {
            message_id: format!("<{}@gmail.com>", Uuid::new_v4()),
            envelope_from: "sender@gmail.com".into(),
            recipients: vec![RecipientInput {
                address: "rcpt@example.com".into(),
                recipient_type: RecipientType::To,
            }],
            subject: "Queue Test".into(),
            raw_payload: "Subject: Queue Test\r\n\r\nHello".into(),
        }
    }

    #[tokio::test]
    async fn atomic_claim_prevents_double_processing() {
        let store = SqliteQueueStore::connect("sqlite::memory:").await.unwrap();
        let job = store
            .enqueue(&sample_composed(), "smtp.gmail.com", 587, TlsMode::StartTls, 3)
            .await
            .unwrap();
        assert_eq!(job.status, JobStatus::Queued);

        let claimed_1 = store
            .claim_next_job("worker-1", Duration::from_secs(60))
            .await
            .unwrap();
        let claimed_2 = store
            .claim_next_job("worker-2", Duration::from_secs(60))
            .await
            .unwrap();

        assert!(claimed_1.is_some());
        assert!(claimed_2.is_none());
        assert_eq!(claimed_1.unwrap().locked_by.as_deref(), Some("worker-1"));
    }

    #[tokio::test]
    async fn lease_reaper_reclaims_crashed_worker_job() {
        let store = SqliteQueueStore::connect("sqlite::memory:").await.unwrap();
        let _ = store
            .enqueue(&sample_composed(), "smtp.gmail.com", 587, TlsMode::StartTls, 3)
            .await
            .unwrap();

        // Claim with 0s lease so it immediately expires.
        let claimed = store
            .claim_next_job("crashed-worker", Duration::from_secs(0))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claimed.status, JobStatus::Claimed);

        tokio::time::sleep(Duration::from_millis(20)).await;
        let reclaimed = store.reap_expired_leases().await.unwrap();
        assert_eq!(reclaimed, 1);

        let job_after = store.get_job(&claimed.job_id).await.unwrap();
        assert_eq!(job_after.status, JobStatus::RetryScheduled);
    }

    #[tokio::test]
    async fn manual_retry_preserves_grouped_transcript_order() {
        use common::TranscriptDirection;

        let store = SqliteQueueStore::connect("sqlite::memory:").await.unwrap();
        let job = store
            .enqueue(&sample_composed(), "smtp.gmail.com", 587, TlsMode::StartTls, 3)
            .await
            .unwrap();

        let t1 = Utc::now();
        let attempt_1 = DeliveryAttempt {
            attempt_id: "attempt-1".into(),
            job_id: job.job_id.clone(),
            attempt_number: 1,
            worker_id: "worker-1".into(),
            target_host: "smtp.gmail.com".into(),
            target_port: 587,
            tls_mode: "STARTTLS".into(),
            outcome: "PERMANENT_ERROR".into(),
            smtp_reply_code: Some(535),
            error_detail: Some("BadCredentials".into()),
            started_at: t1,
            finished_at: t1,
        };
        let transcript_1 = vec![
            TranscriptEntry {
                sequence_no: 1,
                direction: TranscriptDirection::Client,
                content: "A1-L1".into(),
                timestamp: t1,
            },
            TranscriptEntry {
                sequence_no: 2,
                direction: TranscriptDirection::Server,
                content: "A1-L2".into(),
                timestamp: t1,
            },
        ];
        store
            .record_dead_letter(&job.job_id, &attempt_1, &transcript_1, "535")
            .await
            .unwrap();

        // Manual retry resets attempt_count to 0 so the next attempt also has attempt_number = 1.
        store.manual_retry(&job.job_id).await.unwrap();
        let t2 = t1 + chrono::Duration::seconds(5);
        let attempt_2 = DeliveryAttempt {
            attempt_id: "attempt-2".into(),
            job_id: job.job_id.clone(),
            attempt_number: 1,
            worker_id: "worker-1".into(),
            target_host: "smtp.gmail.com".into(),
            target_port: 587,
            tls_mode: "STARTTLS".into(),
            outcome: "DELIVERED".into(),
            smtp_reply_code: Some(250),
            error_detail: None,
            started_at: t2,
            finished_at: t2,
        };
        let transcript_2 = vec![
            TranscriptEntry {
                sequence_no: 1,
                direction: TranscriptDirection::Client,
                content: "A2-L1".into(),
                timestamp: t2,
            },
            TranscriptEntry {
                sequence_no: 2,
                direction: TranscriptDirection::Server,
                content: "A2-L2".into(),
                timestamp: t2,
            },
        ];
        store
            .record_success(&job.job_id, &attempt_2, &transcript_2, &["rcpt@example.com".into()])
            .await
            .unwrap();

        let lines: Vec<String> = store
            .get_job_transcript(&job.job_id)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.content)
            .collect();
        assert_eq!(lines, vec!["A1-L1", "A1-L2", "A2-L1", "A2-L2"]);
    }
}
