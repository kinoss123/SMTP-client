use std::env;
use std::time::Duration;

use crate::models::{AuthMethod, TlsMode};

/// Per-command timeout configuration (RFC 5321 §4.5.3.2).
#[derive(Debug, Clone)]
pub struct TimeoutConfig {
    pub connect: Duration,
    pub greeting: Duration,
    pub command: Duration,
    pub data_init: Duration,
    pub data_block: Duration,
    pub data_termination: Duration,
}

impl Default for TimeoutConfig {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            greeting: Duration::from_secs(30),
            command: Duration::from_secs(60),
            data_init: Duration::from_secs(30),
            data_block: Duration::from_secs(60),
            data_termination: Duration::from_secs(120),
        }
    }
}

/// SMTP connection & authentication configuration.
#[derive(Debug, Clone)]
pub struct SmtpConfig {
    pub host: String,
    pub port: u16,
    pub tls_mode: TlsMode,
    pub client_domain: String,
    pub auth_method: AuthMethod,
    pub username: String,
    pub password: String,
    pub oauth2_token: Option<String>,
    pub timeouts: TimeoutConfig,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            host: "smtp.gmail.com".to_string(),
            port: 587,
            tls_mode: TlsMode::StartTls,
            client_domain: "smtp-client.local".to_string(),
            auth_method: AuthMethod::Plain,
            username: String::new(),
            password: String::new(),
            oauth2_token: None,
            timeouts: TimeoutConfig::default(),
        }
    }
}

/// Distributed worker & retry configuration.
#[derive(Debug, Clone)]
pub struct WorkerConfig {
    pub worker_id: String,
    pub poll_interval: Duration,
    pub lease_duration: Duration,
    pub rate_limit_per_min: u32,
    pub max_retry_attempts: i64,
    pub backoff_base_secs: u64,
    pub backoff_max_secs: u64,
    pub backoff_jitter_secs: u64,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            worker_id: "worker-1".to_string(),
            poll_interval: Duration::from_millis(1000),
            lease_duration: Duration::from_secs(120),
            rate_limit_per_min: 30,
            max_retry_attempts: 5,
            backoff_base_secs: 10,
            backoff_max_secs: 300,
            backoff_jitter_secs: 5,
        }
    }
}

/// Full application configuration loaded from `.env` and environment variables.
#[derive(Debug, Clone)]
pub struct AppConfig {
    pub database_url: String,
    pub web_bind_addr: String,
    pub smtp: SmtpConfig,
    pub worker: WorkerConfig,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let _ = dotenvy::dotenv();

        let timeouts = TimeoutConfig {
            connect: Duration::from_secs(env_u64("TIMEOUT_CONNECT_SECS", 15)),
            greeting: Duration::from_secs(env_u64("TIMEOUT_GREETING_SECS", 30)),
            command: Duration::from_secs(env_u64("TIMEOUT_COMMAND_SECS", 60)),
            data_init: Duration::from_secs(env_u64("TIMEOUT_DATA_INIT_SECS", 30)),
            data_block: Duration::from_secs(env_u64("TIMEOUT_DATA_BLOCK_SECS", 60)),
            data_termination: Duration::from_secs(env_u64("TIMEOUT_DATA_TERM_SECS", 120)),
        };

        let oauth2_token = env::var("SMTP_OAUTH2_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty());

        let smtp = SmtpConfig {
            host: env_str("SMTP_HOST", "smtp.gmail.com"),
            port: env_u64("SMTP_PORT", 587) as u16,
            tls_mode: TlsMode::from_str_loose(&env_str("SMTP_TLS_MODE", "STARTTLS")),
            client_domain: env_str("SMTP_CLIENT_DOMAIN", "smtp-client.local"),
            auth_method: AuthMethod::from_str_loose(&env_str("SMTP_AUTH_METHOD", "PLAIN")),
            username: env_str("SMTP_USERNAME", ""),
            password: env_str("SMTP_PASSWORD", ""),
            oauth2_token,
            timeouts,
        };

        let worker = WorkerConfig {
            worker_id: env_str("WORKER_ID", "worker-1"),
            poll_interval: Duration::from_millis(env_u64("WORKER_POLL_INTERVAL_MS", 1000)),
            lease_duration: Duration::from_secs(env_u64("WORKER_LEASE_SECS", 120)),
            rate_limit_per_min: env_u64("WORKER_RATE_LIMIT_PER_MIN", 30) as u32,
            max_retry_attempts: env_u64("MAX_RETRY_ATTEMPTS", 5) as i64,
            backoff_base_secs: env_u64("BACKOFF_BASE_SECS", 10),
            backoff_max_secs: env_u64("BACKOFF_MAX_SECS", 300),
            backoff_jitter_secs: env_u64("BACKOFF_JITTER_SECS", 5),
        };

        Self {
            database_url: env_str("DATABASE_URL", "sqlite://smtp_client.db?mode=rwc"),
            web_bind_addr: env_str("WEB_BIND_ADDR", "127.0.0.1:8080"),
            smtp,
            worker,
        }
    }
}

fn env_str(key: &str, default: &str) -> String {
    env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn env_u64(key: &str, default: u64) -> u64 {
    env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(default)
}
