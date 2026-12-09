# Distributed Socket-Based SMTP Client (Rust + Web UI)

A Distributed Systems course project (Topic #10, SMTP Client). We implemented an [RFC 5321](https://datatracker.ietf.org/doc/html/rfc5321) SMTP client in Rust directly on raw TCP/TLS sockets, without SMTP libraries such as `lettre`, and used it to deliver mail through Gmail (`smtp.gmail.com`). Around the client sits a store-and-forward job queue: a web API accepts emails, worker processes deliver them, and failures are retried with exponential backoff or moved to a dead-letter queue.

The processes are independent and coordinate only through a shared SQLite database (WAL mode), so they all run on one machine. Moving to several machines would mean replacing the `QueueStore` implementation with a networked database such as PostgreSQL.

---

## Documentation

| Document | Contents |
| :--- | :--- |
| [PROPOSAL.md](./PROPOSAL.md) | Problem statement, objectives, RFC 5321 and Gmail SMTP research |
| [ARCHITECTURE.md](./ARCHITECTURE.md) | Architecture, 4-layer socket engine, state machine, timeout and reply matrices, database schema |
| [TEAM_ASSIGNMENT.md](./TEAM_ASSIGNMENT.md) | Crate ownership and workflow for the 7-member team |
| [crates/web-server/README.md](./crates/web-server/README.md) | Web server layout, routes and UI notes |

---

## Features

**SMTP engine (RFC 5321)**
- Built on `tokio::net::TcpStream` and `tokio-rustls` (`ring` + `webpki-roots`, no OpenSSL). Certificates and hostnames are verified.
- Port 587 with `STARTTLS` (RFC 3207) and port 465 with implicit TLS (RFC 8314). The client refuses to continue in cleartext if `STARTTLS` is not offered, and re-sends `EHLO` after the TLS upgrade.
- CRLF line framing, multi-line reply parsing (`250-...` / `250 ...`), dot-stuffing (RFC 5321 §4.5.2), per-command timeouts (§4.5.3.2), `HELO` fallback, `SIZE` check.
- Authentication per RFC 4954: `AUTH PLAIN`, `AUTH LOGIN`, `AUTH XOAUTH2`. Credentials are masked as `[REDACTED]` before transcripts are stored.

**Message composer (RFC 5322 / MIME)**
- Plain text, HTML (`multipart/alternative`), attachments (`multipart/mixed`, Base64 wrapped at 76 characters), UTF-8 headers (RFC 2047).
- `Bcc` recipients get an envelope `RCPT TO` but never appear in the headers.
- Rejects CR/LF in addresses, subject and attachment metadata (header injection).

**Queue and workers**
- Durable job queue in SQLite (WAL). The API stores the job and returns `202 Accepted`; delivery happens in workers.
- Any number of worker processes compete for jobs. A job is claimed with a conditional `UPDATE`, so two workers never claim it at the same time. Each claim carries a lease; a lease reaper returns jobs from crashed workers to the queue.
- `4xx` replies, timeouts and dropped connections (treated as `451`, RFC 5321 §3.8) are retried with exponential backoff plus jitter. `5xx` replies go straight to the dead-letter queue.
- A drop after the final `.` is recorded as `AMBIGUOUS_DELIVERY` and retried (at-least-once delivery).
- Token-bucket rate limiter per worker process (default 30 emails/min, bursts of up to 10).
- Fault-injecting mock SMTP server for testing retries and the dead-letter queue.

**Web UI and API**
- `axum` + `askama`: compose form with attachments, live queue metrics, one-click retry for dead-letter jobs, and a job inspector that shows the redacted `C:` / `S:` / `SYS:` wire transcript of every attempt.

---

## Tech stack

| Area | Crates |
| :--- | :--- |
| Async runtime and sockets | `tokio` |
| TLS | `rustls`, `tokio-rustls`, `webpki-roots` |
| Queue and state | `sqlx` (SQLite, WAL) |
| Web | `axum`, `askama`, `tower-http` |
| Utilities | `serde`, `serde_json`, `uuid`, `chrono`, `base64`, `thiserror`, `tracing`, `dotenvy`, `rand` |

## Workspace structure

| Crate | Responsibility |
| :--- | :--- |
| `crates/common` | Shared models, traits, `.env` config loader, error types, AUTH redactor |
| `crates/composer` | Address validation, RFC 2047 encoding, MIME and attachment builder |
| `crates/smtp-transport` | TCP socket, implicit TLS and `STARTTLS` upgrade, reply codec, dot-stuffing |
| `crates/smtp-client` | SMTP state machine, `EHLO`/`HELO`, `AUTH`, session driver and error classification |
| `crates/queue-store` | SQLite schema, claim and lease, lease reaper, backoff, dead-letter queue, queries |
| `crates/worker` | Worker binary, rate limiter, job processor |
| `crates/mock-smtp` | Fault-injecting mock SMTP server |
| `crates/web-server` | REST API, submission policy, dashboard and job inspector |

---

## Getting started

### 1. Prerequisites

- Rust stable toolchain from [rustup.rs](https://rustup.rs/) (the Docker image uses Rust 1.90).
- Optional: Docker with Compose.
- Only for live Gmail delivery: 2-Step Verification on your Google account and a 16-character [App Password](https://support.google.com/accounts/answer/185833).

### 2. Build and test

```bash
git clone https://github.com/kinoss123/SMTP-client.git
cd SMTP-client
cargo test --workspace
```

All 98 tests should pass. They include real-socket transport tests, an end-to-end delivery to the mock server, and HTTP integration tests of the web server. CI runs the same command on every push.

### 3. Local demo with the mock server (no Gmail needed)

Do not create a `.env` for this demo, or make sure its values match the ones below.

```bash
cargo build --workspace

export DATABASE_URL="sqlite://demo.db?mode=rwc" \
       SMTP_HOST=127.0.0.1 SMTP_PORT=2525 SMTP_TLS_MODE=PLAIN SMTP_AUTH_METHOD=NONE

./target/debug/mock-smtp &                    # 127.0.0.1:2525, mode OK
./target/debug/web-server &                   # http://127.0.0.1:8080
WORKER_ID=worker-1 ./target/debug/worker &
WORKER_ID=worker-2 ./target/debug/worker &    # each worker needs its own WORKER_ID
```

Open `http://127.0.0.1:8080` and queue an email, or use the API:

```bash
curl -X POST http://127.0.0.1:8080/api/emails \
  -H 'content-type: application/json' \
  -d '{"from":"me@example.com","to":["you@example.com"],"subject":"Hello","text_body":"Sent over a raw socket"}'
```

The response contains a `job_id`. Open `http://127.0.0.1:8080/jobs/<job_id>` to see the attempts and the SMTP transcript.

### 4. Fault injection

Start more mock servers on other ports and send jobs to them with `"target_port"` in the request (or the Port field in the form):

```bash
MOCK_SMTP_MODE=FAIL_451 MOCK_SMTP_BIND_ADDR=127.0.0.1:2526 ./target/debug/mock-smtp &
```

| `MOCK_SMTP_MODE` | Server behaviour | Expected job result |
| :--- | :--- | :--- |
| `OK` | Accepts the message | `DELIVERED` after 1 attempt |
| `FAIL_421` | `421` on the greeting, then closes | Retried with backoff, then `DEAD_LETTER` |
| `FAIL_451` | `451` after the end of `DATA` | Retried with backoff, then `DEAD_LETTER` |
| `FAIL_550` | `550` on every `RCPT TO` | `DEAD_LETTER` after 1 attempt, no retry |
| `DROP_MID_DATA` | Closes the socket after the final `.` without replying | `AMBIGUOUS_DELIVERY` attempts, then `DEAD_LETTER` |

Set `BACKOFF_BASE_SECS=2 BACKOFF_JITTER_SECS=0 MAX_RETRY_ATTEMPTS=3` on the workers to watch retries happen within a few seconds. A dead-letter job can be requeued with the Retry button or `POST /api/jobs/<job_id>/retry`.

### 5. Live delivery through Gmail

```bash
cp .env.example .env
```

`./setup.sh` performs this step interactively: pick "Gmail", enter the address and App Password, and it writes `.env` with mode 600 (backing up the previous one) before offering to start the stack.

Edit `.env`: set `SMTP_USERNAME` to your Gmail address and `SMTP_PASSWORD` to the App Password. Keep `SMTP_HOST=smtp.gmail.com` with either `SMTP_PORT=587` + `SMTP_TLS_MODE=STARTTLS` or `SMTP_PORT=465` + `SMTP_TLS_MODE=IMPLICIT_TLS`. Then:

```bash
cargo run -p web-server
cargo run -p worker      # in a second terminal
```

The `From` address must be the same as `SMTP_USERNAME`. In the job inspector you should see the TLS handshake, a second `EHLO`, `AUTH PLAIN [REDACTED]` and `235`.

### 6. Docker

```bash
docker compose up --build
```

This starts the web server (`http://127.0.0.1:8080`), one worker and the mock server (`127.0.0.1:2525`) with a shared SQLite volume. `./setup.sh` writes `.env` for the mock, Gmail or another SMTP server and offers to run this command.

- Without a `.env` file, jobs go to the bundled mock server. In the form, keep the "Current default" target: inside Docker the mock is reached as host `mock`, so the "Local mock" preset (`127.0.0.1`) does not work.
- With a `.env` file, its `SMTP_*` values are used, so it must contain real Gmail credentials.
- `docker compose down -v` deletes the queue and transcripts.

---

## Configuration

All settings are environment variables, loaded from `.env` if it exists. See [.env.example](./.env.example) for the full list with defaults.

| Variable | Default | Purpose |
| :--- | :--- | :--- |
| `DATABASE_URL` | `sqlite://smtp_client.db?mode=rwc` | SQLite file shared by all processes |
| `WEB_BIND_ADDR` | `127.0.0.1:8080` | Web server address |
| `SMTP_HOST`, `SMTP_PORT`, `SMTP_TLS_MODE` | `smtp.gmail.com`, `587`, `STARTTLS` | Default delivery target (`STARTTLS`, `IMPLICIT_TLS` or `PLAIN`) |
| `SMTP_AUTH_METHOD` | `PLAIN` | `PLAIN`, `LOGIN`, `XOAUTH2` or `NONE` |
| `SMTP_USERNAME`, `SMTP_PASSWORD`, `SMTP_OAUTH2_TOKEN` | empty | Credentials used by the workers |
| `TIMEOUT_*_SECS` | 15 / 30 / 60 / 30 / 60 / 120 | Connect, greeting, command, `DATA` start, `DATA` block, `DATA` end |
| `WORKER_ID` | `worker-1` | Must be unique per worker process |
| `WORKER_POLL_INTERVAL_MS`, `WORKER_LEASE_SECS`, `WORKER_RATE_LIMIT_PER_MIN` | `1000`, `120`, `30` | Worker pacing |
| `MAX_RETRY_ATTEMPTS`, `BACKOFF_BASE_SECS`, `BACKOFF_MAX_SECS`, `BACKOFF_JITTER_SECS` | `5`, `10`, `300`, `5` | Retry policy: `min(max, base * 2^(k-1)) + random(0..jitter)` seconds |
| `MOCK_SMTP_BIND_ADDR`, `MOCK_SMTP_MODE` | `127.0.0.1:2525`, `OK` | Mock server |

### Web server security settings

The API has no user accounts, and the workers log in with the configured credentials to whatever host a job names. To keep those credentials from being sent to someone else's server, the web server enforces these rules by default:

- Jobs may only target `SMTP_HOST` or a loopback address. Remote targets must use port 25, 465, 587 or `SMTP_PORT`.
- `PLAIN` (no TLS) is only allowed for loopback targets.
- The `From` address must equal `SMTP_USERNAME` (the check is skipped when `SMTP_USERNAME` is empty).
- The server only binds to a loopback address.

| Variable | Effect when set to `1` |
| :--- | :--- |
| `WEB_ALLOW_TARGET_OVERRIDE` | Allows any target host, port and TLS mode. Use only with a trusted relay; `compose.yaml` sets it so that jobs can target the `mock` host. |
| `WEB_ALLOW_ARBITRARY_FROM` | Allows any `From` address |
| `WEB_ALLOW_PUBLIC_BIND` | Allows binding to a non-loopback address |
| `WEB_AUTH_TOKEN` (any value) | Requires HTTP Basic auth, user `admin` (or `WEB_AUTH_USER`) with this token as the password |

A request that breaks one of these rules gets `400 Bad Request` with the reason.

---

## API

| Method and path | Description |
| :--- | :--- |
| `GET /` | Dashboard: metrics, compose form, latest 30 jobs |
| `GET /jobs/:id` | Job inspector: recipients, attempts, transcript |
| `POST /api/emails` | Submit an email as JSON, returns `202` with `job_id` |
| `POST /api/emails/form` | Submit the multipart form (attachments up to 25 MiB), redirects to the job |
| `GET /api/jobs` | Latest 50 jobs (summaries without the message body) |
| `GET /api/jobs/:id` | One job with recipients |
| `GET /api/jobs/:id/transcript` | Redacted transcript of all attempts |
| `POST /api/jobs/:id/retry` | Requeue a `DEAD_LETTER` job (`409` for any other status) |
| `GET /api/metrics` | Job counts per status |

JSON request fields: `from`, `to`, `cc`, `bcc`, `subject`, `text_body`, `html_body`, `attachments` (`filename`, `content_type`, `data` as a byte array), and optional `target_host`, `target_port`, `tls_mode`.

---

## Known limitations

- **Duplicates are possible.** Delivery is at-least-once: a connection lost after the final `.` is retried. A worker that is still sending when its lease expires can also be overtaken by another worker, because the final status update does not check lease ownership. Keep `WORKER_LEASE_SECS` above the total of the SMTP timeouts.
- **One machine.** SQLite allows one writer at a time. With many workers, some claims fail with `database is locked` and are retried on the next poll.
- **Rate limits are per worker.** N workers send up to N × `WORKER_RATE_LIMIT_PER_MIN`.
- **Partial recipient failures.** If some recipients are rejected, the job is still marked `DELIVERED` for the accepted ones, and the rejections are not stored.
- **Long non-ASCII subjects** are encoded as a single RFC 2047 word without line folding, which can exceed SMTP's 1,000-octet line limit.

---

## Team

Distributed Systems course project, 7 members, one crate each. See [TEAM_ASSIGNMENT.md](./TEAM_ASSIGNMENT.md).

## References

- [RFC 5321](https://datatracker.ietf.org/doc/html/rfc5321): Simple Mail Transfer Protocol
- [RFC 5322](https://datatracker.ietf.org/doc/html/rfc5322): Internet Message Format
- [RFC 2045](https://datatracker.ietf.org/doc/html/rfc2045) / [RFC 2047](https://datatracker.ietf.org/doc/html/rfc2047): MIME and non-ASCII headers
- [RFC 3207](https://datatracker.ietf.org/doc/html/rfc3207): SMTP over TLS (`STARTTLS`)
- [RFC 4954](https://datatracker.ietf.org/doc/html/rfc4954): SMTP authentication
- [RFC 6409](https://datatracker.ietf.org/doc/html/rfc6409): Message submission (port 587)
- [RFC 8314](https://datatracker.ietf.org/doc/html/rfc8314): Implicit TLS (port 465)
