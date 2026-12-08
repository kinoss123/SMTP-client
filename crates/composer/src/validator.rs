use common::{ComposerError, EmailRequest};

/// RFC 5321 Section 4.5.3.1 size limits (in octets).
pub const MAX_LOCAL_PART_LEN: usize = 64;
pub const MAX_DOMAIN_LEN: usize = 255;
pub const MAX_PATH_LEN: usize = 256;
/// Gmail's practical message limit (~25 MB raw / encoded).
pub const MAX_TOTAL_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// Checks for bare CR or LF characters to prevent CRLF Header Injection.
pub fn reject_crlf(field: &str, value: &str) -> Result<(), ComposerError> {
    if value.contains('\r') || value.contains('\n') {
        return Err(ComposerError::HeaderInjection {
            field: field.to_string(),
        });
    }
    Ok(())
}

/// Validates a single mailbox address against RFC 5321 §2.3.11 & §4.5.3.1.
pub fn validate_email_address(field: &str, raw: &str) -> Result<String, ComposerError> {
    reject_crlf(field, raw)?;
    let addr = raw.trim();

    if addr.is_empty() {
        return Err(ComposerError::InvalidAddress {
            address: addr.to_string(),
            reason: "address is empty".to_string(),
        });
    }

    // Total path length including angle brackets `<local@domain>` <= 256 octets.
    let path_len = addr.len() + 2;
    if path_len > MAX_PATH_LEN {
        return Err(ComposerError::SizeLimitExceeded {
            field: format!("{field} path"),
            actual: path_len,
            max: MAX_PATH_LEN,
        });
    }

    let parts: Vec<&str> = addr.split('@').collect();
    if parts.len() != 2 {
        return Err(ComposerError::InvalidAddress {
            address: addr.to_string(),
            reason: "must contain exactly one '@' separator".to_string(),
        });
    }

    let (local, domain) = (parts[0], parts[1]);

    if local.is_empty() || local.len() > MAX_LOCAL_PART_LEN {
        return Err(ComposerError::SizeLimitExceeded {
            field: format!("{field} local-part"),
            actual: local.len(),
            max: MAX_LOCAL_PART_LEN,
        });
    }

    if domain.is_empty() || domain.len() > MAX_DOMAIN_LEN {
        return Err(ComposerError::SizeLimitExceeded {
            field: format!("{field} domain"),
            actual: domain.len(),
            max: MAX_DOMAIN_LEN,
        });
    }

    if !domain.contains('.') || domain.starts_with('.') || domain.ends_with('.') {
        return Err(ComposerError::InvalidAddress {
            address: addr.to_string(),
            reason: "domain must be a valid FQDN (e.g. gmail.com)".to_string(),
        });
    }

    if !addr.is_ascii() || addr.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(ComposerError::InvalidAddress {
            address: addr.to_string(),
            reason: "contains invalid whitespace, control, or non-ASCII characters".to_string(),
        });
    }

    Ok(addr.to_string())
}

/// Validates an entire `EmailRequest` before MIME composition.
pub fn validate_email_request(req: &EmailRequest) -> Result<(), ComposerError> {
    validate_email_address("from", &req.from)?;
    reject_crlf("subject", &req.subject)?;

    let total_recipients = req.to.len() + req.cc.len() + req.bcc.len();
    if total_recipients == 0 {
        return Err(ComposerError::NoRecipients);
    }

    for addr in &req.to {
        validate_email_address("to", addr)?;
    }
    for addr in &req.cc {
        validate_email_address("cc", addr)?;
    }
    for addr in &req.bcc {
        validate_email_address("bcc", addr)?;
    }

    let mut total_attachment_bytes = 0usize;
    for att in &req.attachments {
        reject_crlf("attachment.filename", &att.filename)?;
        reject_crlf("attachment.content_type", &att.content_type)?;
        total_attachment_bytes = total_attachment_bytes.saturating_add(att.data.len());
    }

    if total_attachment_bytes > MAX_TOTAL_ATTACHMENT_BYTES {
        return Err(ComposerError::SizeLimitExceeded {
            field: "attachments".to_string(),
            actual: total_attachment_bytes,
            max: MAX_TOTAL_ATTACHMENT_BYTES,
        });
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_crlf_injection_in_subject() {
        let req = EmailRequest {
            from: "alice@gmail.com".into(),
            to: vec!["bob@example.com".into()],
            cc: vec![],
            bcc: vec![],
            subject: "Hello\r\nBcc: evil@attacker.com".into(),
            text_body: "test".into(),
            html_body: None,
            attachments: vec![],
            target_host: None,
            target_port: None,
            tls_mode: None,
        };
        let err = validate_email_request(&req).unwrap_err();
        assert!(matches!(err, ComposerError::HeaderInjection { .. }));
    }

    #[test]
    fn enforces_local_part_64_octet_limit() {
        let long_local = format!("{}@example.com", "a".repeat(65));
        let err = validate_email_address("to", &long_local).unwrap_err();
        assert!(matches!(err, ComposerError::SizeLimitExceeded { .. }));
    }

    #[test]
    fn rejects_no_recipients() {
        let req = EmailRequest {
            from: "alice@gmail.com".into(),
            to: vec![],
            cc: vec![],
            bcc: vec![],
            subject: "Test".into(),
            text_body: "hi".into(),
            html_body: None,
            attachments: vec![],
            target_host: None,
            target_port: None,
            tls_mode: None,
        };
        assert!(matches!(
            validate_email_request(&req),
            Err(ComposerError::NoRecipients)
        ));
    }
}
