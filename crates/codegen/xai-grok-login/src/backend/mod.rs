//! Compile-time selection of the authority this build talks to.
//!
//! In the MLX build there is no xAI account login authority: `is_xai_authority`
//! and `may_receive_session` are unconditionally `false`.

use crate::{GrokAuth, GrokComConfig};

pub trait AuthBackend {
    /// Key under which this backend owns its entry in auth.json.
    fn scope_key(&self, config: &GrokComConfig) -> String;
    /// Older scope keys this backend minted.
    fn inherited_scopes(&self) -> &'static [&'static str];
    /// Whether this backend minted the credential.
    fn owns(&self, auth: &GrokAuth) -> bool;
    /// Whether this backend's session token may be sent to `url`.
    fn may_receive_session(&self, url: &str) -> bool;
    /// Whether xAI issued this backend's credentials and may therefore receive them.
    fn is_xai_authority(&self) -> bool;
}

#[derive(Default)]
pub struct GrokAuthBackend;

impl AuthBackend for GrokAuthBackend {
    fn scope_key(&self, config: &GrokComConfig) -> String {
        config.auth_scope()
    }

    fn inherited_scopes(&self) -> &'static [&'static str] {
        &[crate::model::LEGACY_SCOPE]
    }

    fn owns(&self, _auth: &GrokAuth) -> bool {
        false
    }

    fn may_receive_session(&self, _url: &str) -> bool {
        false
    }

    fn is_xai_authority(&self) -> bool {
        false
    }
}

pub type ActiveAuthBackend = GrokAuthBackend;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mlx_backend_is_not_xai_authority_and_never_sends_sessions() {
        let backend = ActiveAuthBackend::default();
        assert!(!backend.is_xai_authority());
        assert!(!backend.may_receive_session("https://api.x.ai/v1"));
        assert!(!backend.may_receive_session("http://127.0.0.1:8080/v1"));
    }
}
