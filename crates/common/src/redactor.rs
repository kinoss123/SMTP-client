/// Tracks how many following client lines still carry authentication secrets.
///
/// `AUTH LOGIN` sends the username and password in separate lines after the
/// command itself (RFC 4954 §4), so masking the `AUTH` line alone would leak
/// both credentials into the transcript.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RedactionState {
    /// Number of following client lines that still carry credentials.
    pub redact_next_client_lines: u8,
}

const REDACTED: &str = "[REDACTED]";

/// Masks the credentials of one client command line before it is stored in a
/// transcript.
///
/// `AUTH PLAIN` and `AUTH XOAUTH2` carry the credential in the same line as the
/// mechanism; `AUTH LOGIN` carries it in the following client lines, which this
/// state tracks so they are masked as well.
pub fn redact_smtp_line(line: &str, state: &mut RedactionState) -> String {
    let trimmed = line.trim_end_matches(['\r', '\n']);

    if state.redact_next_client_lines > 0 {
        state.redact_next_client_lines -= 1;
        if trimmed == "*" {
            state.redact_next_client_lines = 0;
            return trimmed.to_string();
        }
        return REDACTED.to_string();
    }

    let mut parts = trimmed.splitn(3, ' ');
    let Some(verb) = parts.next() else {
        return trimmed.to_string();
    };
    if !verb.eq_ignore_ascii_case("AUTH") {
        return trimmed.to_string();
    }

    let Some(mechanism) = parts.next() else {
        return trimmed.to_string();
    };
    let has_credential = parts.next().is_some();
    if mechanism.eq_ignore_ascii_case("LOGIN") {
        state.redact_next_client_lines = if has_credential { 1 } else { 2 };
    }

    if has_credential {
        format!("AUTH {mechanism} {REDACTED}")
    } else {
        format!("AUTH {mechanism}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_auth_plain_initial_response() {
        let mut state = RedactionState::default();
        let redacted = redact_smtp_line("AUTH PLAIN dGVzdAB0ZXN0AHRlc3Q=", &mut state);

        assert_eq!(redacted, "AUTH PLAIN [REDACTED]");
    }

    #[test]
    fn masks_auth_xoauth2_bearer_token() {
        let mut state = RedactionState::default();
        let redacted = redact_smtp_line("AUTH XOAUTH2 dXNlcj11c2VyQGV4YW1wbGUuY29t", &mut state);

        assert_eq!(redacted, "AUTH XOAUTH2 [REDACTED]");
    }

    #[test]
    fn masks_username_and_password_lines_after_auth_login() {
        let mut state = RedactionState::default();
        assert_eq!(redact_smtp_line("AUTH LOGIN", &mut state), "AUTH LOGIN");
        assert_eq!(
            redact_smtp_line("dXNlckBleGFtcGxlLmNvbQ==", &mut state),
            "[REDACTED]"
        );
        assert_eq!(redact_smtp_line("c2VjcmV0", &mut state), "[REDACTED]");
        assert_eq!(
            redact_smtp_line("MAIL FROM:<user@example.com>", &mut state),
            "MAIL FROM:<user@example.com>"
        );
    }

    #[test]
    fn masks_single_password_line_after_auth_login_with_username() {
        let mut state = RedactionState::default();
        assert_eq!(
            redact_smtp_line("AUTH LOGIN dXNlckBleGFtcGxlLmNvbQ==", &mut state),
            "AUTH LOGIN [REDACTED]"
        );
        assert_eq!(redact_smtp_line("c2VjcmV0", &mut state), "[REDACTED]");
        assert_eq!(redact_smtp_line("QUIT", &mut state), "QUIT");
    }

    #[test]
    fn keeps_abort_line_and_clears_pending_masking() {
        let mut state = RedactionState::default();
        let _ = redact_smtp_line("AUTH LOGIN", &mut state);

        assert_eq!(redact_smtp_line("*", &mut state), "*");
        assert_eq!(redact_smtp_line("QUIT", &mut state), "QUIT");
    }

    #[test]
    fn leaves_unrelated_commands_untouched() {
        let mut state = RedactionState::default();

        assert_eq!(
            redact_smtp_line("MAIL FROM:<sender@example.com>", &mut state),
            "MAIL FROM:<sender@example.com>"
        );
        assert_eq!(redact_smtp_line("RSET", &mut state), "RSET");
    }

    #[test]
    fn accepts_lowercase_verb_and_keeps_mechanism_spelling() {
        let mut state = RedactionState::default();

        assert_eq!(
            redact_smtp_line("auth plain dGVzdAB0ZXN0AHRlc3Q=", &mut state),
            "AUTH plain [REDACTED]"
        );
    }
}
