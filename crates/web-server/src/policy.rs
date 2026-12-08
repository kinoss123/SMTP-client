use std::net::{IpAddr, SocketAddr};

use common::{AppConfig, TlsMode};

use crate::env_flag;

/// Gmail (and most MSAs) reject messages with more than 100 envelope recipients.
pub const MAX_RECIPIENTS: usize = 100;

/// Maximum size of the composed RFC 5322 message, *after* Base64/MIME expansion.
/// Gmail's documented limit is 25 MB; the composer's 20 MiB raw-attachment cap alone
/// becomes ~26.7 MiB once encoded, so the check has to happen here.
pub const MAX_MESSAGE_BYTES: usize = 25 * 1000 * 1000;

/// Final connection parameters for one job, after policy checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub tls_mode: TlsMode,
}

/// Submission-side policy enforced at the HTTP boundary.
///
/// The worker authenticates to whatever host a job names, using the process-wide
/// `SMTP_*` credentials. If the web server let an anonymous submitter choose
/// `target_host`, that submitter could point a job at their own server with
/// `tls_mode=PLAIN` and receive the credentials in `AUTH PLAIN`. This struct is the
/// allow-list that prevents that.
#[derive(Debug, Clone)]
pub struct SubmissionPolicy {
    default_host: String,
    default_port: u16,
    default_tls: TlsMode,
    /// `WEB_ALLOW_TARGET_OVERRIDE=1` restores the old "any host/port" behaviour.
    allow_target_override: bool,
    /// The configured account (`SMTP_USERNAME`).
    account: String,
    /// `WEB_ALLOW_ARBITRARY_FROM=1` allows a `From:` other than `SMTP_USERNAME`.
    allow_arbitrary_from: bool,
}

impl SubmissionPolicy {
    /// Policy with the safety flags off. Used by tests and by [`Self::from_env`].
    pub fn new(
        default_host: impl Into<String>,
        default_port: u16,
        default_tls: TlsMode,
        account: impl Into<String>,
    ) -> Self {
        Self {
            default_host: default_host.into(),
            default_port,
            default_tls,
            allow_target_override: false,
            account: account.into().trim().to_string(),
            allow_arbitrary_from: false,
        }
    }

    pub fn from_env(config: &AppConfig) -> Self {
        let mut policy = Self::new(
            config.smtp.host.clone(),
            config.smtp.port,
            config.smtp.tls_mode,
            config.smtp.username.clone(),
        );
        policy.allow_target_override = env_flag("WEB_ALLOW_TARGET_OVERRIDE");
        policy.allow_arbitrary_from = env_flag("WEB_ALLOW_ARBITRARY_FROM");
        policy
    }

    /// Validates a per-request target override and resolves it against the defaults.
    pub fn resolve_target(
        &self,
        host: Option<&str>,
        port: Option<u16>,
        tls_mode: Option<TlsMode>,
    ) -> Result<Target, String> {
        let host = host
            .map(str::trim)
            .filter(|h| !h.is_empty())
            .unwrap_or(&self.default_host);

        if !is_valid_host(host) {
            return Err(format!(
                "target host '{host}' is not a valid hostname or IP address"
            ));
        }

        let port = port.unwrap_or(self.default_port);
        if port == 0 {
            return Err("target port 0 is not a valid SMTP port".to_string());
        }

        let host_is_default = host.eq_ignore_ascii_case(&self.default_host);
        let host_is_loopback = is_loopback_host(host);

        if !(self.allow_target_override || host_is_default || host_is_loopback) {
            return Err(format!(
                "target host '{host}' is not allowed; use '{}' or a loopback address \
                 (set WEB_ALLOW_TARGET_OVERRIDE=1 to allow arbitrary targets)",
                self.default_host
            ));
        }

        if !self.allow_target_override
            && !host_is_loopback
            && !matches!(port, 25 | 465 | 587)
            && port != self.default_port
        {
            return Err(format!(
                "target port {port} is not an SMTP submission port (25, 465, 587)"
            ));
        }

        let tls_mode = tls_mode.unwrap_or(self.default_tls);
        if !self.allow_target_override && !host_is_loopback && tls_mode == TlsMode::Plain {
            return Err(
                "TLS mode PLAIN is only allowed for loopback targets, because the SMTP \
                 password would otherwise cross the network in cleartext; use STARTTLS or \
                 IMPLICIT_TLS (or set WEB_ALLOW_TARGET_OVERRIDE=1 for a trusted lab relay)"
                    .to_string(),
            );
        }

        Ok(Target {
            host: host.to_string(),
            port,
            tls_mode,
        })
    }

    /// The `From:` address must be the account this process authenticates as,
    /// unless arbitrary senders were explicitly enabled.
    pub fn check_sender(&self, from: &str) -> Result<(), String> {
        if self.allow_arbitrary_from || self.account.is_empty() {
            return Ok(());
        }
        if from.trim().eq_ignore_ascii_case(&self.account) {
            return Ok(());
        }
        Err(format!(
            "From address '{}' does not match the configured account '{}' \
             (set WEB_ALLOW_ARBITRARY_FROM=1 to send as other senders)",
            from.trim(),
            self.account
        ))
    }
}

/// `localhost`, `*.localhost`, `127.0.0.0/8`, `::1` and IPv4-mapped loopback.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

/// Parses `WEB_BIND_ADDR`-style values (`127.0.0.1:8080`, `[::1]:8080`, `localhost:8080`).
pub fn is_loopback_bind(bind: &str) -> bool {
    let bind = bind.trim();
    if let Ok(addr) = bind.parse::<SocketAddr>() {
        return addr.ip().is_loopback();
    }
    let host = match bind.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => host,
        _ => bind,
    };
    is_loopback_host(host)
}

fn is_valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 255
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> SubmissionPolicy {
        SubmissionPolicy {
            default_host: "smtp.gmail.com".into(),
            default_port: 587,
            default_tls: TlsMode::StartTls,
            allow_target_override: false,
            account: "me@gmail.com".into(),
            allow_arbitrary_from: false,
        }
    }

    #[test]
    fn detects_loopback_targets() {
        for host in [
            "localhost",
            "127.0.0.1",
            "127.9.9.9",
            "::1",
            "[::1]",
            "app.localhost",
        ] {
            assert!(is_loopback_host(host), "{host} should be loopback");
        }
        for host in [
            "smtp.gmail.com",
            "10.0.0.1",
            "169.254.169.254",
            "0.0.0.0",
            "example.com",
        ] {
            assert!(!is_loopback_host(host), "{host} should not be loopback");
        }
    }

    #[test]
    fn accepts_the_configured_target() {
        let target = policy()
            .resolve_target(
                Some("smtp.gmail.com"),
                Some(465),
                Some(TlsMode::ImplicitTls),
            )
            .unwrap();
        assert_eq!(target.port, 465);
        assert_eq!(target.tls_mode, TlsMode::ImplicitTls);
    }

    #[test]
    fn defaults_are_used_when_nothing_is_supplied() {
        let target = policy().resolve_target(None, None, None).unwrap();
        assert_eq!(target.host, "smtp.gmail.com");
        assert_eq!(target.port, 587);
        assert_eq!(target.tls_mode, TlsMode::StartTls);
    }

    #[test]
    fn rejects_an_arbitrary_remote_target() {
        // This is the credential-exfiltration request from the review.
        let err = policy()
            .resolve_target(Some("attacker.example"), Some(25), Some(TlsMode::Plain))
            .unwrap_err();
        assert!(err.contains("not allowed"), "{err}");
    }

    #[test]
    fn allows_loopback_targets_for_the_mock_server() {
        let target = policy()
            .resolve_target(Some("127.0.0.1"), Some(2525), Some(TlsMode::Plain))
            .unwrap();
        assert_eq!(target.port, 2525);
        assert_eq!(target.tls_mode, TlsMode::Plain);
    }

    #[test]
    fn refuses_plaintext_to_a_remote_host() {
        let err = policy()
            .resolve_target(Some("smtp.gmail.com"), Some(587), Some(TlsMode::Plain))
            .unwrap_err();
        assert!(err.contains("PLAIN"), "{err}");
    }

    #[test]
    fn override_flag_restores_arbitrary_targets() {
        let mut p = policy();
        p.allow_target_override = true;
        let target = p
            .resolve_target(Some("attacker.example"), Some(25), Some(TlsMode::Plain))
            .unwrap();
        assert_eq!(target.host, "attacker.example");
    }

    #[test]
    fn rejects_malformed_hosts_and_ports() {
        let p = policy();
        assert!(p
            .resolve_target(Some("smtp gmail.com"), None, None)
            .is_err());
        assert!(p
            .resolve_target(Some("smtp.gmail.com/../etc"), None, None)
            .is_err());
        assert!(p.resolve_target(Some("127.0.0.1"), Some(0), None).is_err());
    }

    #[test]
    fn sender_must_match_the_configured_account() {
        let p = policy();
        assert!(p.check_sender("me@gmail.com").is_ok());
        assert!(p.check_sender("ME@GMAIL.COM").is_ok());
        assert!(p.check_sender("someone-else@example.com").is_err());
    }

    #[test]
    fn sender_check_can_be_disabled() {
        let mut p = policy();
        p.allow_arbitrary_from = true;
        assert!(p.check_sender("someone-else@example.com").is_ok());
    }

    #[test]
    fn empty_account_disables_the_sender_check() {
        let mut p = policy();
        p.account = String::new();
        assert!(p.check_sender("anyone@example.com").is_ok());
    }

    #[test]
    fn recognises_loopback_bind_addresses() {
        assert!(is_loopback_bind("127.0.0.1:8080"));
        assert!(is_loopback_bind("[::1]:8080"));
        assert!(is_loopback_bind("localhost:8080"));
        assert!(!is_loopback_bind("0.0.0.0:8080"));
        assert!(!is_loopback_bind("192.168.1.10:8080"));
    }
}
