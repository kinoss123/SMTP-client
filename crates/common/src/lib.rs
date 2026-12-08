pub mod config;
pub mod error;
pub mod models;
pub mod redactor;
pub mod traits;

pub use config::{AppConfig, SmtpConfig, TimeoutConfig, WorkerConfig};
pub use error::{AppError, ComposerError, QueueError, SmtpError, TransportError};
pub use models::*;
pub use redactor::{redact_smtp_line, RedactionState};
pub use traits::{MessageComposer, QueueStore, SmtpClient, SmtpTransport};
