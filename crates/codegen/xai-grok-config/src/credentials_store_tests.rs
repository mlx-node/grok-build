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
        matches!(&err, CredentialStoreSettingError::Unknown { value } if value == "Keychain"),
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
