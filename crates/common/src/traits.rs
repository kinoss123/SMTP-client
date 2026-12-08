use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::config::SmtpConfig;
use crate::error::{ComposerError, QueueError, SmtpError, TransportError};
use crate::models::{
    ComposedEmail, DeliveryAttempt, DeliveryResult, EmailRequest, MailJob, QueueMetrics, SmtpReply,
    TlsMode, TranscriptEntry,
};

/// Contract implemented by TV2 (`crates/composer`).
pub trait MessageComposer: Send + Sync {
    fn compose(&self, req: &EmailRequest) -> Result<ComposedEmail, ComposerError>;
}

/// Contract implemented by TV3 (`crates/smtp-transport`) and mocked in TV4 unit tests.
#[async_trait]
pub trait SmtpTransport: Send {
    /// Reads a complete SMTP reply (single-line or multi-line) with a per-command timeout.
    async fn read_reply(
        &mut self,
        stage: &str,
        timeout: Duration,
    ) -> Result<SmtpReply, TransportError>;

    /// Sends an SMTP command line (appending `<CRLF>`) with a per-command timeout.
    ///
    /// Returns [`TransportError::ProtocolError`] when `command` contains an
    /// embedded CR or LF, which would split it into two commands on the wire.
    async fn send_command(
        &mut self,
        command: &str,
        stage: &str,
        timeout: Duration,
    ) -> Result<(), TransportError>;

    /// Streams RFC 5322 message content with RFC 5321 §4.5.2 dot-stuffing and terminates with `<CRLF>.<CRLF>`.
    async fn send_data_payload(
        &mut self,
        raw_payload: &str,
        block_timeout: Duration,
    ) -> Result<(), TransportError>;

    /// Upgrades the active plaintext TCP socket to TLS in-place (for STARTTLS on Port 587).
    ///
    /// On failure the connection is closed, because the peer is already waiting
    /// for a TLS handshake; the caller must reconnect.
    async fn upgrade_to_tls(
        &mut self,
        server_name: &str,
        timeout: Duration,
    ) -> Result<(), TransportError>;

    /// Returns whether the transport is currently encrypted via TLS.
    fn is_tls(&self) -> bool;

    /// Returns all redacted `C:` / `S:` transcript entries recorded during this session.
    fn take_transcript(&mut self) -> Vec<TranscriptEntry>;
}

/// Contract implemented by TV4 (`crates/smtp-client`).
#[async_trait]
pub trait SmtpClient: Send + Sync {
    async fn deliver(
        &self,
        config: &SmtpConfig,
        envelope_from: &str,
        recipients: &[String],
        raw_payload: &str,
    ) -> Result<DeliveryResult, (SmtpError, Vec<TranscriptEntry>)>;
}

/// Contract implemented by TV5 (`crates/queue-store`).
#[async_trait]
pub trait QueueStore: Send + Sync {
    async fn enqueue(
        &self,
        composed: &ComposedEmail,
        target_host: &str,
        target_port: u16,
        tls_mode: TlsMode,
        max_attempts: i64,
    ) -> Result<MailJob, QueueError>;

    async fn claim_next_job(
        &self,
        worker_id: &str,
        lease_duration: Duration,
    ) -> Result<Option<MailJob>, QueueError>;

    async fn reap_expired_leases(&self) -> Result<u64, QueueError>;

    async fn record_success(
        &self,
        job_id: &str,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
        accepted_recipients: &[String],
    ) -> Result<(), QueueError>;

    async fn record_retry(
        &self,
        job_id: &str,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
        next_retry_at: DateTime<Utc>,
        error_msg: &str,
    ) -> Result<(), QueueError>;

    async fn record_dead_letter(
        &self,
        job_id: &str,
        attempt: &DeliveryAttempt,
        transcript: &[TranscriptEntry],
        error_msg: &str,
    ) -> Result<(), QueueError>;

    async fn manual_retry(&self, job_id: &str) -> Result<MailJob, QueueError>;

    async fn list_jobs(&self, limit: i64) -> Result<Vec<MailJob>, QueueError>;

    async fn get_job(&self, job_id: &str) -> Result<MailJob, QueueError>;

    async fn get_job_attempts(&self, job_id: &str) -> Result<Vec<DeliveryAttempt>, QueueError>;

    async fn get_job_transcript(&self, job_id: &str) -> Result<Vec<TranscriptEntry>, QueueError>;

    async fn get_metrics(&self) -> Result<QueueMetrics, QueueError>;
}
