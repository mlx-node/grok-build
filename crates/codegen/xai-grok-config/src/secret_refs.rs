//! What every `secret:` ref shares, whatever it is for: its prefix, its word and nonce segments,
//! and the id its value has in the credential store.
//!
//! ```text
//! secret:mcp.<server>.<kind>.<NAME>.<8 hex>              an MCP server's value
//! secret:model_providers.<label>.api_key.<8 hex>         a model provider's API key
//! secret:model.<label>.api_key.<8 hex>                   a model's API key
//! store id = the ref without `secret:`
//! ```

/// The text every ref starts with.
pub const SECRET_PREFIX: &str = "secret:";

const NONCE_LEN: usize = 8;

/// Whether `value` claims to be a ref: it starts with `secret:`, with no trimming. Whether it is
/// one is up to the parser of its kind.
pub fn is_secret_text(value: &str) -> bool {
    value.starts_with(SECRET_PREFIX)
}

/// A name segment of a ref: ASCII letters, digits, `-` and `_` only. No `.` (the separator) and no
/// `$` (so `${VAR}` expansion never touches a ref).
pub fn is_ref_word(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The last segment of a ref: 8 lowercase hex digits.
pub fn is_nonce(segment: &str) -> bool {
    segment.len() == NONCE_LEN
        && segment
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A ref whose value the credential store keeps.
pub trait StoredRef {
    /// The key of the value in the credential store: the ref without `secret:`.
    fn id(&self) -> String;
}
