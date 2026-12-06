use thiserror::Error;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("Not logged in.")]
    NotLoggedIn,
}
