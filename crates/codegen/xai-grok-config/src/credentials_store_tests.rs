use super::{CredentialStoreSetting, CredentialStoreSettingError, credential_store_setting};

fn parse(text: &str) -> Result<CredentialStoreSetting, CredentialStoreSettingError> {
    credential_store_setting(&toml::from_str::<toml::Value>(text).unwrap())
}

#[test]
fn missing_section_or_key_is_auto() {
    assert_eq!(parse("").unwrap(), CredentialStoreSetting::Auto);
    assert_eq!(
        parse("[credentials]").unwrap(),
        CredentialStoreSetting::Auto
    );
}

#[test]
fn every_written_value_round_trips() {
    for setting in [
        CredentialStoreSetting::Auto,
        CredentialStoreSetting::Keychain,
        CredentialStoreSetting::File,
    ] {
        let text = format!("[credentials]\nstore = \"{}\"", setting.as_str());
        assert_eq!(parse(&text).unwrap(), setting);
    }
}

#[test]
fn memory_is_refused_in_config() {
    let err = parse("[credentials]\nstore = \"memory\"").unwrap_err();
    assert!(
        matches!(err, CredentialStoreSettingError::MemoryInConfig),
        "{err:?}"
    );
}

#[test]
fn unknown_values_and_wrong_types_are_errors_not_auto() {
    let err = parse("[credentials]\nstore = \"Keychain\"").unwrap_err();
    assert!(
        matches!(err, CredentialStoreSettingError::Unknown),
        "{err:?}"
    );
    let err = parse("[credentials]\nstore = true").unwrap_err();
    assert!(
        matches!(
            err,
            CredentialStoreSettingError::NotAString { found: "boolean" }
        ),
        "{err:?}"
    );
    let err = parse("credentials = \"file\"").unwrap_err();
    assert!(
        matches!(
            err,
            CredentialStoreSettingError::SectionNotATable { found: "string" }
        ),
        "{err:?}"
    );
}

/// The loader expands `${VAR}` before this check sees the value, so an unknown value can be a
/// secret: neither the message nor `Debug` may carry it.
#[test]
fn an_unknown_value_from_an_expanded_variable_is_never_echoed() {
    let home = std::env::var("HOME").expect("HOME is set for tests");
    assert!(!home.is_empty());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "[credentials]\nstore = \"${HOME}\"\n").unwrap();
    let config = crate::load_toml_file(&path).unwrap();
    assert_eq!(
        config["credentials"]["store"].as_str(),
        Some(home.as_str()),
        "the loader expanded the reference"
    );

    let err = credential_store_setting(&config).unwrap_err();
    assert!(
        matches!(err, CredentialStoreSettingError::Unknown),
        "{err:?}"
    );
    for text in [err.to_string(), format!("{err:?}")] {
        assert!(!text.contains(&home), "{text}");
    }
}
