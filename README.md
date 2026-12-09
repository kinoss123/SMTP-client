# Distributed Socket-Based SMTP Client (Rust + Web UI)

A **Distributed Systems** course project implementing an **[RFC 5321](https://datatracker.ietf.org/doc/html/rfc5321)-compliant SMTP Client** written **100% in Rust** directly on top of raw **TCP/TLS sockets** (without high-level SMTP libraries such as `lettre`), supporting live email delivery through **Gmail's SMTP Server (`smtp.gmail.com`)**.

---

## Documentation

| Document | Description |
| :--- | :--- |
| [PROPOSAL.md](./PROPOSAL.md) | Project proposal, problem statement, RFC 5321 & Gmail SMTP research |
| [ARCHITECTURE.md](./ARCHITECTURE.md) | Distributed system architecture, 4-layer socket engine, FSM, timeout/reply matrix, ER schema |
| [crates/web-server/README.md](./crates/web-server/README.md) | Web server layout, routes and UI notes |

---

## Key Features

- **Socket-Level SMTP Engine (RFC 5321):**
  - Built directly over `tokio::net::TcpStream` and `tokio-rustls` (pure Rust TLS with `ring` + `webpki-roots`, no OpenSSL required).
  - Supports both **Port 587 (`STARTTLS` — RFC 3207)** and **Port 465 (Implicit TLS — RFC 8314)**.
  - Buffered `<CRLF>` line framing, multi-line reply parser (`250-...` / `250 ...`), **Dot-Stuffing** transparency (RFC 5321 §4.5.2), and **Per-Command Timeouts** (RFC 5321 §4.5.3.2).
  - Gmail authentication per RFC 4954: `AUTH PLAIN`, `AUTH LOGIN` (16-character Google App Password), and `AUTH XOAUTH2`.
- **RFC 5322 & MIME Message Composer:**
  - Supports Plain Text, HTML (`multipart/alternative`), UTF-8 non-ASCII headers (RFC 2047), Base64 file attachments (76-char line wrapping), hidden `Bcc` headers (RFC 5321 §7.2), and CRLF Header Injection prevention.
- **Distributed Store-and-Forward Architecture:**
  - Durable job queue backed by **SQLite WAL**, supporting multiple concurrent **Worker Node** processes.
  - **Atomic Claim with Lease** and **Lease Reaper** to prevent duplicate processing and automatically recover jobs from crashed workers.
  - Automatic error classification: `4xx` / unexpected TCP drops (treated as `451` per RFC 5321 §3.8) trigger **Exponential Backoff + Jitter** retries; `5xx` permanent failures route to the **Dead-Letter Queue (DLQ)**.
  - **Token-Bucket Rate Limiter** and a **Fault-Injecting Mock SMTP Server** for deterministic resilience testing.
- **100% Rust Web UI Dashboard:**
  - Powered by `axum` + `askama` (no Node.js required): email composer with file attachments, real-time queue metrics, one-click DLQ retry, and an **SMTP Protocol Inspector** displaying redacted `C:` / `S:` socket wire transcripts.

---

## Tech Stack (100% Rust)

| Area | Crates |
| :--- | :--- |
| Async runtime and sockets | `tokio` |
| TLS | `rustls`, `tokio-rustls`, `webpki-roots` |
| Queue and state | `sqlx` (SQLite, WAL) |
| Web | `axum`, `askama`, `tower-http` |
| Utilities | `serde`, `serde_json`, `uuid`, `chrono`, `base64`, `thiserror`, `tracing`, `dotenvy`, `rand` |
---

## Workspace Structure (Cargo Crates)

| Crate / Path | Responsibility |
| :--- | :--- |
| `crates/common/` | Shared models, traits (interfaces), `.env` config loader, error types, and `AUTH` log redactor |
| `crates/composer/` | RFC 5321/5322 validator, RFC 2047 UTF-8 encoder, MIME & Base64 attachment builder |
| `crates/smtp-transport/` | Raw TCP socket, Implicit TLS (465) & `STARTTLS` (587), multi-line `<CRLF>` codec, dot-stuffing |
| `crates/smtp-client/` | RFC 5321 Finite State Machine, `EHLO`/`HELO`, `AUTH PLAIN`/`LOGIN`/`XOAUTH2`, session driver |
| `crates/queue-store/` | SQLite WAL migrations, atomic claim & lease, backoff + jitter, DLQ, and audit queries |
| `crates/worker/` | Distributed Worker binary, token-bucket rate limiter, and job processor |
| `crates/mock-smtp/` | Fault-injecting Mock SMTP server (`OK`, `FAIL_421`, `FAIL_451`, `FAIL_550`, `DROP_MID_DATA`) |
| `crates/web-server/` | Axum REST API & Askama Web UI Dashboard + SMTP Protocol Inspector |

---

## Getting Started

### 1. Prerequisites
- Install the **Rust toolchain** (latest stable via [rustup.rs](https://rustup.rs/)).
- For live Gmail delivery (`smtp.gmail.com`): enable **2-Step Verification (2FA)** on your Google account and generate a 16-character **App Password**.

### 2. Configure & Run Tests
```bash
git clone https://github.com/kinoss123/SMTP-client.git
cd SMTP-client

# Create local environment config 
cp .env.example .env

# Build and run all unit & end-to-end tests across the workspace
cargo test --workspace
```

### 3. Run with Docker
The compose file builds one image and runs the dashboard/API, a worker and a mock SMTP server against a shared SQLite volume:
```bash
docker compose up --build
```
- Web UI & Submission API: `http://127.0.0.1:8080`
- Mock SMTP server: `127.0.0.1:2525`

Without a `.env` file the stack delivers to the bundled mock server. Copy `.env.example` to `.env` and fill in a real Gmail App Password to deliver through `smtp.gmail.com` instead; the `SMTP_*` values in `.env` are passed to the containers.

Reset the queue and transcripts with:
```bash
docker compose down -v
```

### 4. Run Without Docker (Optional)
Open separate terminals to launch each node against the same SQLite file:
```bash
# Terminal 1: Web UI Dashboard & Submission API (http://127.0.0.1:8080)
cargo run -p web-server

# Terminal 2: Worker Node #1
cargo run -p worker

# Terminal 3 (optional): Local Fault-Injecting Mock SMTP Server (127.0.0.1:2525)
cargo run -p mock-smtp
```

---

## References
- [RFC 5321](https://datatracker.ietf.org/doc/html/rfc5321) — Simple Mail Transfer Protocol (SMTP)
- [RFC 5322](https://datatracker.ietf.org/doc/html/rfc5322) — Internet Message Format
- [RFC 2045](https://datatracker.ietf.org/doc/html/rfc2045) / [RFC 2047](https://datatracker.ietf.org/doc/html/rfc2047) — MIME & Non-ASCII Headers
- [RFC 3207](https://datatracker.ietf.org/doc/html/rfc3207) — SMTP Service Extension for Secure SMTP over TLS (`STARTTLS`)
- [RFC 4954](https://datatracker.ietf.org/doc/html/rfc4954) — SMTP Service Extension for Authentication (`AUTH`)
- [RFC 6409](https://datatracker.ietf.org/doc/html/rfc6409) — Message Submission for Mail (Port 587)
- [RFC 8314](https://datatracker.ietf.org/doc/html/rfc8314) — Cleartext Considered Obsolete / Implicit TLS (Port 465)
