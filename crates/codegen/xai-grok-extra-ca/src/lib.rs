//! TLS policy for the grok CLI: OS roots, Mozilla roots, and opt-in extra roots from `GROK_EXTRA_CA_BUNDLE` (fallback: `SSL_CERT_FILE`).
//! A bad bundle is logged and skipped, never failing client construction.
//!
//! Every client pins rustls: feature unification can otherwise select native-tls, whose untyped errors break the certificate classifier.

#![deny(clippy::indexing_slicing)]

use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::sync::OnceLock;

use rustls::RootCertStore;
use rustls::pki_types::pem::{PemObject, SectionKind};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};

pub const MAX_EXTRA_CA_BUNDLE_BYTES: u64 = 1024 * 1024;

pub const ENV_GROK_EXTRA_CA_BUNDLE: &str = "GROK_EXTRA_CA_BUNDLE";

pub const ENV_SSL_CERT_FILE: &str = "SSL_CERT_FILE";

/// ring on Windows ARM64: aws-lc-sys's jitterentropy is miscompiled for that target and overflows the stack on the first TLS handshake (xai-org/plugin-marketplace#426).
const IS_RING_TARGET: bool = cfg!(all(windows, target_arch = "aarch64"));

/// Installs aws-lc-rs, or ring where `IS_RING_TARGET`.
/// First install wins; without a default, `ClientConfig::builder()` panics when `ring` and `aws-lc-rs` are both compiled in.
pub fn ensure_default_crypto_provider() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let provider = if IS_RING_TARGET {
            rustls::crypto::ring::default_provider()
        } else {
            rustls::crypto::aws_lc_rs::default_provider()
        };
        if provider.install_default().is_err() {
            let supports_p521 = rustls::crypto::CryptoProvider::get_default().is_some_and(|p| {
                p.signature_verification_algorithms
                    .supported_schemes()
                    .contains(&rustls::SignatureScheme::ECDSA_NISTP521_SHA512)
            });
            if !supports_p521 {
                tracing::warn!(
                    "a rustls provider without ECDSA P-521 support was installed first; \
                     some enterprise proxy certificates will not verify"
                );
            }
        }
    });
}

/// Client certificate chain and private key for mTLS with reqwest builders.
#[derive(Clone)]
pub struct ClientIdentity {
    resolver: Arc<dyn rustls::client::ResolvesClientCert>,
}

impl fmt::Debug for ClientIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientIdentity").finish_non_exhaustive()
    }
}

impl ClientIdentity {
    /// Parses a PEM bundle containing at least one certificate (leaf first) and exactly one
    /// unencrypted private key (PKCS#8, PKCS#1 RSA, or SEC1 EC), validated against the
    /// process default rustls crypto provider.
    pub fn from_pem(pem: &[u8]) -> Result<Self, rustls::Error> {
        let mut certs: Vec<CertificateDer<'static>> = Vec::new();
        let mut key: Option<PrivateKeyDer<'static>> = None;

        for item in <(SectionKind, Vec<u8>)>::pem_slice_iter(pem) {
            let (kind, data) = item.map_err(|err| {
                rustls::Error::General(format!("invalid client identity PEM: {err}"))
            })?;
            match kind {
                SectionKind::Certificate => certs.push(data.into()),
                SectionKind::PrivateKey => {
                    set_unique_key(&mut key, PrivateKeyDer::Pkcs8(data.into()))?;
                }
                SectionKind::RsaPrivateKey => {
                    set_unique_key(&mut key, PrivateKeyDer::Pkcs1(data.into()))?;
                }
                SectionKind::EcPrivateKey => {
                    set_unique_key(&mut key, PrivateKeyDer::Sec1(data.into()))?;
                }
                _ => {
                    return Err(rustls::Error::General(format!(
                        "unsupported PEM section in client identity: {kind:?}"
                    )));
                }
            }
        }

        if certs.is_empty() {
            return Err(rustls::Error::General(
                "no certificate found in client identity PEM".into(),
            ));
        }
        let key = key.ok_or_else(|| {
            rustls::Error::General("no private key found in client identity PEM".into())
        })?;

        ensure_default_crypto_provider();
        let provider = rustls::crypto::CryptoProvider::get_default().ok_or_else(|| {
            rustls::Error::General("no default rustls CryptoProvider installed".into())
        })?;
        let certified_key = rustls::sign::CertifiedKey::from_der(certs, key, provider)?;
        Ok(Self {
            resolver: Arc::new(rustls::sign::SingleCertAndKey::from(certified_key)),
        })
    }
}

fn set_unique_key(
    slot: &mut Option<PrivateKeyDer<'static>>,
    parsed: PrivateKeyDer<'static>,
) -> Result<(), rustls::Error> {
    if slot.replace(parsed).is_some() {
        return Err(rustls::Error::General(
            "multiple private keys found in client identity PEM".into(),
        ));
    }
    Ok(())
}

/// TLS options for [`build_reqwest_client_with_tls`] and
/// [`build_blocking_reqwest_client_with_tls`].
#[derive(Clone, Default, Debug)]
pub struct ReqwestTlsOptions {
    http1_only: bool,
    client_identity: Option<ClientIdentity>,
}

impl ReqwestTlsOptions {
    /// Restricts the client to HTTP/1.1 (both ALPN and reqwest's HTTP version preference).
    pub fn http1_only() -> Self {
        Self {
            http1_only: true,
            client_identity: None,
        }
    }

    /// Sets whether to restrict the client to HTTP/1.1.
    pub fn with_http1_only(mut self, http1_only: bool) -> Self {
        self.http1_only = http1_only;
        self
    }

    /// Attaches a client certificate identity for mutual TLS (mTLS).
    pub fn with_client_identity(mut self, identity: ClientIdentity) -> Self {
        self.client_identity = Some(identity);
        self
    }
}

/// Builds a reqwest client with the grok TLS policy: the shared roots (OS store, Mozilla bundle
/// with trust-anchor name constraints preserved, and any extra roots), offering `h2` and
/// `http/1.1` ALPN. The roots are read once per process instead of on each build.
///
/// Because this uses [`reqwest::ClientBuilder::tls_backend_preconfigured`], TLS/ALPN/identity
/// methods called inside `configure` (such as `http1_only`, `identity`, or
/// `add_root_certificate`) are ignored for TLS setup. Use [`build_http1_reqwest_client`] for
/// HTTP/1.1-only clients, or [`build_reqwest_client_with_tls`] for custom [`ReqwestTlsOptions`].
#[allow(clippy::disallowed_methods)] // the approved async build path
pub fn build_reqwest_client(
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> reqwest::Result<reqwest::Client> {
    build_reqwest_client_with_tls(ReqwestTlsOptions::default(), configure)
}

/// Builds an HTTP/1.1-only reqwest client with the grok TLS policy (sets both `http/1.1` ALPN
/// and reqwest's `http1_only()` preference).
#[allow(clippy::disallowed_methods)] // the approved async HTTP/1.1 build path
pub fn build_http1_reqwest_client(
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> reqwest::Result<reqwest::Client> {
    build_reqwest_client_with_tls(ReqwestTlsOptions::http1_only(), configure)
}

/// Builds a reqwest client with the grok TLS policy and explicit [`ReqwestTlsOptions`].
///
/// Uses [`reqwest::ClientBuilder::tls_backend_preconfigured`] with a `rustls::ClientConfig`
/// backed by the shared root store; TLS/ALPN/identity methods inside `configure` are ignored
/// for the TLS layer, so configure HTTP/1.1 pinning and client identities via `tls`.
#[allow(clippy::disallowed_methods)] // the approved async build path
pub fn build_reqwest_client_with_tls(
    tls: ReqwestTlsOptions,
    configure: impl FnOnce(reqwest::ClientBuilder) -> reqwest::ClientBuilder,
) -> reqwest::Result<reqwest::Client> {
    let mut builder = configure(reqwest::Client::builder());
    if tls.http1_only {
        builder = builder.http1_only();
    }
    builder
        .tls_backend_preconfigured(reqwest_rustls_config(&tls))
        .build()
}

/// [`build_reqwest_client`] for the blocking client type.
#[allow(clippy::disallowed_methods)] // the approved blocking build path
pub fn build_blocking_reqwest_client(
    configure: impl FnOnce(reqwest::blocking::ClientBuilder) -> reqwest::blocking::ClientBuilder,
) -> reqwest::Result<reqwest::blocking::Client> {
    build_blocking_reqwest_client_with_tls(ReqwestTlsOptions::default(), configure)
}

/// [`build_http1_reqwest_client`] for the blocking client type.
#[allow(clippy::disallowed_methods)] // the approved blocking HTTP/1.1 build path
pub fn build_blocking_http1_reqwest_client(
    configure: impl FnOnce(reqwest::blocking::ClientBuilder) -> reqwest::blocking::ClientBuilder,
) -> reqwest::Result<reqwest::blocking::Client> {
    build_blocking_reqwest_client_with_tls(ReqwestTlsOptions::http1_only(), configure)
}

/// [`build_reqwest_client_with_tls`] for the blocking client type.
#[allow(clippy::disallowed_methods)] // the approved blocking build path
pub fn build_blocking_reqwest_client_with_tls(
    tls: ReqwestTlsOptions,
    configure: impl FnOnce(reqwest::blocking::ClientBuilder) -> reqwest::blocking::ClientBuilder,
) -> reqwest::Result<reqwest::blocking::Client> {
    let mut builder = configure(reqwest::blocking::Client::builder());
    if tls.http1_only {
        builder = builder.http1_only();
    }
    builder
        .tls_backend_preconfigured(reqwest_rustls_config(&tls))
        .build()
}

#[cfg(test)]
static NATIVE_ROOT_LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn build_root_cert_store(
    native_ders: &[CertificateDer<'static>],
    extra_ders: &[Vec<u8>],
) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.add_parsable_certificates(native_ders.iter().cloned());
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    roots.add_parsable_certificates(extra_ders.iter().cloned().map(CertificateDer::from));
    roots
}

fn shared_root_cert_store() -> &'static Arc<RootCertStore> {
    static ROOTS: OnceLock<Arc<RootCertStore>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        Arc::new(build_root_cert_store(
            cached_native_der(),
            extra_root_ders(),
        ))
    })
}

/// The OS trust store certificates, read once per process.
fn cached_native_der() -> &'static [CertificateDer<'static>] {
    static CERTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    CERTS.get_or_init(|| {
        #[cfg(test)]
        NATIVE_ROOT_LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let native = rustls_native_certs::load_native_certs();
        if !native.errors.is_empty() {
            tracing::warn!(
                native_root_error_count = native.errors.len(),
                "skipping unreadable native root certificates"
            );
        }
        // Keep only certificates rustls accepts, so one unparsable OS root cannot fail every client build
        native
            .certs
            .into_iter()
            .filter(|der| {
                let mut probe = RootCertStore::empty();
                probe.add(der.clone()).is_ok()
            })
            .collect()
    })
}

/// A rustls config over the process-wide roots: OS store, Mozilla bundle, extra.
fn client_config_with_shared_roots() -> rustls::ClientConfig {
    ensure_default_crypto_provider();
    // Must stay on builder(): naming a provider here would bypass the per-target choice in ensure_default_crypto_provider.
    rustls::ClientConfig::builder()
        .with_root_certificates(Arc::clone(shared_root_cert_store()))
        .with_no_client_auth()
}

fn reqwest_rustls_config(tls: &ReqwestTlsOptions) -> rustls::ClientConfig {
    ensure_default_crypto_provider();
    // Must stay on builder(): naming a provider here would bypass the per-target choice in ensure_default_crypto_provider.
    let builder = rustls::ClientConfig::builder()
        .with_root_certificates(Arc::clone(shared_root_cert_store()));
    let mut config = match &tls.client_identity {
        Some(identity) => builder.with_client_cert_resolver(Arc::clone(&identity.resolver)),
        None => builder.with_no_client_auth(),
    };
    config.alpn_protocols = if tls.http1_only {
        vec![b"http/1.1".to_vec()]
    } else {
        vec![b"h2".to_vec(), b"http/1.1".to_vec()]
    };
    config
}

/// Shared rustls config for TLS outside reqwest (WebSocket, HTTP/1.1 upgrade), using the process default provider.
pub fn rustls_client_config() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG
        .get_or_init(|| {
            let mut config = client_config_with_shared_roots();
            config.alpn_protocols = vec![b"http/1.1".to_vec()];
            Arc::new(config)
        })
        .clone()
}

/// The configured extra roots as validated DER, loaded once per process.
pub fn extra_root_ders() -> &'static [Vec<u8>] {
    bundle_snapshot().ders.as_slice()
}

pub fn extra_root_pems() -> &'static [Vec<u8>] {
    static PEMS: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    PEMS.get_or_init(|| {
        extra_root_ders()
            .iter()
            .map(|der| der_to_pem(der))
            .collect()
    })
    .as_slice()
}

fn der_to_pem(der: &[u8]) -> Vec<u8> {
    use base64::Engine as _;
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
    let mut offset = 0;
    while offset < body.len() {
        let end = (offset + 64).min(body.len());
        pem.push_str(body.get(offset..end).unwrap_or(""));
        pem.push('\n');
        offset = end;
    }
    pem.push_str("-----END CERTIFICATE-----\n");
    pem.into_bytes()
}

/// The variable that fed the loaded roots, if any.
pub fn configured_bundle_env() -> Option<&'static str> {
    bundle_snapshot().source
}

/// Source and roots, computed together so they cannot diverge.
struct BundleSnapshot {
    source: Option<&'static str>,
    ders: Vec<Vec<u8>>,
}

fn bundle_snapshot() -> &'static BundleSnapshot {
    static SNAPSHOT: OnceLock<BundleSnapshot> = OnceLock::new();
    SNAPSHOT.get_or_init(|| match configured_ca_bundle() {
        Some((source, path)) => BundleSnapshot {
            source: Some(source),
            ders: load_extra_root_ders(source, &path),
        },
        None => BundleSnapshot {
            source: None,
            ders: Vec::new(),
        },
    })
}

/// `GROK_EXTRA_CA_BUNDLE` wins over `SSL_CERT_FILE`; an empty value disables both, since `SSL_CERT_FILE` is often set process-wide (Nix, conda).
fn configured_ca_bundle() -> Option<(&'static str, std::path::PathBuf)> {
    select_bundle(
        std::env::var_os(ENV_GROK_EXTRA_CA_BUNDLE),
        std::env::var_os(ENV_SSL_CERT_FILE),
    )
}

/// `GROK_EXTRA_CA_BUNDLE` wins over `SSL_CERT_FILE`; an empty value disables both, since `SSL_CERT_FILE` is often set process-wide (Nix, conda).
/// Pure so precedence is unit-tested without touching the process environment.
fn select_bundle(
    bundle: Option<std::ffi::OsString>,
    ssl: Option<std::ffi::OsString>,
) -> Option<(&'static str, std::path::PathBuf)> {
    match bundle {
        Some(p) if !p.is_empty() => Some((ENV_GROK_EXTRA_CA_BUNDLE, p.into())),
        Some(_) => None,
        None => match ssl {
            Some(p) if !p.is_empty() => Some((ENV_SSL_CERT_FILE, p.into())),
            _ => None,
        },
    }
}

fn load_extra_root_ders(source: &'static str, path: &std::path::Path) -> Vec<Vec<u8>> {
    let bytes = match read_bundle_capped(path) {
        Ok(b) => b,
        Err(BundleReadError::Io(e)) => {
            tracing::warn!(
                source,
                path = %path.display(),
                error = %e,
                "extra CA bundle unreadable; continuing without extra roots"
            );
            return Vec::new();
        }
        Err(BundleReadError::TooLarge) => {
            tracing::warn!(
                source,
                path = %path.display(),
                max_bytes = MAX_EXTRA_CA_BUNDLE_BYTES,
                "extra CA bundle exceeds size cap; continuing without extra roots"
            );
            return Vec::new();
        }
    };

    let outcome = parse_and_validate_pem(&bytes);
    if outcome.no_pem_blocks {
        tracing::warn!(
            source,
            path = %path.display(),
            "extra CA bundle contains no PEM certificate blocks; continuing without extra roots"
        );
        return outcome.accepted;
    }
    if outcome.rejected > 0 {
        tracing::warn!(
            source,
            path = %path.display(),
            accepted = outcome.accepted.len(),
            rejected = outcome.rejected,
            "extra CA bundle: dropped unusable certificate block(s)"
        );
    }
    if outcome.accepted.is_empty() {
        tracing::warn!(
            source,
            path = %path.display(),
            "extra CA bundle produced zero usable certificates; continuing without extra roots"
        );
    } else {
        tracing::info!(
            source,
            path = %path.display(),
            accepted = outcome.accepted.len(),
            "extra CA bundle: loaded extra root certificate(s)"
        );
    }
    outcome.accepted
}

#[derive(Debug)]
enum BundleReadError {
    Io(std::io::Error),
    TooLarge,
}

fn read_bundle_capped(path: &std::path::Path) -> Result<Vec<u8>, BundleReadError> {
    let file = std::fs::File::open(path).map_err(BundleReadError::Io)?;
    let mut buf = Vec::new();
    let n = file
        .take(MAX_EXTRA_CA_BUNDLE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(BundleReadError::Io)?;
    if (n as u64) > MAX_EXTRA_CA_BUNDLE_BYTES {
        return Err(BundleReadError::TooLarge);
    }
    Ok(buf)
}

#[derive(Debug, Default)]
pub(crate) struct ParseOutcome {
    pub(crate) accepted: Vec<Vec<u8>>,
    /// PEM blocks that failed decode or rustls X.509 validation.
    pub(crate) rejected: usize,
    /// Input (non-empty) contained no PEM certificate blocks at all.
    pub(crate) no_pem_blocks: bool,
}

/// Parses PEM into validated DER, with no environment or cache involved.
pub(crate) fn parse_and_validate_pem(pem: &[u8]) -> ParseOutcome {
    let mut accepted = Vec::new();
    let mut rejected = 0usize;
    let mut saw_block = false;

    let pem = normalize_trusted_certificate_labels(pem);
    // `add` validates each certificate as X.509; the store itself is discarded.
    let mut store = RootCertStore::empty();
    for item in CertificateDer::pem_slice_iter(&pem) {
        saw_block = true;
        match item {
            Ok(der) => {
                let bytes = der.as_ref();
                let cert = first_der_item(bytes).unwrap_or(bytes);
                match store.add(CertificateDer::from(cert.to_vec())) {
                    Ok(()) => accepted.push(cert.to_vec()),
                    Err(_) => rejected += 1,
                }
            }
            Err(_) => rejected += 1,
        }
    }

    ParseOutcome {
        accepted,
        rejected,
        no_pem_blocks: !saw_block,
    }
}

/// Relabel OpenSSL `TRUSTED CERTIFICATE` blocks the PEM parser skips (rustls/pemfile#52).
fn normalize_trusted_certificate_labels(pem: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(pem)
        .replace("BEGIN TRUSTED CERTIFICATE", "BEGIN CERTIFICATE")
        .replace("END TRUSTED CERTIFICATE", "END CERTIFICATE")
        .into_bytes()
}

/// The first DER object as a prefix of `der` (drops trailing bytes), or `None` if the header is malformed, over-long, or an unsupported length form.
fn first_der_item(der: &[u8]) -> Option<&[u8]> {
    if der.first() != Some(&0x30) {
        return None;
    }
    let (len, header) = match *der.get(1)? {
        n @ 0x00..=0x7f => (usize::from(n), 2usize),
        n @ 0x81..=0x84 => {
            let octets = usize::from(n - 0x80);
            let mut len = 0usize;
            for i in 0..octets {
                len = (len << 8) | usize::from(*der.get(2 + i)?);
            }
            (len, 2 + octets)
        }
        _ => return None,
    };
    der.get(..header.checked_add(len)?)
}

#[allow(clippy::disallowed_methods)] // tests call the crate's build functions directly
#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
