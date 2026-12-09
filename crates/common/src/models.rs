use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// TLS mode for connecting to an SMTP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TlsMode {
    /// Port 587: Plain TCP first, then upgrade via STARTTLS (RFC 3207).
    #[serde(rename = "STARTTLS")]
    StartTls,
    /// Port 465: Immediate TLS handshake on connect (RFC 8314).
    ImplicitTls,
    /// Plain TCP without TLS (only for local Mock SMTP testing).
    Plain,
}

impl TlsMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            TlsMode::StartTls => "STARTTLS",
            TlsMode::ImplicitTls => "IMPLICIT_TLS",
            TlsMode::Plain => "PLAIN",
        }
    }

    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "IMPLICIT_TLS" | "SSL" | "SMTPS" | "465" => TlsMode::ImplicitTls,
            "PLAIN" | "NONE" => TlsMode::Plain,
            _ => TlsMode::StartTls,
        }
    }
}

/// SMTP authentication mechanisms (RFC 4954).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuthMethod {
    Plain,
    Login,
    XOAuth2,
    None,
}

impl AuthMethod {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "LOGIN" => AuthMethod::Login,
            "XOAUTH2" | "OAUTH2" => AuthMethod::XOAuth2,
            "NONE" => AuthMethod::None,
            _ => AuthMethod::Plain,
        }
    }
}

/// Lifecycle states of a distributed mail job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobStatus {
    Queued,
    Claimed,
    Delivered,
    RetryScheduled,
    DeadLetter,
}

impl JobStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            JobStatus::Queued => "QUEUED",
            JobStatus::Claimed => "CLAIMED",
            JobStatus::Delivered => "DELIVERED",
            JobStatus::RetryScheduled => "RETRY_SCHEDULED",
            JobStatus::DeadLetter => "DEAD_LETTER",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "CLAIMED" => JobStatus::Claimed,
            "DELIVERED" => JobStatus::Delivered,
            "RETRY_SCHEDULED" => JobStatus::RetryScheduled,
            "DEAD_LETTER" => JobStatus::DeadLetter,
            _ => JobStatus::Queued,
        }
    }

    /// Returns true once no worker will pick the job up again.
    pub fn is_terminal(&self) -> bool {
        matches!(self, JobStatus::Delivered | JobStatus::DeadLetter)
    }
}

/// Recipient type (Bcc is included in SMTP Envelope RCPT TO, but excluded from RFC 5322 headers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecipientType {
    To,
    Cc,
    Bcc,
}

impl RecipientType {
    pub fn as_str(&self) -> &'static str {
        match self {
            RecipientType::To => "TO",
            RecipientType::Cc => "CC",
            RecipientType::Bcc => "BCC",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "CC" => RecipientType::Cc,
            "BCC" => RecipientType::Bcc,
            _ => RecipientType::To,
        }
    }
}

/// Attachment payload submitted by a user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Input request to compose and enqueue an email.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailRequest {
    pub from: String,
    pub to: Vec<String>,
    #[serde(default)]
    pub cc: Vec<String>,
    #[serde(default)]
    pub bcc: Vec<String>,
    pub subject: String,
    #[serde(default)]
    pub text_body: String,
    #[serde(default)]
    pub html_body: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Optional per-email SMTP target override (e.g., port 587 vs 465 or mock server).
    #[serde(default)]
    pub target_host: Option<String>,
    #[serde(default)]
    pub target_port: Option<u16>,
    #[serde(default)]
    pub tls_mode: Option<TlsMode>,
}

/// Output produced by the RFC 5322 & MIME Composer (TV2).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComposedEmail {
    pub message_id: String,
    pub envelope_from: String,
    pub recipients: Vec<RecipientInput>,
    pub subject: String,
    /// Full RFC 5322 + MIME payload ready for SMTP DATA streaming.
    pub raw_payload: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecipientInput {
    pub address: String,
    pub recipient_type: RecipientType,
}

/// Parsed SMTP server reply (supports single-line & multi-line replies per RFC 5321 §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpReply {
    pub code: u16,
    pub lines: Vec<String>,
}

impl SmtpReply {
    pub fn is_positive_completion(&self) -> bool {
        (200..300).contains(&self.code)
    }

    pub fn is_positive_intermediate(&self) -> bool {
        (300..400).contains(&self.code)
    }

    pub fn is_transient_negative(&self) -> bool {
        (400..500).contains(&self.code)
    }

    pub fn is_permanent_negative(&self) -> bool {
        (500..600).contains(&self.code)
    }

    pub fn joined_message(&self) -> String {
        self.lines.join(" | ")
    }
}

/// Direction of an SMTP wire transcript line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TranscriptDirection {
    Client,
    Server,
    System,
}

impl TranscriptDirection {
    pub fn as_str(&self) -> &'static str {
        match self {
            TranscriptDirection::Client => "C",
            TranscriptDirection::Server => "S",
            TranscriptDirection::System => "SYS",
        }
    }

    pub fn from_db(s: &str) -> Self {
        match s {
            "C" => TranscriptDirection::Client,
            "S" => TranscriptDirection::Server,
            _ => TranscriptDirection::System,
        }
    }
}

/// A single recorded line in an SMTP session transcript (secrets already redacted).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub sequence_no: i64,
    pub direction: TranscriptDirection,
    pub content: String,
    pub timestamp: DateTime<Utc>,
}

/// Result of executing a single SMTP delivery session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryResult {
    pub smtp_reply_code: u16,
    pub smtp_reply_message: String,
    pub transcript: Vec<TranscriptEntry>,
    pub accepted_recipients: Vec<String>,
    pub rejected_recipients: Vec<(String, u16, String)>,
}

/// Persistent Mail Job record stored in SQLite WAL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailJob {
    pub job_id: String,
    pub message_id: String,
    pub sender_address: String,
    pub subject: String,
    pub raw_payload: String,
    pub target_host: String,
    pub target_port: u16,
    pub tls_mode: TlsMode,
    pub status: JobStatus,
    pub attempt_count: i64,
    pub max_attempts: i64,
    pub locked_by: Option<String>,
    pub lease_expires_at: Option<DateTime<Utc>>,
    pub next_retry_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub recipients: Vec<JobRecipient>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobRecipient {
    pub id: i64,
    pub job_id: String,
    pub recipient_address: String,
    pub recipient_type: RecipientType,
    pub delivery_status: String,
    pub last_smtp_code: Option<i64>,
    pub last_smtp_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryAttempt {
    pub attempt_id: String,
    pub job_id: String,
    pub attempt_number: i64,
    pub worker_id: String,
    pub target_host: String,
    pub target_port: u16,
    pub tls_mode: String,
    pub outcome: String,
    pub smtp_reply_code: Option<i64>,
    pub error_detail: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
}

/// Aggregated queue metrics for the Web UI Dashboard.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QueueMetrics {
    pub total: i64,
    pub queued: i64,
    pub claimed: i64,
    pub delivered: i64,
    pub retry_scheduled: i64,
    pub dead_letter: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_delivered_and_dead_letter_are_terminal() {
        assert!(JobStatus::Delivered.is_terminal());
        assert!(JobStatus::DeadLetter.is_terminal());
        assert!(!JobStatus::Queued.is_terminal());
        assert!(!JobStatus::Claimed.is_terminal());
        assert!(!JobStatus::RetryScheduled.is_terminal());
    }
}
