use async_trait::async_trait;
use common::{
    AuthMethod, DeliveryResult, SmtpClient, SmtpConfig, SmtpError, SmtpTransport, TlsMode,
    TranscriptEntry,
};
use smtp_transport::TcpSmtpTransport;

use crate::auth::{authenticate, classify_error_reply, map_transport_to_smtp};
use crate::ehlo::ServerCapabilities;
use crate::state_machine::SmtpState;

/// Production Socket-based SMTP Client implementing `common::SmtpClient` (TV4).
#[derive(Debug, Default, Clone)]
pub struct SocketSmtpClient;

impl SocketSmtpClient {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl SmtpClient for SocketSmtpClient {
    async fn deliver(
        &self,
        config: &SmtpConfig,
        envelope_from: &str,
        recipients: &[String],
        raw_payload: &str,
    ) -> Result<DeliveryResult, (SmtpError, Vec<TranscriptEntry>)> {
        let mut transport = match TcpSmtpTransport::connect(
            &config.host,
            config.port,
            config.tls_mode,
            config.timeouts.connect,
        )
        .await
        {
            Ok(t) => t,
            Err(e) => return Err((map_transport_to_smtp(e), Vec::new())),
        };

        deliver_with_transport(&mut transport, config, envelope_from, recipients, raw_payload).await
    }
}

/// Core RFC 5321 session driver over any `SmtpTransport` (live socket or mock transport).
pub async fn deliver_with_transport<T: SmtpTransport>(
    transport: &mut T,
    config: &SmtpConfig,
    envelope_from: &str,
    recipients: &[String],
    raw_payload: &str,
) -> Result<DeliveryResult, (SmtpError, Vec<TranscriptEntry>)> {
    let outcome = run_session(transport, config, envelope_from, recipients, raw_payload).await;
    let transcript = transport.take_transcript();

    match outcome {
        Ok(mut res) => {
            res.transcript = transcript;
            Ok(res)
        }
        Err(err) => Err((err, transcript)),
    }
}

async fn run_session<T: SmtpTransport>(
    transport: &mut T,
    config: &SmtpConfig,
    envelope_from: &str,
    recipients: &[String],
    raw_payload: &str,
) -> Result<DeliveryResult, SmtpError> {
    let mut state = SmtpState::Disconnected;
    let timeouts = &config.timeouts;

    // 1. Read initial 220 Greeting (RFC 5321 §3.1).
    let greeting = transport
        .read_reply("GREETING", timeouts.greeting)
        .await
        .map_err(map_transport_to_smtp)?;

    if greeting.code == 554 {
        // RFC 5321 §3.1: server rejecting session with 554 still waits for QUIT.
        let _ = send_quit(transport, timeouts.command).await;
        return Err(SmtpError::Permanent {
            code: 554,
            message: greeting.joined_message(),
        });
    }
    if greeting.code != 220 {
        return Err(classify_error_reply(greeting.code, greeting.joined_message()));
    }
    state = state.transition(SmtpState::Connected, "220 Greeting")?;

    // 2. Send EHLO (with HELO fallback per RFC 5321 §2.2.1).
    let mut caps = send_ehlo_or_helo(transport, &config.client_domain, timeouts.command).await?;
    state = state.transition(SmtpState::EhloDone, "EHLO")?;

    // 3. Upgrade to TLS via STARTTLS when configured on Port 587 (RFC 3207).
    if config.tls_mode == TlsMode::StartTls && !transport.is_tls() {
        if !caps.supports_starttls {
            let _ = send_quit(transport, timeouts.command).await;
            return Err(SmtpError::Permanent {
                code: 502,
                message: "Server did not advertise STARTTLS capability".into(),
            });
        }

        transport
            .send_command("STARTTLS", "STARTTLS", timeouts.command)
            .await
            .map_err(map_transport_to_smtp)?;
        let tls_reply = transport
            .read_reply("STARTTLS", timeouts.command)
            .await
            .map_err(map_transport_to_smtp)?;

        if tls_reply.code != 220 {
            return Err(classify_error_reply(tls_reply.code, tls_reply.joined_message()));
        }

        transport
            .upgrade_to_tls(&config.host, timeouts.connect)
            .await
            .map_err(map_transport_to_smtp)?;
        state = state.transition(SmtpState::TlsActive, "STARTTLS upgrade")?;

        // RFC 3207 §4.2: discard old EHLO capabilities and re-issue EHLO over encrypted channel.
        caps = send_ehlo_or_helo(transport, &config.client_domain, timeouts.command).await?;
        state = state.transition(SmtpState::EhloDone, "EHLO post-TLS")?;
    }

    // Check advertised SIZE limit if present (RFC 1870 / RFC 5321 §4.5.3.1.7).
    if let Some(max_size) = caps.max_size {
        if raw_payload.len() > max_size {
            let _ = send_quit(transport, timeouts.command).await;
            return Err(SmtpError::Permanent {
                code: 552,
                message: format!(
                    "Message size ({} bytes) exceeds server SIZE limit ({max_size} bytes)",
                    raw_payload.len()
                ),
            });
        }
    }

    // 4. Authenticate if configured (RFC 4954).
    if config.auth_method != AuthMethod::None {
        authenticate(transport, config).await?;
        state = state.transition(SmtpState::Authenticated, "AUTH")?;
    }

    // 5. Mail Transaction (RFC 5321 §3.3): MAIL FROM -> RCPT TO -> DATA.
    let mail_cmd = format!("MAIL FROM:<{envelope_from}>");
    transport
        .send_command(&mail_cmd, "MAIL FROM", timeouts.command)
        .await
        .map_err(map_transport_to_smtp)?;
    let mail_reply = transport
        .read_reply("MAIL FROM", timeouts.command)
        .await
        .map_err(map_transport_to_smtp)?;
    if !mail_reply.is_positive_completion() {
        let _ = send_rset_and_quit(transport, timeouts.command).await;
        return Err(classify_error_reply(mail_reply.code, mail_reply.joined_message()));
    }
    state = state.transition(SmtpState::MailFrom, "MAIL FROM")?;

    let mut accepted_recipients = Vec::new();
    let mut rejected_recipients = Vec::new();

    for rcpt in recipients {
        let rcpt_cmd = format!("RCPT TO:<{rcpt}>");
        transport
            .send_command(&rcpt_cmd, "RCPT TO", timeouts.command)
            .await
            .map_err(map_transport_to_smtp)?;
        let rcpt_reply = transport
            .read_reply("RCPT TO", timeouts.command)
            .await
            .map_err(map_transport_to_smtp)?;

        if rcpt_reply.code == 250 || rcpt_reply.code == 251 {
            accepted_recipients.push(rcpt.clone());
            state = state.transition(SmtpState::RcptTo, "RCPT TO")?;
        } else if rcpt_reply.code == 452 {
            // RFC 5321 §4.5.3.1.10: server recipient buffer full (transient).
            rejected_recipients.push((rcpt.clone(), rcpt_reply.code, rcpt_reply.joined_message()));
            break;
        } else {
            rejected_recipients.push((rcpt.clone(), rcpt_reply.code, rcpt_reply.joined_message()));
        }
    }

    if accepted_recipients.is_empty() {
        let (code, msg) = rejected_recipients
            .first()
            .map(|(_, c, m)| (*c, m.clone()))
            .unwrap_or((554, "No valid recipients".into()));
        let _ = send_rset_and_quit(transport, timeouts.command).await;
        return Err(classify_error_reply(code, msg));
    }

    // 6. DATA initiation (`354`) & Dot-Stuffed Payload Streaming.
    transport
        .send_command("DATA", "DATA initiation", timeouts.data_init)
        .await
        .map_err(map_transport_to_smtp)?;
    let data_init_reply = transport
        .read_reply("DATA initiation", timeouts.data_init)
        .await
        .map_err(map_transport_to_smtp)?;

    if data_init_reply.code != 354 {
        let _ = send_rset_and_quit(transport, timeouts.command).await;
        return Err(classify_error_reply(
            data_init_reply.code,
            data_init_reply.joined_message(),
        ));
    }
    state = state.transition(SmtpState::DataStreaming, "DATA 354")?;

    transport
        .send_data_payload(raw_payload, timeouts.data_block)
        .await
        .map_err(map_transport_to_smtp)?;

    // RFC 5321 §4.5.3.2.6 & §6.1: timeout/drop AFTER `<CRLF>.<CRLF>` is ambiguous!
    let data_term_reply = match transport
        .read_reply("DATA termination", timeouts.data_termination)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return Err(SmtpError::AmbiguousDelivery {
                reason: format!("Lost connection or timed out awaiting final 250 OK after <CRLF>.<CRLF>: {e}"),
            });
        }
    };

    if !data_term_reply.is_positive_completion() {
        let _ = send_quit(transport, timeouts.command).await;
        return Err(classify_error_reply(
            data_term_reply.code,
            data_term_reply.joined_message(),
        ));
    }
    state = state.transition(SmtpState::TxComplete, "DATA 250 OK")?;

    // 7. Graceful termination via QUIT (RFC 5321 §3.8).
    let _ = send_quit(transport, timeouts.command).await;
    let _ = state.transition(SmtpState::Closed, "QUIT")?;

    Ok(DeliveryResult {
        smtp_reply_code: data_term_reply.code,
        smtp_reply_message: data_term_reply.joined_message(),
        transcript: Vec::new(),
        accepted_recipients,
        rejected_recipients,
    })
}

async fn send_ehlo_or_helo<T: SmtpTransport>(
    transport: &mut T,
    client_domain: &str,
    cmd_timeout: std::time::Duration,
) -> Result<ServerCapabilities, SmtpError> {
    let ehlo_cmd = format!("EHLO {client_domain}");
    transport
        .send_command(&ehlo_cmd, "EHLO", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;
    let reply = transport
        .read_reply("EHLO", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    if reply.is_positive_completion() {
        return Ok(ServerCapabilities::parse_ehlo(&reply));
    }

    // Fallback to HELO if server doesn't support EHLO (500 or 502).
    if reply.code == 500 || reply.code == 502 {
        let helo_cmd = format!("HELO {client_domain}");
        transport
            .send_command(&helo_cmd, "HELO", cmd_timeout)
            .await
            .map_err(map_transport_to_smtp)?;
        let helo_reply = transport
            .read_reply("HELO", cmd_timeout)
            .await
            .map_err(map_transport_to_smtp)?;
        if helo_reply.is_positive_completion() {
            return Ok(ServerCapabilities::default());
        }
        return Err(classify_error_reply(helo_reply.code, helo_reply.joined_message()));
    }

    Err(classify_error_reply(reply.code, reply.joined_message()))
}

async fn send_quit<T: SmtpTransport>(
    transport: &mut T,
    cmd_timeout: std::time::Duration,
) -> Result<(), SmtpError> {
    let _ = transport.send_command("QUIT", "QUIT", cmd_timeout).await;
    let _ = transport.read_reply("QUIT", cmd_timeout).await;
    Ok(())
}

async fn send_rset_and_quit<T: SmtpTransport>(
    transport: &mut T,
    cmd_timeout: std::time::Duration,
) -> Result<(), SmtpError> {
    let _ = transport.send_command("RSET", "RSET", cmd_timeout).await;
    let _ = transport.read_reply("RSET", cmd_timeout).await;
    send_quit(transport, cmd_timeout).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::{SmtpReply, TransportError};
    use std::collections::VecDeque;
    use std::time::Duration;

    struct MockTransport {
        replies: VecDeque<Result<SmtpReply, TransportError>>,
        commands: Vec<String>,
        tls: bool,
    }

    impl MockTransport {
        fn new(replies: Vec<Result<SmtpReply, TransportError>>) -> Self {
            Self {
                replies: replies.into(),
                commands: Vec::new(),
                tls: false,
            }
        }
    }

    #[async_trait]
    impl SmtpTransport for MockTransport {
        async fn read_reply(
            &mut self,
            stage: &str,
            _timeout: Duration,
        ) -> Result<SmtpReply, TransportError> {
            self.replies
                .pop_front()
                .unwrap_or_else(|| Err(TransportError::ConnectionDropped { stage: stage.into() }))
        }

        async fn send_command(
            &mut self,
            command: &str,
            _stage: &str,
            _timeout: Duration,
        ) -> Result<(), TransportError> {
            self.commands.push(command.to_string());
            Ok(())
        }

        async fn send_data_payload(
            &mut self,
            _raw_payload: &str,
            _block_timeout: Duration,
        ) -> Result<(), TransportError> {
            self.commands.push("[DATA]".into());
            Ok(())
        }

        async fn upgrade_to_tls(
            &mut self,
            _server_name: &str,
            _timeout: Duration,
        ) -> Result<(), TransportError> {
            self.tls = true;
            Ok(())
        }

        fn is_tls(&self) -> bool {
            self.tls
        }

        fn take_transcript(&mut self) -> Vec<TranscriptEntry> {
            Vec::new()
        }
    }

    fn ok(code: u16, lines: &[&str]) -> Result<SmtpReply, TransportError> {
        Ok(SmtpReply {
            code,
            lines: lines.iter().map(|s| s.to_string()).collect(),
        })
    }

    #[tokio::test]
    async fn full_starttls_auth_plain_delivery_succeeds() {
        let mut mock = MockTransport::new(vec![
            ok(220, &["smtp.gmail.com ESMTP"]),
            ok(250, &["smtp.gmail.com", "STARTTLS", "SIZE 35882577"]),
            ok(220, &["2.0.0 Ready to start TLS"]),
            ok(250, &["smtp.gmail.com", "AUTH PLAIN LOGIN", "SIZE 35882577"]),
            ok(235, &["2.7.0 Accepted"]),
            ok(250, &["2.1.0 OK"]),
            ok(250, &["2.1.5 OK"]),
            ok(354, &["Go ahead"]),
            ok(250, &["2.0.0 OK id=abc123"]),
            ok(221, &["2.0.0 closing"]),
        ]);

        let cfg = SmtpConfig {
            username: "alice@gmail.com".into(),
            password: "app-pass".into(),
            ..SmtpConfig::default()
        };

        let res = deliver_with_transport(
            &mut mock,
            &cfg,
            "alice@gmail.com",
            &["bob@example.com".into()],
            "Subject: Hi\r\n\r\nHello",
        )
        .await
        .unwrap();

        assert_eq!(res.smtp_reply_code, 250);
        assert!(mock.tls);
        assert_eq!(mock.commands[0], "EHLO smtp-client.local");
        assert_eq!(mock.commands[1], "STARTTLS");
        assert_eq!(mock.commands[2], "EHLO smtp-client.local");
        assert!(mock.commands[3].starts_with("AUTH PLAIN "));
    }

    #[tokio::test]
    async fn treats_421_as_retryable_transient_error() {
        let mut mock = MockTransport::new(vec![ok(421, &["Service not available"])]);
        let cfg = SmtpConfig::default();
        let (err, _) = deliver_with_transport(
            &mut mock,
            &cfg,
            "a@gmail.com",
            &["b@example.com".into()],
            "Hello",
        )
        .await
        .unwrap_err();
        assert!(err.is_retryable());
        assert_eq!(err.smtp_code(), Some(421));
    }

    #[tokio::test]
    async fn treats_550_as_permanent_error() {
        let mut mock = MockTransport::new(vec![
            ok(220, &["mock ESMTP"]),
            ok(250, &["mock"]),
            ok(250, &["OK"]),
            ok(550, &["5.1.1 User unknown"]),
            ok(250, &["RSET OK"]),
            ok(221, &["Bye"]),
        ]);
        let cfg = SmtpConfig {
            tls_mode: TlsMode::Plain,
            auth_method: AuthMethod::None,
            ..SmtpConfig::default()
        };

        let (err, _) = deliver_with_transport(
            &mut mock,
            &cfg,
            "a@gmail.com",
            &["nobody@example.com".into()],
            "Hello",
        )
        .await
        .unwrap_err();
        assert!(!err.is_retryable());
        assert_eq!(err.smtp_code(), Some(550));
    }

    #[tokio::test]
    async fn treats_drop_after_data_termination_as_ambiguous() {
        let mut mock = MockTransport::new(vec![
            ok(220, &["mock ESMTP"]),
            ok(250, &["mock"]),
            ok(250, &["OK"]),
            ok(250, &["OK"]),
            ok(354, &["Go ahead"]),
            Err(TransportError::ConnectionDropped {
                stage: "DATA termination".into(),
            }),
        ]);
        let cfg = SmtpConfig {
            tls_mode: TlsMode::Plain,
            auth_method: AuthMethod::None,
            ..SmtpConfig::default()
        };

        let (err, _) = deliver_with_transport(
            &mut mock,
            &cfg,
            "a@gmail.com",
            &["bob@example.com".into()],
            "Hello",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, SmtpError::AmbiguousDelivery { .. }));
    }
}
