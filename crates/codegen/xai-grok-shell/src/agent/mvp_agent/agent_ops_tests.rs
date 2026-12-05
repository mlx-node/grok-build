use super::*;

fn entry(api_key: Option<&str>) -> ModelEntry {
    ModelEntry {
        api_key: api_key.map(str::to_owned),
        ..ModelEntry::fallback("m", &crate::agent::config::EndpointsConfig::default())
    }
}

#[test]
fn a_stored_ref_never_becomes_the_process_static_key() {
    let stored = "secret:model_providers.gw.api_key.1a2b3c4d";
    let models: indexmap::IndexMap<String, ModelEntry> = [
        ("stored".to_owned(), entry(Some(stored))),
        ("plain".to_owned(), entry(None)),
    ]
    .into_iter()
    .collect();
    assert_eq!(None, byok_from_models(&models, Some("stored"), "stored"));

    let models: indexmap::IndexMap<String, ModelEntry> = [
        ("stored".to_owned(), entry(Some(stored))),
        ("literal".to_owned(), entry(Some("sk-literal"))),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        Some("sk-literal".to_owned()),
        byok_from_models(&models, Some("stored"), "stored"),
        "a stored key counts as no key here; the next own key is used"
    );
}
