//! Process-isolated: a stale/nonexistent `SSL_CERT_FILE` must not fail client construction,
//! because bundled Mozilla roots are always included in the shared trust store.

#[test]
fn stale_ssl_cert_file_falls_back_to_bundled_mozilla_roots() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing_path = dir.path().join("does-not-exist-ca-bundle.pem");

    // Safety: sole test in this binary; set before any OnceLock resolve.
    unsafe {
        std::env::remove_var(xai_grok_extra_ca::ENV_GROK_EXTRA_CA_BUNDLE);
        std::env::set_var(
            xai_grok_extra_ca::ENV_SSL_CERT_FILE,
            missing_path.as_os_str(),
        );
    }

    assert_eq!(
        xai_grok_extra_ca::configured_bundle_env(),
        Some(xai_grok_extra_ca::ENV_SSL_CERT_FILE)
    );
    assert!(xai_grok_extra_ca::extra_root_ders().is_empty());

    xai_grok_extra_ca::build_reqwest_client(|builder| builder)
        .expect("async client builds with stale SSL_CERT_FILE via Mozilla roots fallback");
    xai_grok_extra_ca::build_blocking_reqwest_client(|builder| builder)
        .expect("blocking client builds with stale SSL_CERT_FILE via Mozilla roots fallback");
}
