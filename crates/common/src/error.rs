use std::time::Duration;

use thiserror::Error;

/// Errors originating from RFC 5321/5322 validation & MIME composition (TV2).
#[derive(Debug, Error)]
pub enum ComposerError {
    #[error("Invalid email address '{address}': {reason}")]
    InvalidAddress { address: String, reason: String },

    #[error("CRLF injection detected in field '{field}'")]
    HeaderInjection { field: String },

    #[error("RFC 5321 size limit exceeded ({field}): {actual} > {max} octets")]
    SizeLimitExceeded {
        field: String,
        actual: usize,
        max: usize,
    },

    #[error("At least one recipient (To, Cc, or Bcc) is required")]
    NoRecipients,

    #[error("Failed to compose MIME message: {0}")]
    CompositionFailed(String),
}

/// Errors originating from the raw TCP/TLS socket & wire codec layer (TV3).
#[derive(Debug, Error)]
pub enum TransportError {
    #[error("TCP connection failed: {0}")]
    ConnectFailed(String),

    #[error("TLS handshake/upgrade failed: {0}")]
    TlsFailed(String),

    #[error("Per-command timeout expired during '{stage}' after {timeout:?}")]
    Timeout { stage: String, timeout: Duration },

    #[error("Connection closed or reset unexpectedly during '{stage}'")]
    ConnectionDropped { stage: String },

    /// The transport reached a state in which no further bytes can be exchanged.
    ///
    /// A failed TLS handshake leaves the socket unusable, so the transport
    /// reports this error until the caller reconnects.
    #[error("SMTP connection is closed")]
    ConnectionClosed,

    #[error("Protocol framing error: {0}")]
    ProtocolError(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Classified SMTP delivery outcomes per RFC 5321 Section 4.2.1 & 3.8 (TV4).
#[derive(Debug, Error)]
pub enum SmtpError {
    /// 4yz reply or unexpected TCP drop (RFC 5321 §3.8 treats drops as 451) -> Retry with backoff.
    #[error("Transient SMTP error ({code}): {message}")]
    Transient { code: u16, message: String },

    /// 5yz reply or authentication/syntax failure -> Move to Dead-Letter Queue (no retry).
    #[error("Permanent SMTP error ({code}): {message}")]
    Permanent { code: u16, message: String },

    /// Timeout/drop AFTER sending <CRLF>.<CRLF> before receiving 250 OK (RFC 5321 §4.5.3.2.6 & §6.1).
    #[error("Ambiguous delivery state after DATA termination: {reason}")]
    AmbiguousDelivery { reason: String },

    /// Invalid state transition inside client FSM.
    #[error("Invalid SMTP state transition from {from} on '{action}'")]
    InvalidState { from: String, action: String },

    #[error("Transport error: {0}")]
    Transport(#[from] TransportError),
}

impl SmtpError {
    /// Returns true if the job should be retried with exponential backoff.
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            SmtpError::Transient { .. }
                | SmtpError::AmbiguousDelivery { .. }
                | SmtpError::Transport(_)
        )
    }

    pub fn smtp_code(&self) -> Option<u16> {
        match self {
            SmtpError::Transient { code, .. } | SmtpError::Permanent { code, .. } => Some(*code),
            _ => None,
        }
    }
}

/// Errors originating from SQLite WAL queue & state store (TV5).
#[derive(Debug, Error)]
pub enum QueueError {
    #[error("Database error: {0}")]
    Database(String),

    #[error("Job not found: {0}")]
    NotFound(String),

    #[error("Serialization error: {0}")]
    Serialization(String),
}

/// Top-level application error.
#[derive(Debug, Error)]
pub enum AppError {
    #[error(transparent)]
    Composer(#[from] ComposerError),
    #[error(transparent)]
    Transport(#[from] TransportError),
    #[error(transparent)]
    Smtp(#[from] SmtpError),
    #[error(transparent)]
    Queue(#[from] QueueError),
    #[error("Configuration error: {0}")]
    Config(String),
}
