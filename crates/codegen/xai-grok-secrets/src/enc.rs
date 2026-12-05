//! `credentials.enc`: the whole document sealed with ChaCha20-Poly1305 under the data key.
//!
//! ```text
//! { "v": 1, "account": "credentials-key:v1:…", "gen": 42, "nonce": "<12 bytes, base64>",
//!   "ct": "<ciphertext + tag, base64>" }
//! aad = "mlx-agent-credentials\0v1\0" + account
//! ```
//!
//! Every write uses a fresh random nonce, so one key never sees a nonce twice in practice
//! (96 random bits per write).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::aead::{Aad, CHACHA20_POLY1305, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::model::Credentials;
use crate::os::DataKey;

#[cfg(test)]
#[path = "enc_tests.rs"]
mod tests;

const VERSION: u32 = 1;
const AAD_PREFIX: &[u8] = b"mlx-agent-credentials\0v1\0";

/// The on-disk form. Holds ciphertext only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Envelope {
    v: u32,
    /// The key item's account. Compared with the one derived from the agent home; never followed.
    pub(crate) account: String,
    /// Incremented on every write.
    #[serde(rename = "gen")]
    pub(crate) generation: u64,
    nonce: String,
    ct: String,
}

impl Envelope {
    /// Parse the file. The error names the problem only; it never quotes the file.
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let envelope: Self = serde_json::from_slice(bytes).map_err(|e| {
            format!(
                "not an encrypted credential file ({} at line {} column {})",
                match e.classify() {
                    serde_json::error::Category::Io => "read error",
                    serde_json::error::Category::Syntax => "invalid JSON",
                    serde_json::error::Category::Data => "unexpected shape",
                    serde_json::error::Category::Eof => "truncated JSON",
                },
                e.line(),
                e.column()
            )
        })?;
        if envelope.v != VERSION {
            return Err(format!(
                "encrypted credential file version {} is not supported",
                envelope.v
            ));
        }
        Ok(envelope)
    }

    pub(crate) fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }
}

fn aad(account: &str) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_PREFIX.len() + account.len());
    aad.extend_from_slice(AAD_PREFIX);
    aad.extend_from_slice(account.as_bytes());
    aad
}

fn cipher(key: &DataKey) -> Result<LessSafeKey, String> {
    UnboundKey::new(&CHACHA20_POLY1305, key.as_bytes())
        .map(LessSafeKey::new)
        .map_err(|_| "the data key has the wrong length".to_owned())
}

/// Seal `credentials` for `account` as write number `generation`.
pub(crate) fn seal(
    key: &DataKey,
    account: &str,
    generation: u64,
    credentials: &Credentials,
) -> Result<Envelope, String> {
    let plaintext = credentials
        .to_json()
        .map_err(|_| "the credential document could not be serialized".to_owned())?;
    let mut nonce = [0u8; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| "the system random source failed".to_owned())?;
    // Sized for the tag up front so sealing never reallocates and leaves a plaintext copy behind.
    let mut buffer = Zeroizing::new(Vec::with_capacity(
        plaintext.len() + CHACHA20_POLY1305.tag_len(),
    ));
    buffer.extend_from_slice(&plaintext);
    drop(plaintext);
    cipher(key)?
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad(account)),
            &mut *buffer,
        )
        .map_err(|_| "sealing the credential document failed".to_owned())?;
    Ok(Envelope {
        v: VERSION,
        account: account.to_owned(),
        generation,
        nonce: STANDARD.encode(nonce),
        ct: STANDARD.encode(&*buffer),
    })
}

/// Open `envelope` as the document of `account`. Any change to the ciphertext, the nonce or the
/// account, and any other key, fails the tag check.
pub(crate) fn open(
    key: &DataKey,
    account: &str,
    envelope: &Envelope,
) -> Result<Credentials, String> {
    let nonce = STANDARD
        .decode(&envelope.nonce)
        .ok()
        .and_then(|nonce| Nonce::try_assume_unique_for_key(&nonce).ok())
        .ok_or_else(|| "the nonce is not 12 bytes of base64".to_owned())?;
    let mut buffer = Zeroizing::new(
        STANDARD
            .decode(&envelope.ct)
            .map_err(|_| "the ciphertext is not base64".to_owned())?,
    );
    let plaintext = cipher(key)?
        .open_in_place(nonce, Aad::from(aad(account)), &mut buffer)
        .map_err(|_| {
            "decryption failed: the file was changed, or the keychain key is not the one that \
             wrote it"
                .to_owned()
        })?;
    Credentials::from_json(plaintext)
        .map_err(|detail| format!("the decrypted document is unreadable ({detail})"))
}
