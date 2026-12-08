use std::time::Duration;

use common::{SmtpReply, TransportError};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};
use tokio::time::timeout;

/// Maximum number of lines accepted in a single multi-line reply.
pub const MAX_REPLY_LINES: usize = 256;

/// Maximum number of bytes accepted in a single multi-line reply.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;

/// Parses a single SMTP reply line into `(code, is_multiline_continuation, text)`.
///
/// Format per RFC 5321 §4.2:
/// - `XYZ-text` is a continuation line (`is_continuation = true`)
/// - `XYZ text` or `XYZ` is the final line (`is_continuation = false`)
pub fn parse_reply_line(line: &str) -> Result<(u16, bool, String), TransportError> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let bytes = trimmed.as_bytes();

    if bytes.len() < 3 {
        return Err(TransportError::ProtocolError(format!(
            "SMTP reply line shorter than a reply code: {trimmed:?}"
        )));
    }

    if !bytes[..3].iter().all(u8::is_ascii_digit) {
        return Err(TransportError::ProtocolError(format!(
            "SMTP reply does not start with a 3-digit code: {trimmed:?}"
        )));
    }

    // The first three bytes are ASCII digits, so this slice is a char boundary.
    let code = trimmed[..3].parse::<u16>().map_err(|error| {
        TransportError::ProtocolError(format!("Invalid SMTP reply code in {trimmed:?}: {error}"))
    })?;

    match bytes.get(3) {
        None => Ok((code, false, String::new())),
        // The separator is ASCII, so byte index 4 is a char boundary.
        Some(b'-') => Ok((code, true, trimmed[4..].to_string())),
        Some(b' ') => Ok((code, false, trimmed[4..].to_string())),
        Some(other) => Err(TransportError::ProtocolError(format!(
            "Unexpected byte {other:#04x} after SMTP reply code in {trimmed:?}"
        ))),
    }
}

/// Reads a complete single-line or multi-line SMTP reply from a buffered
/// reader, enforcing a per-command timeout and bounded reply size.
pub async fn read_smtp_reply<R>(
    reader: &mut R,
    stage: &str,
    cmd_timeout: Duration,
) -> Result<(SmtpReply, Vec<String>), TransportError>
where
    R: AsyncBufRead + Unpin,
{
    timeout(cmd_timeout, async {
        let mut lines = Vec::new();
        let mut raw_lines = Vec::new();
        let mut expected_code: Option<u16> = None;
        let mut total_bytes = 0usize;

        loop {
            if raw_lines.len() >= MAX_REPLY_LINES {
                return Err(TransportError::ProtocolError(format!(
                    "SMTP reply exceeds {MAX_REPLY_LINES} lines"
                )));
            }

            let mut buffer = Vec::new();
            let bytes_read = reader.read_until(b'\n', &mut buffer).await?;
            if bytes_read == 0 {
                return Err(TransportError::ConnectionDropped {
                    stage: stage.to_string(),
                });
            }

            total_bytes += bytes_read;
            if total_bytes > MAX_REPLY_BYTES {
                return Err(TransportError::ProtocolError(format!(
                    "SMTP reply exceeds {MAX_REPLY_BYTES} bytes"
                )));
            }

            let line = std::str::from_utf8(&buffer).map_err(|_| {
                TransportError::ProtocolError(format!(
                    "SMTP reply line is not valid UTF-8: {:?}",
                    String::from_utf8_lossy(&buffer)
                ))
            })?;
            let trimmed = line.trim_end_matches(['\r', '\n']);

            let (code, is_continuation, text) = parse_reply_line(trimmed)?;
            if let Some(previous) = expected_code {
                if code != previous {
                    return Err(TransportError::ProtocolError(format!(
                        "Mismatched multi-line reply code: expected {previous}, got {code}"
                    )));
                }
            } else {
                expected_code = Some(code);
            }

            raw_lines.push(trimmed.to_string());
            lines.push(text);
            if !is_continuation {
                return Ok((SmtpReply { code, lines }, raw_lines));
            }
        }
    })
    .await
    .map_err(|_| TransportError::Timeout {
        stage: stage.to_string(),
        timeout: cmd_timeout,
    })?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, BufReader};

    async fn reply_from(bytes: &'static [u8]) -> Result<(SmtpReply, Vec<String>), TransportError> {
        let (mut server, client) = tokio::io::duplex(MAX_REPLY_BYTES + 1024);
        tokio::spawn(async move {
            let _ = server.write_all(bytes).await;
        });

        let mut reader = BufReader::new(client);
        read_smtp_reply(&mut reader, "EHLO", Duration::from_secs(2)).await
    }

    #[test]
    fn parses_single_line_reply_with_text() {
        assert_eq!(
            parse_reply_line("250 OK\r\n").unwrap(),
            (250, false, "OK".to_string())
        );
    }

    #[test]
    fn parses_bare_code_without_text() {
        assert_eq!(
            parse_reply_line("250\r\n").unwrap(),
            (250, false, String::new())
        );
    }

    #[test]
    fn parses_continuation_line() {
        assert_eq!(
            parse_reply_line("250-SIZE 35882577").unwrap(),
            (250, true, "SIZE 35882577".to_string())
        );
    }

    #[test]
    fn rejects_line_shorter_than_reply_code() {
        assert!(matches!(
            parse_reply_line("25\r\n"),
            Err(TransportError::ProtocolError(_))
        ));
    }

    #[test]
    fn rejects_non_numeric_reply_code() {
        assert!(matches!(
            parse_reply_line("2x0 OK"),
            Err(TransportError::ProtocolError(_))
        ));
    }

    #[test]
    fn rejects_unexpected_separator() {
        assert!(matches!(
            parse_reply_line("250_OK"),
            Err(TransportError::ProtocolError(_))
        ));
    }

    #[test]
    fn does_not_panic_on_multibyte_reply_line() {
        assert!(matches!(
            parse_reply_line("ééé"),
            Err(TransportError::ProtocolError(_))
        ));
    }

    #[tokio::test]
    async fn parses_multiline_reply() {
        let (reply, raw) = reply_from(
            b"250-smtp.gmail.com at your service\r\n250-SIZE 35882577\r\n250-STARTTLS\r\n250 SMTPUTF8\r\n",
        )
        .await
        .unwrap();

        assert_eq!(reply.code, 250);
        assert_eq!(reply.lines.len(), 4);
        assert_eq!(raw.len(), 4);
        assert_eq!(reply.lines[2], "STARTTLS");
        assert_eq!(reply.lines[3], "SMTPUTF8");
    }

    #[tokio::test]
    async fn rejects_mismatched_multiline_reply_code() {
        let error = reply_from(b"250-STARTTLS\r\n251 SMTPUTF8\r\n")
            .await
            .unwrap_err();

        assert!(matches!(error, TransportError::ProtocolError(_)));
    }

    #[tokio::test]
    async fn reports_connection_dropped_on_eof() {
        let (server, client) = tokio::io::duplex(64);
        drop(server);
        let mut reader = BufReader::new(client);

        let error = read_smtp_reply(&mut reader, "GREETING", Duration::from_secs(2))
            .await
            .unwrap_err();

        assert!(matches!(
            error,
            TransportError::ConnectionDropped { ref stage } if stage == "GREETING"
        ));
    }

    #[tokio::test]
    async fn rejects_reply_line_that_is_not_valid_utf8() {
        let error = reply_from(b"250 \xFF\xFE\r\n").await.unwrap_err();

        assert!(matches!(error, TransportError::ProtocolError(_)));
    }

    #[tokio::test]
    async fn enforces_per_command_timeout() {
        let (_server, client) = tokio::io::duplex(64);
        let mut reader = BufReader::new(client);

        let error = read_smtp_reply(&mut reader, "GREETING", Duration::from_millis(50))
            .await
            .unwrap_err();

        assert!(matches!(error, TransportError::Timeout { .. }));
    }

    #[tokio::test]
    async fn rejects_reply_with_too_many_lines() {
        let mut bytes = Vec::new();
        for _ in 0..=MAX_REPLY_LINES {
            bytes.extend_from_slice(b"250-extension\r\n");
        }
        bytes.extend_from_slice(b"250 done\r\n");
        let bytes: &'static [u8] = bytes.leak();

        assert!(matches!(
            reply_from(bytes).await,
            Err(TransportError::ProtocolError(_))
        ));
    }

    #[tokio::test]
    async fn rejects_reply_with_excessive_size() {
        let mut bytes = Vec::with_capacity(MAX_REPLY_BYTES + 8);
        bytes.extend_from_slice(b"250 ");
        bytes.resize(MAX_REPLY_BYTES, b'x');
        bytes.extend_from_slice(b"\r\n");
        let bytes: &'static [u8] = bytes.leak();

        assert!(matches!(
            reply_from(bytes).await,
            Err(TransportError::ProtocolError(_))
        ));
    }
}
