use std::path::PathBuf;

use xai_grok_secrets::ValueBinding;
use xai_grok_test_support::EnvGuard;

use super::*;

const KEY: &str = "sk-gw-SENTINEL-5e1d";
const BASE_URL: &str = "https://api.example.com/v1";
const DEST: &str = "url:https://api.example.com:443";
const RUN_SET: &str = "; run `mlx agent secrets set-api-key --provider gw`";

struct Home {
    dir: tempfile::TempDir,
    _env: EnvGuard,
}

impl Home {
    fn with_config(text: &str) -> Home {
        let dir = tempfile::tempdir().unwrap();
        let env = EnvGuard::set("GROK_HOME", dir.path());
        std::fs::write(dir.path().join("config.toml"), text).unwrap();
        Home { dir, _env: env }
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn store(&self, key_ref: &ModelKeyRef, binding: ValueBinding<'_>) {
        xai_grok_secrets::open_default()
            .unwrap()
            .update(|credentials| {
                assert!(credentials.insert_value(key_ref, Zeroizing::new(KEY.to_owned()), binding));
                Ok::<_, SecretsError>(())
            })
            .unwrap();
    }
}

fn gw() -> ModelKeySlot {
    ModelKeySlot::provider("gw")
}

fn gw_ref() -> ModelKeyRef {
    ModelKeyRef::new(&gw(), 0x1a2b_3c4d)
}

fn provider_config(table: &str, api_key: &str) -> String {
    format!("[model_providers.{table}]\nbase_url = \"{BASE_URL}\"\napi_key = \"{api_key}\"\n")
}

fn stored_key(text: String, slot: Option<ModelKeySlot>) -> StoredApiKey {
    StoredApiKey { text, slot }
}

fn bound_to<'a>(server: &'a str, dest: &'a str) -> ValueBinding<'a> {
    ValueBinding {
        origin: "user",
        server,
        dest,
    }
}

fn refusal(result: Result<Zeroizing<String>, StoredKeyUnavailable>) -> StoredKeyUnavailable {
    match result {
        Ok(_) => panic!("the key resolved"),
        Err(unavailable) => unavailable,
    }
}

#[tokio::test]
#[serial_test::serial]
async fn a_ref_written_in_config_toml_resolves_to_its_stored_value() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.gw", DEST));
    let key = stored_key(gw_ref().to_string(), Some(gw()));

    assert_eq!(KEY, resolve_blocking(&key, BASE_URL).unwrap().as_str());

    let resolver = shared(key, BASE_URL);
    assert_eq!(None, resolver.current_bearer());
    resolver.prepare_for_send().await.unwrap();
    assert_eq!(Some(KEY.to_owned()), resolver.current_bearer());
}

#[test]
#[serial_test::serial]
fn a_value_stored_for_another_table_is_refused() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.other", DEST));

    let refused = refusal(resolve_blocking(
        &stored_key(gw_ref().to_string(), Some(gw())),
        BASE_URL,
    ));
    assert_eq!(
        StoredKeyUnavailable {
            status: "needs_secret",
            detail: format!(
                "the stored key this ref names belongs to another table, not \
                 [model_providers.gw]{RUN_SET}"
            ),
        },
        refused
    );
}

#[test]
#[serial_test::serial]
fn a_value_of_another_origin_is_refused() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(
        &gw_ref(),
        ValueBinding {
            origin: "project:/work",
            server: "model_providers.gw",
            dest: DEST,
        },
    );

    let refused = refusal(resolve_blocking(
        &stored_key(gw_ref().to_string(), Some(gw())),
        BASE_URL,
    ));
    assert_eq!("needs_secret", refused.status);
    assert!(
        refused.detail.contains("belongs to another table"),
        "{refused}"
    );
}

#[test]
#[serial_test::serial]
fn a_value_bound_to_another_destination_is_refused() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.gw", DEST));
    let key = stored_key(gw_ref().to_string(), Some(gw()));

    let refused = refusal(resolve_blocking(&key, "https://elsewhere.example/v1"));
    assert_eq!(
        StoredKeyUnavailable {
            status: "needs_secret",
            detail: format!(
                "the stored key of [model_providers.gw] is bound to https://api.example.com:443, \
                 not https://elsewhere.example:443{RUN_SET}"
            ),
        },
        refused
    );
    assert_eq!(
        "needs_secret",
        refusal(resolve_blocking(&key, "http://api.example.com/v1")).status,
        "another scheme is another destination"
    );
}

#[test]
#[serial_test::serial]
fn a_ref_that_only_a_variable_or_another_layer_holds_is_refused() {
    let key = stored_key(gw_ref().to_string(), Some(gw()));
    for config in [
        provider_config("gw", "${GW_KEY}"),
        "[model_providers.gw]\nbase_url = \"https://api.example.com/v1\"\n".to_owned(),
        String::new(),
    ] {
        let home = Home::with_config(&config);
        let _var = EnvGuard::set("GW_KEY", gw_ref().to_string());
        home.store(&gw_ref(), bound_to("model_providers.gw", DEST));

        let refused = refusal(resolve_blocking(&key, BASE_URL));
        assert_eq!(
            StoredKeyUnavailable {
                status: "needs_secret",
                detail: format!(
                    "{} does not hold this ref in [model_providers.gw] (it comes from a variable \
                     or another config layer, or the file changed){RUN_SET}",
                    home.config().display()
                ),
            },
            refused,
            "{config}"
        );
    }
}

#[test]
#[serial_test::serial]
fn a_ref_from_the_catalog_is_refused() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.gw", DEST));

    let refused = refusal(resolve_blocking(
        &stored_key(gw_ref().to_string(), None),
        BASE_URL,
    ));
    assert_eq!("needs_secret", refused.status);
    assert!(
        refused.detail.starts_with(
            "only an api_key written in a [model_providers.<id>] or [model.<key>] table of "
        ),
        "{refused}"
    );
}

#[test]
#[serial_test::serial]
fn a_ref_copied_into_another_table_is_refused() {
    let home = Home::with_config(&provider_config("other", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.gw", DEST));
    let refused = refusal(resolve_blocking(
        &stored_key(gw_ref().to_string(), Some(ModelKeySlot::provider("other"))),
        BASE_URL,
    ));
    assert_eq!(
        StoredKeyUnavailable {
            status: "needs_secret",
            detail: "the ref in [model_providers.other] api_key was made for another table; run \
                     `mlx agent secrets set-api-key --provider other`"
                .to_owned(),
        },
        refused
    );

    // `a.b` and `a_b` share a label; the stored owner keeps them apart.
    let dotted = ModelKeySlot::model("a.b");
    let underscored_ref = ModelKeyRef::new(&ModelKeySlot::model("a_b"), 7);
    let home = Home::with_config(&format!(
        "[model.\"a.b\"]\nbase_url = \"{BASE_URL}\"\napi_key = \"{underscored_ref}\"\n"
    ));
    home.store(&underscored_ref, bound_to("model.a_b", DEST));
    let refused = refusal(resolve_blocking(
        &stored_key(underscored_ref.to_string(), Some(dotted)),
        BASE_URL,
    ));
    assert!(
        refused.detail.contains("belongs to another table"),
        "{refused}"
    );
}

#[test]
#[serial_test::serial]
fn a_ref_that_is_not_a_model_key_ref_is_refused() {
    let text = "secret:mcp.gw.env.TOKEN.1a2b3c4d";
    let _home = Home::with_config(&provider_config("gw", text));
    let refused = refusal(resolve_blocking(
        &stored_key(text.to_owned(), Some(gw())),
        BASE_URL,
    ));
    assert_eq!(
        format!(
            "needs_secret: [model_providers.gw] api_key starts with `secret:` but is not a model \
             key ref{RUN_SET}"
        ),
        refused.to_string()
    );
}

#[test]
#[serial_test::serial]
fn a_base_url_without_a_host_is_refused() {
    let _home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    let refused = refusal(resolve_blocking(
        &stored_key(gw_ref().to_string(), Some(gw())),
        "not a url",
    ));
    assert_eq!(
        format!(
            "needs_secret: [model_providers.gw] base_url has no host to bind the key to{RUN_SET}"
        ),
        refused.to_string()
    );
}

#[test]
#[serial_test::serial]
fn an_unreadable_store_reports_its_status() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    std::fs::write(
        home.dir.path().join(xai_grok_secrets::ENCRYPTED_FILE),
        "{\"v\":1}",
    )
    .unwrap();
    let _store = EnvGuard::set(xai_grok_secrets::STORE_ENV, "file");

    let refused = refusal(resolve_blocking(
        &stored_key(gw_ref().to_string(), Some(gw())),
        BASE_URL,
    ));
    assert_eq!("credentials_store_changed", refused.status, "{refused}");
}

#[test]
fn a_set_aside_store_reports_credentials_reset() {
    let slot = gw();
    let target = || Target {
        slot: &slot,
        key_ref: gw_ref(),
        dest: DEST.to_owned(),
    };

    let reset = refusal(target().value(None, true));
    assert_eq!("credentials_reset", reset.status);
    assert!(
        reset
            .detail
            .ends_with("set the API key of [model_providers.gw] again with `mlx agent secrets set-api-key --provider gw`"),
        "{reset}"
    );
    assert_eq!(
        StoredKeyUnavailable {
            status: "needs_secret",
            detail: format!("no stored API key for [model_providers.gw]{RUN_SET}"),
        },
        refusal(target().value(None, false))
    );
}

/// The sampler skips a bearer that is not a valid header value, so such a key would send the
/// request with no credential at all.
#[test]
fn a_stored_value_that_is_not_a_header_value_is_refused() {
    let slot = gw();
    let target = || Target {
        slot: &slot,
        key_ref: gw_ref(),
        dest: DEST.to_owned(),
    };
    let stored = |value: &str| StoredValue {
        value: Zeroizing::new(value.to_owned()),
        origin: "user".to_owned(),
        server: "model_providers.gw".to_owned(),
        dest: DEST.to_owned(),
        created_at: 0,
    };

    for value in [
        format!("{KEY}\n"),
        format!("{KEY}\r\nX-Injected: 1"),
        format!("sk\0{KEY}"),
    ] {
        let refused = refusal(target().value(Some(stored(&value)), false));
        assert_eq!(
            StoredKeyUnavailable {
                status: "needs_secret",
                detail: format!(
                    "the stored key of [model_providers.gw] cannot be sent in an HTTP header{RUN_SET}"
                ),
            },
            refused,
            "{value:?}"
        );
    }
    assert_eq!(
        KEY,
        target().value(Some(stored(KEY)), false).unwrap().as_str()
    );
}

#[tokio::test]
#[serial_test::serial]
async fn the_failure_and_the_resolver_debug_never_hold_the_value() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.gw", DEST));
    let key = stored_key(gw_ref().to_string(), Some(gw()));

    let resolver = shared(key.clone(), BASE_URL);
    assert!(format!("{resolver:?}").contains("value: \"none\""));
    resolver.prepare_for_send().await.unwrap();
    let debug = format!("{resolver:?}");
    assert!(
        debug.contains("value: \"<redacted>\"") && !debug.contains(KEY),
        "{debug}"
    );

    let elsewhere = shared(key, "https://elsewhere.example/v1");
    let failure = elsewhere.prepare_for_send().await.unwrap_err();
    assert!(failure.message.starts_with("needs_secret: "), "{failure:?}");
    assert!(!failure.message.contains(KEY), "{failure:?}");
    assert_eq!(None, elsewhere.current_bearer());
}

/// Two requests on one resolver: the second one's resolve fails between the first one's resolve
/// and its send. The failed request is never sent; the first still sends the value it resolved.
#[tokio::test]
#[serial_test::serial]
async fn a_failed_resolve_leaves_the_value_another_request_just_resolved() {
    let home = Home::with_config(&provider_config("gw", &gw_ref().to_string()));
    home.store(&gw_ref(), bound_to("model_providers.gw", DEST));
    let resolver = shared(stored_key(gw_ref().to_string(), Some(gw())), BASE_URL);
    let other_request = Arc::clone(&resolver);
    resolver.prepare_for_send().await.unwrap();

    std::fs::write(home.config(), provider_config("gw", "${GW_KEY}")).unwrap();
    let failure = other_request.prepare_for_send().await.unwrap_err();
    assert!(failure.message.starts_with("needs_secret: "), "{failure:?}");
    assert_eq!(Some(KEY.to_owned()), resolver.current_bearer());
}

/// A Messages model that authenticates with `x-api-key` gets the stored value there, and no
/// `Authorization`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial]
async fn a_messages_model_gets_the_stored_value_in_x_api_key() {
    let server = xai_grok_test_support::MockInferenceServer::start()
        .await
        .unwrap();
    let base_url = server.url();
    let home = Home::with_config(&format!(
        "[model_providers.gw]\nbase_url = \"{base_url}\"\napi_key = \"{}\"\n",
        gw_ref()
    ));
    let dest = http_secret_dest(&base_url).unwrap();
    home.store(&gw_ref(), bound_to("model_providers.gw", &dest));
    let mut entry = crate::agent::config::ModelEntry::fallback(
        "m",
        &crate::agent::config::EndpointsConfig::default(),
    );
    entry.info.base_url = base_url;
    entry.info.api_backend = crate::sampling::ApiBackend::Messages;
    entry.info.auth_scheme = xai_grok_sampler::AuthScheme::XApiKey;
    entry.api_key = Some(gw_ref().to_string());
    entry.api_key_slot = Some(gw());
    let config = crate::agent::config::sampling_config_for_model(
        &entry,
        crate::agent::config::resolve_credentials(&entry, None),
        None,
        None,
        None,
        None,
    );
    let client = xai_grok_sampler::SamplingClient::new(config).unwrap();
    let _reply = client
        .conversation_messages(crate::sampling::ConversationRequest {
            items: vec![crate::sampling::ConversationItem::user("hi".to_owned())],
            ..Default::default()
        })
        .await;

    let sent = server
        .requests()
        .into_iter()
        .find(|request| request.path == "/v1/messages")
        .expect("a Messages request");
    let x_api_key = sent
        .headers
        .iter()
        .find(|(name, _)| name == "x-api-key")
        .map(|(_, value)| value.as_str());
    assert_eq!(
        (Some(KEY), None),
        (x_api_key, sent.authorization.as_deref())
    );
}
