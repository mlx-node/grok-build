use super::*;

const PROVIDER_REF: &str = "secret:model_providers.gw.api_key.1a2b3c4d";

#[test]
fn a_model_key_ref_is_a_whole_value_of_four_parts() {
    let parsed = ModelKeyRef::parse(PROVIDER_REF).expect("valid ref");
    assert_eq!(
        (
            ModelKeyTable::Provider,
            "model_providers.gw.api_key.1a2b3c4d".to_owned(),
            PROVIDER_REF.to_owned(),
        ),
        (parsed.table(), parsed.id(), parsed.to_string())
    );
    assert_eq!(
        Some(ModelKeyTable::Model),
        ModelKeyRef::parse("secret:model.gpt-5_1.api_key.0f9e8d7c").map(|r| r.table())
    );
    for value in [
        "",
        "secret:",
        "model_providers.gw.api_key.1a2b3c4d",
        "secret:model_providers.gw.api_key.1A2B3C4D",
        "secret:model_providers.gw.api_key.1a2b3c4d ",
        " secret:model_providers.gw.api_key.1a2b3c4d",
        "secret:model_providers.gw.api_key.1a2b3c4d.00000000",
        "secret:model_providers.gw.api_key",
        "secret:model_providers.g$w.api_key.1a2b3c4d",
        "secret:model_providers.${GW}.api_key.1a2b3c4d",
        "secret:model_providers.gw.token.1a2b3c4d",
        "secret:model_providers..api_key.1a2b3c4d",
        "secret:models.gw.api_key.1a2b3c4d",
        "secret:mcp.gw.env.TOKEN.1a2b3c4d",
        "secret:mcp.gw.api_key.1a2b3c4d",
    ] {
        assert_eq!(None, ModelKeyRef::parse(value), "{value:?}");
    }
    let made = ModelKeyRef::new(&ModelKeySlot::provider("gw"), 0x1a2b_3c4d);
    assert_eq!(PROVIDER_REF, made.to_string());
    assert_eq!(Some(made), ModelKeyRef::parse(PROVIDER_REF));
}

#[test]
fn a_slot_label_replaces_what_a_ref_cannot_hold_and_the_owner_keeps_the_id() {
    let slot = ModelKeySlot::model("gpt-5.1");
    assert_eq!("gpt-5_1", slot.label());
    assert_eq!("model.gpt-5.1", slot.owner());
    assert_eq!("[model.\"gpt-5.1\"]", slot.display());
    assert_eq!("--model gpt-5.1", slot.cli_flag());
    let made = ModelKeyRef::new(&slot, 7);
    assert_eq!("secret:model.gpt-5_1.api_key.00000007", made.to_string());
    assert!(made.names(&slot));
    assert!(
        made.names(&ModelKeySlot::model("gpt-5_1")),
        "labels match; the stored owner keeps the two apart"
    );
    assert!(!made.names(&ModelKeySlot::provider("gpt-5.1")));
    assert!(!made.names(&ModelKeySlot::model("gpt-5")));

    let provider = ModelKeySlot::provider("gw");
    assert_eq!(
        ("gw".to_owned(), "model_providers.gw".to_owned()),
        (provider.label(), provider.owner())
    );
    assert_eq!("[model_providers.gw]", provider.display());
    assert_eq!("--provider gw", provider.cli_flag());

    let odd = ModelKeySlot::model("my model's");
    assert_eq!("my_model_s", odd.label());
    assert_eq!("--model 'my model'\\''s'", odd.cli_flag());
    assert_eq!("_", ModelKeySlot::model("").label());
}

#[test]
fn the_written_api_key_is_read_before_variable_expansion() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[model_providers.gw]\nbase_url = \"https://api.example.com/v1\"\napi_key = \
             \"{PROVIDER_REF}\"\n\n[model.\"gpt-5.1\"]\napi_key = \"${{MODEL_KEY}}\"\n\n\
             [model.other]\nname = \"no key\"\n"
        ),
    )
    .unwrap();

    assert_eq!(
        Some(PROVIDER_REF.to_owned()),
        written_api_key(&path, &ModelKeySlot::provider("gw"))
    );
    assert_eq!(
        Some("${MODEL_KEY}".to_owned()),
        written_api_key(&path, &ModelKeySlot::model("gpt-5.1"))
    );
    assert_eq!(None, written_api_key(&path, &ModelKeySlot::model("other")));
    assert_eq!(None, written_api_key(&path, &ModelKeySlot::model("gw")));
    assert_eq!(
        None,
        written_api_key(&dir.path().join("missing.toml"), &ModelKeySlot::model("x"))
    );
    assert_eq!(
        vec![
            (ModelKeySlot::provider("gw"), PROVIDER_REF.to_owned()),
            (ModelKeySlot::model("gpt-5.1"), "${MODEL_KEY}".to_owned()),
        ],
        written_api_keys(&path)
    );
}

#[test]
fn plaintext_api_keys_count_literals_and_fallback_text_only() {
    for (value, plaintext) in [
        ("sk-live-123", true),
        ("${GW_KEY:-sk-fallback}", true),
        ("${GW_KEY}", false),
        (PROVIDER_REF, false),
        ("secret:not-a-ref", false),
        ("", false),
        ("  ", false),
    ] {
        assert_eq!(plaintext, api_key_is_plaintext(value), "{value:?}");
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(
        &path,
        format!(
            "[model_providers.a]\napi_key = \"sk-live-123\"\n[model_providers.b]\napi_key = \
             \"${{B}}\"\n[model.c]\napi_key = \"${{C:-sk-fallback}}\"\n[model.d]\napi_key = \
             \"{PROVIDER_REF}\"\n[model.e]\napi_key = \"\"\n[mcp_servers.f]\ncommand = \"x\"\n"
        ),
    )
    .unwrap();
    assert_eq!(2, plaintext_api_keys(&path));
    assert_eq!(0, plaintext_api_keys(&dir.path().join("missing.toml")));
}
