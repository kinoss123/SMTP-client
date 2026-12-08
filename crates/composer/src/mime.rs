use chrono::Utc;
use common::{ComposedEmail, ComposerError, EmailRequest, RecipientInput, RecipientType};
use uuid::Uuid;

use crate::encoder::{encode_base64_wrapped, encode_header_utf8};

/// Builds a full RFC 5322 + MIME (RFC 2045) payload from a validated `EmailRequest`.
///
/// Key RFC guarantees:
/// - `Bcc` recipients are included in `ComposedEmail.recipients` (for SMTP `RCPT TO`)
///   but strictly omitted from the RFC 5322 header section (RFC 5321 §7.2).
/// - All lines use `<CRLF>` (`\r\n`) and stay below 1000 octets (RFC 5321 §4.5.3.1.6).
pub fn build_composed_email(req: &EmailRequest) -> Result<ComposedEmail, ComposerError> {
    let from = req.from.trim().to_string();
    let domain = from.split('@').nth(1).unwrap_or("localhost");
    let message_id = format!("<{}@{}>", Uuid::new_v4(), domain);
    let date_header = Utc::now().to_rfc2822();

    let mut recipients = Vec::new();
    for addr in &req.to {
        recipients.push(RecipientInput {
            address: addr.trim().to_string(),
            recipient_type: RecipientType::To,
        });
    }
    for addr in &req.cc {
        recipients.push(RecipientInput {
            address: addr.trim().to_string(),
            recipient_type: RecipientType::Cc,
        });
    }
    for addr in &req.bcc {
        recipients.push(RecipientInput {
            address: addr.trim().to_string(),
            recipient_type: RecipientType::Bcc,
        });
    }

    let mut raw = String::new();
    raw.push_str(&format!("From: <{from}>\r\n"));
    if !req.to.is_empty() {
        let to_list = req
            .to
            .iter()
            .map(|a| format!("<{}>", a.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        raw.push_str(&format!("To: {to_list}\r\n"));
    }
    if !req.cc.is_empty() {
        let cc_list = req
            .cc
            .iter()
            .map(|a| format!("<{}>", a.trim()))
            .collect::<Vec<_>>()
            .join(", ");
        raw.push_str(&format!("Cc: {cc_list}\r\n"));
    }
    // Note: Bcc is intentionally NOT written to headers (RFC 5321 Section 7.2).

    raw.push_str(&format!(
        "Subject: {}\r\n",
        encode_header_utf8(&req.subject)
    ));
    raw.push_str(&format!("Date: {date_header}\r\n"));
    raw.push_str(&format!("Message-ID: {message_id}\r\n"));
    raw.push_str("MIME-Version: 1.0\r\n");

    let has_html = req
        .html_body
        .as_ref()
        .map(|h| !h.trim().is_empty())
        .unwrap_or(false);
    let has_attachments = !req.attachments.is_empty();

    if has_attachments {
        let mixed_boundary = format!("----=_Mixed_{}", Uuid::new_v4().simple());
        raw.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{mixed_boundary}\"\r\n\r\n"
        ));
        raw.push_str(&format!("--{mixed_boundary}\r\n"));
        append_body_part(&mut raw, &req.text_body, req.html_body.as_deref(), has_html);
        raw.push_str("\r\n");

        for att in &req.attachments {
            let safe_name = encode_header_utf8(&att.filename);
            raw.push_str(&format!("--{mixed_boundary}\r\n"));
            raw.push_str(&format!(
                "Content-Type: {}; name=\"{safe_name}\"\r\n",
                att.content_type
            ));
            raw.push_str(&format!(
                "Content-Disposition: attachment; filename=\"{safe_name}\"\r\n"
            ));
            raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
            raw.push_str(&encode_base64_wrapped(&att.data));
            raw.push_str("\r\n");
        }
        raw.push_str(&format!("--{mixed_boundary}--\r\n"));
    } else {
        append_body_part(&mut raw, &req.text_body, req.html_body.as_deref(), has_html);
        raw.push_str("\r\n");
    }

    Ok(ComposedEmail {
        message_id,
        envelope_from: from,
        recipients,
        subject: req.subject.clone(),
        raw_payload: raw,
    })
}

fn append_body_part(raw: &mut String, text_body: &str, html_body: Option<&str>, has_html: bool) {
    if has_html {
        let alt_boundary = format!("----=_Alt_{}", Uuid::new_v4().simple());
        raw.push_str(&format!(
            "Content-Type: multipart/alternative; boundary=\"{alt_boundary}\"\r\n\r\n"
        ));

        raw.push_str(&format!("--{alt_boundary}\r\n"));
        raw.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        raw.push_str(&encode_base64_wrapped(text_body.as_bytes()));
        raw.push_str("\r\n");

        raw.push_str(&format!("--{alt_boundary}\r\n"));
        raw.push_str("Content-Type: text/html; charset=\"UTF-8\"\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        raw.push_str(&encode_base64_wrapped(
            html_body.unwrap_or_default().as_bytes(),
        ));
        raw.push_str("\r\n");

        raw.push_str(&format!("--{alt_boundary}--"));
    } else {
        raw.push_str("Content-Type: text/plain; charset=\"UTF-8\"\r\n");
        raw.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        raw.push_str(&encode_base64_wrapped(text_body.as_bytes()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rfc5322Composer;
    use common::{Attachment, MessageComposer};

    #[test]
    fn bcc_is_in_envelope_but_hidden_from_headers() {
        let composer = Rfc5322Composer::new();
        let req = EmailRequest {
            from: "sender@gmail.com".into(),
            to: vec!["to@example.com".into()],
            cc: vec!["cc@example.com".into()],
            bcc: vec!["secret-bcc@example.com".into()],
            subject: "Xin chào Distributed Systems".into(),
            text_body: "Nội dung tiếng Việt".into(),
            html_body: Some("<h1>Xin chào</h1>".into()),
            attachments: vec![Attachment {
                filename: "report.txt".into(),
                content_type: "text/plain".into(),
                data: b"RFC 5321 attachment data".to_vec(),
            }],
            target_host: None,
            target_port: None,
            tls_mode: None,
        };

        let composed = composer.compose(&req).unwrap();
        assert_eq!(composed.recipients.len(), 3);
        assert!(composed
            .recipients
            .iter()
            .any(|r| r.address == "secret-bcc@example.com" && r.recipient_type == RecipientType::Bcc));
        assert!(!composed.raw_payload.contains("secret-bcc@example.com"));
        assert!(composed.raw_payload.contains("multipart/mixed"));
        assert!(composed.raw_payload.contains("multipart/alternative"));
        assert!(composed.raw_payload.contains("=?UTF-8?B?"));
    }
}
