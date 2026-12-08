use common::SmtpReply;

/// Negotiated ESMTP service extensions parsed from an `EHLO` response (RFC 5321 §2.2).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ServerCapabilities {
    pub supports_starttls: bool,
    pub supports_8bitmime: bool,
    pub supports_pipelining: bool,
    pub supports_smtputf8: bool,
    pub max_size: Option<usize>,
    pub auth_mechanisms: Vec<String>,
}

impl ServerCapabilities {
    /// Parses multi-line `250` EHLO response lines (skipping the first greeting line).
    pub fn parse_ehlo(reply: &SmtpReply) -> Self {
        let mut caps = Self::default();

        for line in reply.lines.iter().skip(1) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let mut parts = trimmed.split_whitespace();
            let Some(keyword) = parts.next() else {
                continue;
            };

            match keyword.to_ascii_uppercase().as_str() {
                "STARTTLS" => caps.supports_starttls = true,
                "8BITMIME" => caps.supports_8bitmime = true,
                "PIPELINING" => caps.supports_pipelining = true,
                "SMTPUTF8" => caps.supports_smtputf8 = true,
                "SIZE" => {
                    if let Some(val) = parts.next() {
                        caps.max_size = val.parse::<usize>().ok();
                    }
                }
                "AUTH" => {
                    for mech in parts {
                        caps.auth_mechanisms.push(mech.to_ascii_uppercase());
                    }
                }
                _ => {
                    // Handle servers that send `AUTH=LOGIN PLAIN`
                    if let Some(rest) = keyword.to_ascii_uppercase().strip_prefix("AUTH=") {
                        caps.auth_mechanisms.push(rest.to_string());
                        for mech in parts {
                            caps.auth_mechanisms.push(mech.to_ascii_uppercase());
                        }
                    }
                }
            }
        }

        caps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gmail_ehlo_capabilities() {
        let reply = SmtpReply {
            code: 250,
            lines: vec![
                "smtp.gmail.com at your service".into(),
                "SIZE 35882577".into(),
                "8BITMIME".into(),
                "AUTH LOGIN PLAIN XOAUTH2 PLAIN-CLIENTTOKEN".into(),
                "STARTTLS".into(),
                "SMTPUTF8".into(),
            ],
        };
        let caps = ServerCapabilities::parse_ehlo(&reply);
        assert!(caps.supports_starttls);
        assert!(caps.supports_8bitmime);
        assert!(caps.supports_smtputf8);
        assert_eq!(caps.max_size, Some(35882577));
        assert!(caps.auth_mechanisms.contains(&"PLAIN".to_string()));
        assert!(caps.auth_mechanisms.contains(&"LOGIN".to_string()));
        assert!(caps.auth_mechanisms.contains(&"XOAUTH2".to_string()));
    }
}
