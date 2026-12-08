pub mod encoder;
pub mod mime;
pub mod validator;

use common::{ComposedEmail, ComposerError, EmailRequest, MessageComposer};

/// Default RFC 5322 & MIME message composer (TV2).
#[derive(Debug, Default, Clone)]
pub struct Rfc5322Composer;

impl Rfc5322Composer {
    pub fn new() -> Self {
        Self
    }
}

impl MessageComposer for Rfc5322Composer {
    fn compose(&self, req: &EmailRequest) -> Result<ComposedEmail, ComposerError> {
        validator::validate_email_request(req)?;
        mime::build_composed_email(req)
    }
}
