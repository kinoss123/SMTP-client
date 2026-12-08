use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use common::{
    redact_smtp_line, RedactionState, SmtpReply, SmtpTransport, TlsMode, TranscriptDirection,
    TranscriptEntry, TransportError,
};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use crate::codec::read_smtp_reply;
use crate::dot_stuffing::dot_stuff_payload;

/// RFC 5321 §4.5.3.2.5 recommends transferring message content in blocks;
/// 16 KiB keeps each write well below the 1000-octet line limit while bounding
/// the memory held per write call.
const DATA_CHUNK_SIZE: usize = 16 * 1024;

/// Either the plaintext or the TLS session, erased behind one I/O surface.
// The TLS variant is much larger, but exactly one instance exists per
// connection, so an extra allocation and indirection buys nothing here.
#[allow(clippy::large_enum_variant)]
enum StreamState {
    Plain(BufReader<TcpStream>),
    Tls(BufReader<TlsStream<TcpStream>>),
}

impl AsyncRead for StreamState {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            StreamState::Plain(reader) => Pin::new(reader).poll_read(cx, buf),
            StreamState::Tls(reader) => Pin::new(reader).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for StreamState {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            StreamState::Plain(writer) => Pin::new(writer).poll_write(cx, buf),
            StreamState::Tls(writer) => Pin::new(writer).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            StreamState::Plain(writer) => Pin::new(writer).poll_flush(cx),
            StreamState::Tls(writer) => Pin::new(writer).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            StreamState::Plain(writer) => Pin::new(writer).poll_shutdown(cx),
            StreamState::Tls(writer) => Pin::new(writer).poll_shutdown(cx),
        }
    }
}

impl AsyncBufRead for StreamState {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        match self.get_mut() {
            StreamState::Plain(reader) => Pin::new(reader).poll_fill_buf(cx),
            StreamState::Tls(reader) => Pin::new(reader).poll_fill_buf(cx),
        }
    }

    fn consume(self: Pin<&mut Self>, amount: usize) {
        match self.get_mut() {
            StreamState::Plain(reader) => Pin::new(reader).consume(amount),
            StreamState::Tls(reader) => Pin::new(reader).consume(amount),
        }
    }
}

/// Raw TCP + TLS SMTP transport.
///
/// Implements STARTTLS (port 587, RFC 3207) and implicit TLS (port 465,
/// RFC 8314) directly on `tokio::net::TcpStream` and `tokio_rustls`.
pub struct TcpSmtpTransport {
    /// `None` once the socket can no longer be used.
    stream: Option<StreamState>,
    transcript: Vec<TranscriptEntry>,
    seq: i64,
    redaction_state: RedactionState,
}

impl TcpSmtpTransport {
    /// Opens a TCP connection to `host:port`.
    ///
    /// `host` is a hostname or an IP literal without brackets. When `tls_mode`
    /// is [`TlsMode::ImplicitTls`] the TLS handshake starts immediately and is
    /// bounded by `connect_timeout` as well.
    pub async fn connect(
        host: &str,
        port: u16,
        tls_mode: TlsMode,
        connect_timeout: Duration,
    ) -> Result<Self, TransportError> {
        let endpoint = format!("{host}:{port}");
        let tcp = timeout(connect_timeout, TcpStream::connect((host, port)))
            .await
            .map_err(|_| TransportError::Timeout {
                stage: format!("TCP connect to {endpoint}"),
                timeout: connect_timeout,
            })?
            .map_err(|error| TransportError::ConnectFailed(format!("{endpoint}: {error}")))?;

        let mut transport = Self {
            stream: Some(StreamState::Plain(BufReader::new(tcp))),
            transcript: Vec::new(),
            seq: 0,
            redaction_state: RedactionState::default(),
        };

        transport.record(
            TranscriptDirection::System,
            format!("TCP connected to {endpoint} (mode={})", tls_mode.as_str()),
        );

        if tls_mode == TlsMode::ImplicitTls {
            transport.upgrade_to_tls(host, connect_timeout).await?;
        }

        Ok(transport)
    }

    fn build_tls_connector() -> Result<TlsConnector, TransportError> {
        let mut root_store = RootCertStore::empty();
        root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

        // `ring` keeps the build free of aws-lc-rs toolchain requirements. The
        // deprecation only flags the missing post-quantum key exchange, which
        // SMTP submission does not require.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| TransportError::TlsFailed(error.to_string()))?
            .with_root_certificates(root_store)
            .with_no_client_auth();

        Ok(TlsConnector::from(Arc::new(config)))
    }

    fn record(&mut self, direction: TranscriptDirection, content: String) {
        self.seq += 1;
        self.transcript.push(TranscriptEntry {
            sequence_no: self.seq,
            direction,
            content,
            timestamp: Utc::now(),
        });
    }

    fn stream_mut(&mut self) -> Result<&mut StreamState, TransportError> {
        self.stream.as_mut().ok_or(TransportError::ConnectionClosed)
    }
}

fn parse_tls_server_name(server_name: &str) -> Result<ServerName<'static>, TransportError> {
    if let Ok(ip) = server_name.parse::<std::net::IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }

    ServerName::try_from(server_name.to_string()).map_err(|error| {
        TransportError::TlsFailed(format!("Invalid TLS server name '{server_name}': {error}"))
    })
}

#[async_trait]
impl SmtpTransport for TcpSmtpTransport {
    async fn read_reply(
        &mut self,
        stage: &str,
        cmd_timeout: Duration,
    ) -> Result<SmtpReply, TransportError> {
        let (reply, raw_lines) = read_smtp_reply(self.stream_mut()?, stage, cmd_timeout).await?;

        for line in raw_lines {
            self.record(TranscriptDirection::Server, line);
        }

        Ok(reply)
    }

    async fn send_command(
        &mut self,
        command: &str,
        stage: &str,
        cmd_timeout: Duration,
    ) -> Result<(), TransportError> {
        let command = command.trim_end_matches(['\r', '\n']);
        if command.bytes().any(|byte| byte == b'\r' || byte == b'\n') {
            return Err(TransportError::ProtocolError(
                "SMTP command contains an embedded CR or LF".into(),
            ));
        }

        let wire = format!("{command}\r\n");
        let stream = self.stream_mut()?;

        timeout(cmd_timeout, async {
            stream.write_all(wire.as_bytes()).await?;
            stream.flush().await
        })
        .await
        .map_err(|_| TransportError::Timeout {
            stage: stage.to_string(),
            timeout: cmd_timeout,
        })?
        .map_err(TransportError::Io)?;

        let redacted = redact_smtp_line(command, &mut self.redaction_state);
        self.record(TranscriptDirection::Client, redacted);

        Ok(())
    }

    async fn send_data_payload(
        &mut self,
        raw_payload: &str,
        block_timeout: Duration,
    ) -> Result<(), TransportError> {
        let stuffed = dot_stuff_payload(raw_payload);
        let stuffed_len = stuffed.len();
        let stream = self.stream_mut()?;

        for chunk in stuffed.chunks(DATA_CHUNK_SIZE) {
            timeout(block_timeout, stream.write_all(chunk))
                .await
                .map_err(|_| TransportError::Timeout {
                    stage: "DATA block write".into(),
                    timeout: block_timeout,
                })?
                .map_err(TransportError::Io)?;
        }

        timeout(block_timeout, stream.flush())
            .await
            .map_err(|_| TransportError::Timeout {
                stage: "DATA flush".into(),
                timeout: block_timeout,
            })?
            .map_err(TransportError::Io)?;

        self.record(
            TranscriptDirection::Client,
            format!("[DATA payload: {stuffed_len} bytes after dot-stuffing]"),
        );

        Ok(())
    }

    async fn upgrade_to_tls(
        &mut self,
        server_name: &str,
        handshake_timeout: Duration,
    ) -> Result<(), TransportError> {
        if self.is_tls() {
            return Ok(());
        }

        let connector = Self::build_tls_connector()?;
        let dns_name = parse_tls_server_name(server_name)?;

        let previous = self.stream.take().ok_or(TransportError::ConnectionClosed)?;
        let reader = match previous {
            StreamState::Plain(reader) => reader,
            StreamState::Tls(reader) => {
                self.stream = Some(StreamState::Tls(reader));
                return Ok(());
            }
        };

        if !reader.buffer().is_empty() {
            self.stream = Some(StreamState::Plain(reader));
            return Err(TransportError::ProtocolError(
                "Server sent data before the TLS handshake started".into(),
            ));
        }

        let tls_stream = timeout(
            handshake_timeout,
            connector.connect(dns_name, reader.into_inner()),
        )
        .await
        .map_err(|_| TransportError::Timeout {
            stage: format!("TLS handshake with {server_name}"),
            timeout: handshake_timeout,
        })?
        .map_err(|error| TransportError::TlsFailed(error.to_string()))?;

        self.stream = Some(StreamState::Tls(BufReader::new(tls_stream)));
        self.record(
            TranscriptDirection::System,
            format!("TLS handshake established with {server_name} (verified)"),
        );

        Ok(())
    }

    fn is_tls(&self) -> bool {
        matches!(self.stream, Some(StreamState::Tls(_)))
    }

    fn take_transcript(&mut self) -> Vec<TranscriptEntry> {
        std::mem::take(&mut self.transcript)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};
    use tokio::net::TcpListener;

    async fn start_server() -> (TcpListener, u16) {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind loopback listener");
        let port = listener.local_addr().expect("local addr").port();
        (listener, port)
    }

    #[tokio::test]
    async fn sends_command_and_records_transcript() {
        let (listener, port) = start_server().await;
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept client");
            let mut reader = BufReader::new(socket);
            let mut command = String::new();
            reader.read_line(&mut command).await.expect("read command");
            reader
                .get_mut()
                .write_all(b"250 OK\r\n")
                .await
                .expect("write reply");
            command
        });

        let mut transport =
            TcpSmtpTransport::connect("127.0.0.1", port, TlsMode::Plain, Duration::from_secs(2))
                .await
                .expect("connect");

        transport
            .send_command("EHLO example.com", "EHLO", Duration::from_secs(2))
            .await
            .expect("send command");
        let reply = transport
            .read_reply("EHLO", Duration::from_secs(2))
            .await
            .expect("read reply");

        assert_eq!(reply.code, 250);
        assert_eq!(server.await.expect("server task"), "EHLO example.com\r\n");

        let transcript = transport.take_transcript();
        assert!(transcript.iter().any(|entry| {
            entry.direction == TranscriptDirection::Client && entry.content == "EHLO example.com"
        }));
        assert!(transcript.iter().any(|entry| {
            entry.direction == TranscriptDirection::Server && entry.content == "250 OK"
        }));
    }

    #[tokio::test]
    async fn rejects_command_with_embedded_line_break() {
        let (listener, port) = start_server().await;
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept client");
            let mut reader = BufReader::new(socket);
            let mut received = vec![0u8; 64];
            let read = reader.read(&mut received).await.expect("read bytes");
            read
        });

        let mut transport =
            TcpSmtpTransport::connect("127.0.0.1", port, TlsMode::Plain, Duration::from_secs(2))
                .await
                .expect("connect");

        let error = transport
            .send_command(
                "EHLO example.com\r\nMAIL FROM:<attacker@example.com>",
                "EHLO",
                Duration::from_secs(2),
            )
            .await
            .expect_err("command with CRLF must be rejected");

        assert!(matches!(error, TransportError::ProtocolError(_)));
        assert!(transport
            .take_transcript()
            .iter()
            .all(|entry| entry.direction != TranscriptDirection::Client));

        drop(transport);
        assert_eq!(server.await.expect("server task"), 0);
    }

    #[tokio::test]
    async fn streams_dot_stuffed_payload() {
        let expected = "Subject: hi\r\n\r\n..single dot\r\n.\r\n";
        let expected_len = expected.len();
        let expected_for_assert = expected.to_string();

        let (listener, port) = start_server().await;
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept client");
            let mut received = vec![0u8; expected_len];
            socket
                .read_exact(&mut received)
                .await
                .expect("read payload");
            String::from_utf8(received).expect("utf-8 payload")
        });

        let mut transport =
            TcpSmtpTransport::connect("127.0.0.1", port, TlsMode::Plain, Duration::from_secs(2))
                .await
                .expect("connect");

        transport
            .send_data_payload("Subject: hi\r\n\r\n.single dot\r\n", Duration::from_secs(2))
            .await
            .expect("send payload");

        assert_eq!(server.await.expect("server task"), expected_for_assert);
        assert!(transport.take_transcript().iter().any(|entry| {
            entry.direction == TranscriptDirection::Client
                && entry.content.starts_with("[DATA payload:")
        }));
    }

    #[tokio::test]
    async fn connects_to_ipv6_loopback_literal() {
        let Ok(listener) = TcpListener::bind(("::1", 0)).await else {
            return;
        };
        let port = listener.local_addr().expect("local addr").port();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept client");
            socket
                .write_all(b"220 ready\r\n")
                .await
                .expect("write greeting");
        });

        let mut transport =
            TcpSmtpTransport::connect("::1", port, TlsMode::Plain, Duration::from_secs(2))
                .await
                .expect("connect over IPv6");
        let reply = transport
            .read_reply("GREETING", Duration::from_secs(2))
            .await
            .expect("read greeting");

        assert_eq!(reply.code, 220);
        server.await.expect("server task");
    }

    #[tokio::test]
    async fn closes_connection_after_failed_tls_handshake() {
        let (listener, port) = start_server().await;
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.expect("accept client");
            let mut reader = BufReader::new(socket);
            let mut command = String::new();
            reader.read_line(&mut command).await.expect("read command");
            reader
                .get_mut()
                .write_all(b"220 Ready to start TLS\r\n")
                .await
                .expect("write reply");
            // Let the client consume the reply before the fake record arrives,
            // so the bytes are not read ahead into the client's buffer.
            tokio::time::sleep(Duration::from_millis(50)).await;
            reader
                .get_mut()
                .write_all(b"this is not a TLS record\r\n")
                .await
                .expect("write garbage");
            command
        });

        let mut transport =
            TcpSmtpTransport::connect("127.0.0.1", port, TlsMode::Plain, Duration::from_secs(2))
                .await
                .expect("connect");
        transport
            .send_command("STARTTLS", "STARTTLS", Duration::from_secs(2))
            .await
            .expect("send STARTTLS");
        let reply = transport
            .read_reply("STARTTLS", Duration::from_secs(2))
            .await
            .expect("read reply");
        assert_eq!(reply.code, 220);

        let handshake_error = transport
            .upgrade_to_tls("example.com", Duration::from_secs(5))
            .await
            .expect_err("handshake against a non-TLS peer must fail");
        assert!(matches!(
            handshake_error,
            TransportError::TlsFailed(_) | TransportError::Timeout { .. }
        ));

        let error = transport
            .send_command("NOOP", "NOOP", Duration::from_secs(1))
            .await
            .expect_err("transport must be closed after a failed upgrade");
        assert!(matches!(error, TransportError::ConnectionClosed));
        assert_eq!(server.await.expect("server task"), "STARTTLS\r\n");
    }

    #[test]
    fn builds_tls_server_name_from_ipv4_literal() {
        assert!(matches!(
            parse_tls_server_name("192.0.2.1"),
            Ok(ServerName::IpAddress(_))
        ));
    }

    #[test]
    fn builds_tls_server_name_from_ipv6_literal() {
        assert!(matches!(
            parse_tls_server_name("::1"),
            Ok(ServerName::IpAddress(_))
        ));
    }

    #[test]
    fn builds_tls_server_name_from_dns_name() {
        assert!(matches!(
            parse_tls_server_name("smtp.example.com"),
            Ok(ServerName::DnsName(_))
        ));
    }

    #[test]
    fn rejects_invalid_tls_server_name() {
        assert!(matches!(
            parse_tls_server_name("smtp example com"),
            Err(TransportError::TlsFailed(_))
        ));
    }

    #[tokio::test]
    async fn reports_connection_closed_after_socket_is_dropped() {
        let mut transport = TcpSmtpTransport {
            stream: None,
            transcript: Vec::new(),
            seq: 0,
            redaction_state: RedactionState::default(),
        };

        let error = transport
            .send_command("NOOP", "NOOP", Duration::from_secs(1))
            .await
            .expect_err("closed transport must reject commands");

        assert!(matches!(error, TransportError::ConnectionClosed));
    }
}
