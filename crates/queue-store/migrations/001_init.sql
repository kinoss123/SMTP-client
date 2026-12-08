-- Distributed Socket-Based SMTP Client - SQLite WAL Schema (TV5)

CREATE TABLE IF NOT EXISTS mail_jobs (
    job_id TEXT PRIMARY KEY,
    message_id TEXT NOT NULL UNIQUE,
    sender_address TEXT NOT NULL,
    subject TEXT NOT NULL,
    raw_payload TEXT NOT NULL,
    target_host TEXT NOT NULL,
    target_port INTEGER NOT NULL,
    tls_mode TEXT NOT NULL,
    status TEXT NOT NULL,
    attempt_count INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 5,
    locked_by TEXT,
    lease_expires_at TEXT,
    next_retry_at TEXT,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_mail_jobs_status_retry
    ON mail_jobs (status, next_retry_at, created_at);

CREATE INDEX IF NOT EXISTS idx_mail_jobs_lease
    ON mail_jobs (status, lease_expires_at);

CREATE TABLE IF NOT EXISTS job_recipients (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL,
    recipient_address TEXT NOT NULL,
    recipient_type TEXT NOT NULL,
    delivery_status TEXT NOT NULL DEFAULT 'PENDING',
    last_smtp_code INTEGER,
    last_smtp_message TEXT,
    FOREIGN KEY (job_id) REFERENCES mail_jobs(job_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_job_recipients_job_id
    ON job_recipients (job_id);

CREATE TABLE IF NOT EXISTS delivery_attempts (
    attempt_id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    attempt_number INTEGER NOT NULL,
    worker_id TEXT NOT NULL,
    target_host TEXT NOT NULL,
    target_port INTEGER NOT NULL,
    tls_mode TEXT NOT NULL,
    outcome TEXT NOT NULL,
    smtp_reply_code INTEGER,
    error_detail TEXT,
    started_at TEXT NOT NULL,
    finished_at TEXT NOT NULL,
    FOREIGN KEY (job_id) REFERENCES mail_jobs(job_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delivery_attempts_job_id
    ON delivery_attempts (job_id, attempt_number);

CREATE TABLE IF NOT EXISTS smtp_transcripts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id TEXT NOT NULL,
    sequence_no INTEGER NOT NULL,
    direction TEXT NOT NULL,
    content_redacted TEXT NOT NULL,
    timestamp TEXT NOT NULL,
    FOREIGN KEY (attempt_id) REFERENCES delivery_attempts(attempt_id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_smtp_transcripts_attempt_id
    ON smtp_transcripts (attempt_id, sequence_no);
