use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tracing::{info, warn};

/// Fault-injection modes for testing Distributed Systems retry/DLQ/recovery (TV6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockMode {
    /// Normal RFC 5321 acceptance (`250 OK`).
    Ok,
    /// Returns `421 Service not available` on greeting (transient -> retry).
    Fail421,
    /// Returns `451 Local error` after `DATA` termination (transient -> retry).
    Fail451,
    /// Returns `550 User unknown` on `RCPT TO` (permanent -> DLQ).
    Fail550,
    /// Abruptly closes TCP socket after receiving `<CRLF>.<CRLF>` (ambiguous delivery test).
    DropMidData,
}

impl MockMode {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "FAIL_421" | "421" => MockMode::Fail421,
            "FAIL_451" | "451" => MockMode::Fail451,
            "FAIL_550" | "550" => MockMode::Fail550,
            "DROP_MID_DATA" | "DROP" => MockMode::DropMidData,
            _ => MockMode::Ok,
        }
    }
}

/// Runs the fault-injecting Mock SMTP server on the given `TcpListener`.
pub async fn serve_mock_smtp(listener: TcpListener, mode: MockMode) -> anyhow::Result<()> {
    let mode = Arc::new(mode);
    loop {
        let (stream, peer) = listener.accept().await?;
        let m = *mode;
        tokio::spawn(async move {
            info!(%peer, ?m, "Mock SMTP accepted TCP connection");
            if let Err(e) = handle_client(stream, m).await {
                warn!(%peer, error = %e, "Mock SMTP connection ended with error");
            }
        });
    }
}

async fn handle_client(stream: TcpStream, mode: MockMode) -> anyhow::Result<()> {
    let mut reader = BufReader::new(stream);

    if mode == MockMode::Fail421 {
        reader
            .get_mut()
            .write_all(b"421 4.7.0 Mock SMTP service temporarily unavailable\r\n")
            .await?;
        return Ok(());
    }

    reader
        .get_mut()
        .write_all(b"220 mock-smtp.local ESMTP Fault-Injection Server ready\r\n")
        .await?;

    let mut in_data = false;
    let mut waiting_auth_login_step = 0u8;

    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await?;
        if n == 0 {
            break;
        }

        if in_data {
            if line == ".\r\n" || line == ".\n" {
                in_data = false;
                match mode {
                    MockMode::DropMidData => {
                        // Drop socket abruptly without sending 250 OK.
                        return Ok(());
                    }
                    MockMode::Fail451 => {
                        reader
                            .get_mut()
                            .write_all(b"451 4.3.0 Requested action aborted: simulated local error\r\n")
                            .await?;
                    }
                    _ => {
                        reader
                            .get_mut()
                            .write_all(b"250 2.0.0 OK queued as mock-msg-001\r\n")
                            .await?;
                    }
                }
            }
            continue;
        }

        if waiting_auth_login_step == 1 {
            waiting_auth_login_step = 2;
            reader.get_mut().write_all(b"334 UGFzc3dvcmQ6\r\n").await?;
            continue;
        } else if waiting_auth_login_step == 2 {
            waiting_auth_login_step = 0;
            reader
                .get_mut()
                .write_all(b"235 2.7.0 Authentication successful\r\n")
                .await?;
            continue;
        }

        let trimmed = line.trim_end_matches(['\r', '\n']);
        let upper = trimmed.to_ascii_uppercase();

        if upper.starts_with("EHLO ") || upper == "EHLO" {
            reader
                .get_mut()
                .write_all(
                    b"250-mock-smtp.local Hello\r\n250-SIZE 35882577\r\n250-8BITMIME\r\n250 AUTH PLAIN LOGIN XOAUTH2\r\n",
                )
                .await?;
        } else if upper.starts_with("HELO ") {
            reader
                .get_mut()
                .write_all(b"250 mock-smtp.local Hello\r\n")
                .await?;
        } else if upper.starts_with("AUTH PLAIN ") || upper.starts_with("AUTH XOAUTH2 ") {
            reader
                .get_mut()
                .write_all(b"235 2.7.0 Authentication successful\r\n")
                .await?;
        } else if upper == "AUTH LOGIN" {
            waiting_auth_login_step = 1;
            reader.get_mut().write_all(b"334 VXNlcm5hbWU6\r\n").await?;
        } else if upper.starts_with("MAIL FROM:") {
            reader.get_mut().write_all(b"250 2.1.0 OK\r\n").await?;
        } else if upper.starts_with("RCPT TO:") {
            if mode == MockMode::Fail550 {
                reader
                    .get_mut()
                    .write_all(b"550 5.1.1 The email account does not exist (simulated)\r\n")
                    .await?;
            } else {
                reader.get_mut().write_all(b"250 2.1.5 OK\r\n").await?;
            }
        } else if upper == "DATA" {
            in_data = true;
            reader
                .get_mut()
                .write_all(b"354 End data with <CR><LF>.<CR><LF>\r\n")
                .await?;
        } else if upper == "RSET" || upper == "NOOP" {
            reader.get_mut().write_all(b"250 2.0.0 OK\r\n").await?;
        } else if upper == "QUIT" {
            reader
                .get_mut()
                .write_all(b"221 2.0.0 mock-smtp.local closing connection\r\n")
                .await?;
            break;
        } else {
            reader
                .get_mut()
                .write_all(b"500 5.5.1 Command unrecognized\r\n")
                .await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::{AuthMethod, EmailRequest, MessageComposer, SmtpClient, SmtpConfig, TlsMode};
    use composer::Rfc5322Composer;
    use smtp_client::SocketSmtpClient;

    #[tokio::test]
    async fn end_to_end_socket_delivery_to_mock_smtp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = serve_mock_smtp(listener, MockMode::Ok).await;
        });

        let req = EmailRequest {
            from: "student@gmail.com".into(),
            to: vec!["prof@university.edu".into()],
            cc: vec![],
            bcc: vec!["hidden@university.edu".into()],
            subject: "Kiểm thử End-to-End Socket SMTP".into(),
            text_body: "Line 1\n.Leading dot line\nDone.".into(),
            html_body: Some("<p>HTML body</p>".into()),
            attachments: vec![],
            target_host: None,
            target_port: None,
            tls_mode: None,
        };
        let composed = Rfc5322Composer::new().compose(&req).unwrap();
        let rcpts: Vec<String> = composed.recipients.iter().map(|r| r.address.clone()).collect();

        let cfg = SmtpConfig {
            host: "127.0.0.1".into(),
            port,
            tls_mode: TlsMode::Plain,
            auth_method: AuthMethod::Plain,
            username: "student@gmail.com".into(),
            password: "super-secret-app-password".into(),
            ..SmtpConfig::default()
        };

        let res = SocketSmtpClient::new()
            .deliver(&cfg, &composed.envelope_from, &rcpts, &composed.raw_payload)
            .await
            .unwrap();

        assert_eq!(res.smtp_reply_code, 250);
        assert_eq!(res.accepted_recipients.len(), 2);
        // Verify credential redaction in recorded socket transcript!
        assert!(res
            .transcript
            .iter()
            .any(|t| t.content == "AUTH PLAIN [REDACTED]"));
        assert!(!res
            .transcript
            .iter()
            .any(|t| t.content.contains("super-secret-app-password")));
    }
}
