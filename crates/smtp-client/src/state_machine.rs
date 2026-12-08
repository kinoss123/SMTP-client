use common::SmtpError;
use std::fmt;

/// Finite State Machine states for an RFC 5321 SMTP client session (TV4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmtpState {
    Disconnected,
    Connected,
    EhloDone,
    TlsActive,
    Authenticated,
    MailFrom,
    RcptTo,
    DataStreaming,
    TxComplete,
    Closed,
}

impl fmt::Display for SmtpState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl SmtpState {
    pub fn transition(self, next: SmtpState, action: &str) -> Result<SmtpState, SmtpError> {
        let valid = matches!(
            (self, next),
            (SmtpState::Disconnected, SmtpState::Connected)
                | (SmtpState::Connected, SmtpState::EhloDone)
                | (SmtpState::EhloDone, SmtpState::TlsActive)
                | (SmtpState::TlsActive, SmtpState::EhloDone)
                | (SmtpState::EhloDone, SmtpState::Authenticated)
                | (SmtpState::EhloDone, SmtpState::MailFrom)
                | (SmtpState::Authenticated, SmtpState::MailFrom)
                | (SmtpState::MailFrom, SmtpState::RcptTo)
                | (SmtpState::RcptTo, SmtpState::RcptTo)
                | (SmtpState::RcptTo, SmtpState::DataStreaming)
                | (SmtpState::DataStreaming, SmtpState::TxComplete)
                | (SmtpState::TxComplete, SmtpState::MailFrom)
                | (_, SmtpState::Closed)
        );

        if valid {
            Ok(next)
        } else {
            Err(SmtpError::InvalidState {
                from: self.to_string(),
                action: action.to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_valid_starttls_flow() {
        let s = SmtpState::Disconnected
            .transition(SmtpState::Connected, "220")
            .unwrap()
            .transition(SmtpState::EhloDone, "EHLO")
            .unwrap()
            .transition(SmtpState::TlsActive, "STARTTLS")
            .unwrap()
            .transition(SmtpState::EhloDone, "EHLO post-TLS")
            .unwrap()
            .transition(SmtpState::Authenticated, "AUTH")
            .unwrap()
            .transition(SmtpState::MailFrom, "MAIL FROM")
            .unwrap()
            .transition(SmtpState::RcptTo, "RCPT TO")
            .unwrap()
            .transition(SmtpState::DataStreaming, "DATA")
            .unwrap()
            .transition(SmtpState::TxComplete, "250 OK")
            .unwrap()
            .transition(SmtpState::Closed, "QUIT")
            .unwrap();
        assert_eq!(s, SmtpState::Closed);
    }

    #[test]
    fn rejects_data_without_rcpt() {
        let err = SmtpState::MailFrom
            .transition(SmtpState::DataStreaming, "DATA")
            .unwrap_err();
        assert!(matches!(err, SmtpError::InvalidState { .. }));
    }
}
