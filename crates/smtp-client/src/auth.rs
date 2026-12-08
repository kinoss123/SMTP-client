use std::time::Duration;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use common::{AuthMethod, SmtpConfig, SmtpError, SmtpTransport, TransportError};

/// Performs SMTP Authentication per RFC 4954 (`PLAIN`, `LOGIN`, or `XOAUTH2`).
pub async fn authenticate<T: SmtpTransport>(
    transport: &mut T,
    config: &SmtpConfig,
) -> Result<(), SmtpError> {
    let cmd_timeout = config.timeouts.command;

    match config.auth_method {
        AuthMethod::None => Ok(()),
        AuthMethod::Plain => auth_plain(transport, &config.username, &config.password, cmd_timeout).await,
        AuthMethod::Login => auth_login(transport, &config.username, &config.password, cmd_timeout).await,
        AuthMethod::XOAuth2 => {
            let token = config.oauth2_token.as_deref().unwrap_or("");
            auth_xoauth2(transport, &config.username, token, cmd_timeout).await
        }
    }
}

async fn auth_plain<T: SmtpTransport>(
    transport: &mut T,
    username: &str,
    password: &str,
    cmd_timeout: Duration,
) -> Result<(), SmtpError> {
    // RFC 4616: base64("\0username\0password")
    let raw = format!("\0{username}\0{password}");
    let encoded = BASE64.encode(raw.as_bytes());
    let cmd = format!("AUTH PLAIN {encoded}");

    transport
        .send_command(&cmd, "AUTH PLAIN", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    let reply = transport
        .read_reply("AUTH PLAIN", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    if reply.code == 235 {
        Ok(())
    } else if reply.is_transient_negative() {
        Err(SmtpError::Transient {
            code: reply.code,
            message: reply.joined_message(),
        })
    } else {
        Err(SmtpError::Permanent {
            code: reply.code,
            message: reply.joined_message(),
        })
    }
}

async fn auth_login<T: SmtpTransport>(
    transport: &mut T,
    username: &str,
    password: &str,
    cmd_timeout: Duration,
) -> Result<(), SmtpError> {
    transport
        .send_command("AUTH LOGIN", "AUTH LOGIN", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    let challenge_user = transport
        .read_reply("AUTH LOGIN user challenge", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;
    if challenge_user.code != 334 {
        return Err(classify_error_reply(challenge_user.code, challenge_user.joined_message()));
    }

    let user_b64 = BASE64.encode(username.as_bytes());
    transport
        .send_command(&user_b64, "AUTH LOGIN username", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    let challenge_pass = transport
        .read_reply("AUTH LOGIN pass challenge", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;
    if challenge_pass.code != 334 {
        return Err(classify_error_reply(challenge_pass.code, challenge_pass.joined_message()));
    }

    let pass_b64 = BASE64.encode(password.as_bytes());
    transport
        .send_command(&pass_b64, "AUTH LOGIN password", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    let reply = transport
        .read_reply("AUTH LOGIN result", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    if reply.code == 235 {
        Ok(())
    } else {
        Err(classify_error_reply(reply.code, reply.joined_message()))
    }
}

async fn auth_xoauth2<T: SmtpTransport>(
    transport: &mut T,
    username: &str,
    access_token: &str,
    cmd_timeout: Duration,
) -> Result<(), SmtpError> {
    // Google XOAUTH2 format: base64("user=" + user + "\x01auth=Bearer " + token + "\x01\x01")
    let raw = format!("user={username}\x01auth=Bearer {access_token}\x01\x01");
    let encoded = BASE64.encode(raw.as_bytes());
    let cmd = format!("AUTH XOAUTH2 {encoded}");

    transport
        .send_command(&cmd, "AUTH XOAUTH2", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    let reply = transport
        .read_reply("AUTH XOAUTH2", cmd_timeout)
        .await
        .map_err(map_transport_to_smtp)?;

    if reply.code == 235 {
        Ok(())
    } else {
        Err(classify_error_reply(reply.code, reply.joined_message()))
    }
}

pub(crate) fn classify_error_reply(code: u16, message: String) -> SmtpError {
    if (400..500).contains(&code) {
        SmtpError::Transient { code, message }
    } else {
        SmtpError::Permanent { code, message }
    }
}

pub(crate) fn map_transport_to_smtp(err: TransportError) -> SmtpError {
    match err {
        // RFC 5321 Section 3.8: treat unexpected connection drop as 451 transient error.
        TransportError::ConnectionDropped { stage } => SmtpError::Transient {
            code: 451,
            message: format!("Connection dropped unexpectedly during '{stage}' (RFC 5321 §3.8 -> 451)"),
        },
        other => SmtpError::Transport(other),
    }
}
