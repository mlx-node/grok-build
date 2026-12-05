use std::cell::Cell;
use std::collections::BTreeSet;

use super::*;
use crate::agent::model_keys::{StoredApiKey, resolve_blocking};
use xai_grok_config::model_keys::written_api_key;
use xai_grok_secrets::Credentials;

const KEY: &str = "sk-model-key-SENTINEL-4c1d";
const GW: &str = "# gateways\n[model_providers.gw]\nbase_url = \"https://api.example.com/v1\" # the \
                  gateway\nenv_key = \"GW_KEY\"\n\n[model.gw-model]\nmodel_provider = \"gw\"\n";

struct Home {
    dir: tempfile::TempDir,
    _env: xai_grok_test_support::EnvGuard,
}

impl Home {
    fn new(config: &str) -> Home {
        let dir = tempfile::tempdir().unwrap();
        let env = xai_grok_test_support::EnvGuard::set("GROK_HOME", dir.path());
        std::fs::write(dir.path().join("config.toml"), config).unwrap();
        Home { dir, _env: env }
    }

    fn config(&self) -> PathBuf {
        self.dir.path().join("config.toml")
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.config()).unwrap()
    }

    fn written(&self, slot: &ModelKeySlot) -> Option<String> {
        written_api_key(&self.config(), slot)
    }

    fn store_file(&self) -> PathBuf {
        self.dir.path().join(xai_grok_secrets::PLAINTEXT_FILE)
    }

    fn store(&self) -> Credentials {
        if !self.store_file().exists() {
            return Credentials::default();
        }
        xai_grok_secrets::open_default().unwrap().load().unwrap()
    }

    fn store_ids(&self) -> BTreeSet<String> {
        self.store().values.into_keys().collect()
    }

    fn store_never_opened(&self) -> bool {
        !self.dir.path().join(xai_grok_secrets::LOCK_FILE).exists() && !self.store_file().exists()
    }
}

fn gw() -> ModelKeySlot {
    ModelKeySlot::provider("gw")
}

fn key(text: &str) -> Zeroizing<String> {
    Zeroizing::new(text.to_owned())
}

#[tokio::test]
#[serial_test::serial]
async fn setting_a_provider_key_writes_a_ref_and_stores_the_key_bound_to_its_base_url() {
    let home = Home::new(GW);

    let set = set_model_api_key(gw(), key(KEY)).await.unwrap();

    assert_eq!("https://api.example.com:443", set.bound_to);
    assert_eq!(
        (None, vec!["env_key"]),
        (set.replaced, set.shadowed.clone())
    );
    let text = home.text();
    assert!(
        text.contains("# gateways") && text.contains("# the gateway"),
        "{text}"
    );
    assert!(!text.contains(KEY), "{text}");
    assert_eq!(Some(set.key_ref.to_string()), home.written(&gw()));
    let stored = &home.store().values[&set.key_ref.id()];
    assert_eq!(
        (
            KEY,
            "user",
            "model_providers.gw",
            "url:https://api.example.com:443"
        ),
        (
            stored.value.as_str(),
            stored.origin.as_str(),
            stored.server.as_str(),
            stored.dest.as_str()
        )
    );
    let resolved = resolve_blocking(
        &StoredApiKey {
            text: set.key_ref.to_string(),
            slot: Some(gw()),
        },
        "https://api.example.com/v1",
    )
    .unwrap();
    assert_eq!(KEY, resolved.as_str());
}

#[tokio::test]
#[serial_test::serial]
async fn a_model_key_is_bound_to_the_models_own_base_url() {
    let home = Home::new(&format!(
        "{GW}\n[model.direct]\nmodel = \"direct-routing\"\nbase_url = \
         \"http://127.0.0.1:8080/v1\"\napi_key = \"{KEY}\"\n"
    ));
    let slot = ModelKeySlot::model("direct");

    let set = set_model_api_key(slot.clone(), key("sk-new"))
        .await
        .unwrap();

    assert_eq!("http://127.0.0.1:8080", set.bound_to);
    assert_eq!(Some(ApiKeyKind::Text), set.replaced);
    assert_eq!(Some(set.key_ref.to_string()), home.written(&slot));
    assert!(!home.text().contains(KEY));
}

#[test]
#[serial_test::serial]
fn setting_it_again_drops_the_old_key_only_after_the_new_config_is_written() {
    let home = Home::new(GW);
    let path = home.config();
    let first = set_text(&path, GW, &gw(), key("sk-first"), &|text| {
        std::fs::write(&path, text)
    })
    .unwrap();
    let at_publish = Cell::new(BTreeSet::new());

    let second = set_text(&path, &home.text(), &gw(), key("sk-second"), &|text| {
        at_publish.set(home.store_ids());
        std::fs::write(&path, text)
    })
    .unwrap();

    assert_eq!(Some(ApiKeyKind::StoredKey), second.replaced);
    assert_eq!(
        BTreeSet::from([first.key_ref.id(), second.key_ref.id()]),
        at_publish.take()
    );
    assert_eq!(BTreeSet::from([second.key_ref.id()]), home.store_ids());
    assert!(matches!(second.old_key_deleted, Some(Ok(true))));
}

#[test]
#[serial_test::serial]
fn a_failed_config_write_takes_the_new_key_out_again() {
    let home = Home::new(GW);

    let err = set_text(&home.config(), GW, &gw(), key(KEY), &|_| {
        Err(std::io::Error::other("disk full"))
    })
    .unwrap_err();

    assert!(err.to_string().contains("disk full"), "{err}");
    assert!(!err.to_string().contains(KEY), "{err}");
    assert!(home.store().values.is_empty());
    assert_eq!(GW, home.text());
}

#[tokio::test]
#[serial_test::serial]
async fn a_table_that_is_not_in_config_toml_is_refused_and_nothing_is_stored() {
    let home = Home::new("[model_providers.other]\nbase_url = \"https://x.example/v1\"\n");

    let err = set_model_api_key(gw(), key(KEY)).await.unwrap_err();

    assert_eq!(
        format!(
            "add [model_providers.gw] to {} first",
            home.config().display()
        ),
        err.to_string()
    );
    assert!(home.store_never_opened());
}

/// A key is bound to the host the agent sends it to: a provider with no such host, or one the
/// agent does not load, gets no key.
#[tokio::test]
#[serial_test::serial]
async fn a_provider_without_a_host_or_that_the_agent_does_not_load_is_refused() {
    for (config, reason) in [
        (
            "[model_providers.gw]\nbase_url = \"unix:/run/gw.sock\"\n",
            ModelKeySkip::NoHost,
        ),
        (
            "[model_providers.gw]\nenv_key = \"GW_KEY\"\n",
            ModelKeySkip::NoHost,
        ),
        (
            "[model_providers.gw]\nbase_url = 5\n",
            ModelKeySkip::NotLoaded,
        ),
    ] {
        let home = Home::new(config);

        let err = set_model_api_key(gw(), key(KEY)).await.unwrap_err();

        assert!(
            matches!(
                &err,
                ModelKeyWriteError::Unbindable { reason: got, .. } if *got == reason
            ),
            "{config}: {err}"
        );
        assert!(home.store_never_opened(), "{config}");
        assert!(!home.text().contains("api_key"), "{config}");
    }
}

/// What the replaced `api_key` held decides the summary: a key written as text, also as a
/// `${VAR:-text}` fallback or with `$$`, is one to rotate; a ref another table made is not this
/// table's key.
#[tokio::test]
#[serial_test::serial]
async fn setting_a_key_reports_what_the_field_held() {
    for (written, kind) in [
        ("${GW_KEY:-sk-old}", ApiKeyKind::Text),
        ("sk-$$old", ApiKeyKind::Text),
        ("${GW_KEY}", ApiKeyKind::Variable),
        ("  ", ApiKeyKind::Empty),
        (
            "secret:model_providers.other.api_key.0a0b0c0d",
            ApiKeyKind::OtherSecret,
        ),
    ] {
        let _home = Home::new(&format!(
            "[model_providers.gw]\nbase_url = \"https://api.example.com/v1\"\napi_key = \"{written}\"\n"
        ));

        let set = set_model_api_key(gw(), key(KEY)).await.unwrap();

        assert_eq!(Some(kind), set.replaced, "{written}");
        assert!(set.old_key_deleted.is_none(), "{written}");
    }
}

#[tokio::test]
#[serial_test::serial]
async fn setting_a_provider_key_names_the_auth_helper_it_comes_before() {
    let _home = Home::new(&format!(
        "{GW}\n[model_providers.gw.auth]\ncommand = \"printf gw-token\"\n"
    ));

    let set = set_model_api_key(gw(), key(KEY)).await.unwrap();

    assert_eq!(vec!["env_key", "auth"], set.shadowed);
}

#[tokio::test]
#[serial_test::serial]
async fn removing_a_key_deletes_the_field_and_its_stored_key() {
    let home = Home::new(GW);
    set_model_api_key(gw(), key(KEY)).await.unwrap();

    let removed = remove_model_api_key(gw()).await.unwrap();

    assert_eq!(Some(ApiKeyKind::StoredKey), removed.removed);
    assert!(matches!(removed.stored_key_deleted, Some(Ok(true))));
    assert_eq!(None, home.written(&gw()));
    assert!(home.text().contains("# the gateway"));
    assert!(home.store().values.is_empty());

    let again = remove_model_api_key(gw()).await.unwrap();
    assert_eq!(None, again.removed);
}

#[tokio::test]
#[serial_test::serial]
async fn removing_a_key_written_as_text_never_opens_the_store() {
    let home = Home::new(&format!(
        "[model_providers.gw]\nbase_url = \"https://api.example.com/v1\"\napi_key = \"{KEY}\"\n"
    ));

    let removed = remove_model_api_key(gw()).await.unwrap();

    assert_eq!(Some(ApiKeyKind::Text), removed.removed);
    assert!(removed.stored_key_deleted.is_none());
    assert!(!home.text().contains(KEY));
    assert!(home.store_never_opened());
}

/// `a.b` and `a_b` share the label `a_b`: a ref copied from one into the other names the same id,
/// but the store binds the key to its exact table.
#[tokio::test]
#[serial_test::serial]
async fn removing_a_ref_copied_from_a_table_with_the_same_label_keeps_that_tables_key() {
    let tables = "[model.a_b]\nmodel = \"x\"\nbase_url = \"https://a.example/v1\"\n\n[model.\"a.b\"]\nmodel = \"y\"\nbase_url = \"https://a.example/v1\"\n";
    let home = Home::new(tables);
    let set = set_model_api_key(ModelKeySlot::model("a_b"), key(KEY))
        .await
        .unwrap();
    std::fs::write(
        home.config(),
        format!("{}api_key = \"{}\"\n", home.text(), set.key_ref),
    )
    .unwrap();
    assert_eq!(
        Some(set.key_ref.to_string()),
        home.written(&ModelKeySlot::model("a.b"))
    );

    let removed = remove_model_api_key(ModelKeySlot::model("a.b"))
        .await
        .unwrap();

    assert!(matches!(removed.stored_key_deleted, Some(Ok(false))));
    assert_eq!(BTreeSet::from([set.key_ref.id()]), home.store_ids());
}

/// Only a key the user config stored for this exact table is deleted with its ref.
#[tokio::test]
#[serial_test::serial]
async fn removing_a_ref_whose_stored_key_has_another_origin_keeps_that_key() {
    let home = Home::new(GW);
    let set = set_model_api_key(gw(), key(KEY)).await.unwrap();
    xai_grok_secrets::open_default()
        .unwrap()
        .update(|credentials| {
            credentials
                .values
                .get_mut(&set.key_ref.id())
                .unwrap()
                .origin = "project:/work".to_owned();
            Ok::<_, SecretsError>(())
        })
        .unwrap();

    let removed = remove_model_api_key(gw()).await.unwrap();

    assert!(matches!(removed.stored_key_deleted, Some(Ok(false))));
    assert_eq!(BTreeSet::from([set.key_ref.id()]), home.store_ids());
}

const MIGRATE: &str = r#"# keys
[model_providers.gw]
base_url = "https://api.example.com/v1"
api_key = "sk-gw-SENTINEL-91aa" # move me

[model_providers.var]
base_url = "https://var.example/v1"
api_key = "${MIGRATE_VAR_KEY}"

[model_providers.fallback]
base_url = "https://fb.example/v1"
api_key = "${MIGRATE_FB_KEY:-sk-fallback}"

[model_providers.setvar]
base_url = "https://sv.example/v1"
api_key = "sk-$MIGRATE_SET_VAR"

[model_providers.socket]
base_url = "unix:/run/gw.sock"
api_key = "sk-socket"

[model.own]
model = "own-routing"
base_url = "https://own.example/v1"
api_key = "sk-own$$x"

[model.blank]
model = "blank-routing"
base_url = "https://blank.example/v1"
api_key = "  "
"#;

#[tokio::test]
#[serial_test::serial]
async fn migrate_moves_literal_api_keys_and_leaves_variables_refs_and_fallbacks() {
    let _set = xai_grok_test_support::EnvGuard::set("MIGRATE_SET_VAR", "set");
    let home = Home::new(MIGRATE);

    let migration = migrate_model_keys().await.unwrap();

    assert_eq!(
        vec![
            (gw(), "https://api.example.com:443".to_owned()),
            (
                ModelKeySlot::model("own"),
                "https://own.example:443".to_owned()
            ),
        ],
        migration.moved
    );
    let skipped: Vec<(ModelKeySlot, ModelKeySkip)> = migration.skipped.clone();
    assert_eq!(3, skipped.len(), "{skipped:?}");
    assert_eq!(
        (
            ModelKeySlot::provider("fallback"),
            ModelKeySkip::EnvFallback
        ),
        skipped[0]
    );
    assert_eq!(
        (
            ModelKeySlot::provider("setvar"),
            ModelKeySkip::NamesSetVariable
        ),
        skipped[1]
    );
    assert_eq!(ModelKeySlot::provider("socket"), skipped[2].0);
    let text = home.text();
    assert!(
        text.contains("# keys") && text.contains("# move me"),
        "{text}"
    );
    assert!(
        !text.contains("SENTINEL") && !text.contains("sk-own"),
        "{text}"
    );
    assert!(text.contains("${MIGRATE_VAR_KEY}") && text.contains("api_key = \"  \""));
    let store = home.store();
    let value_of = |slot: &ModelKeySlot| {
        let id = ModelKeyRef::parse(&home.written(slot).unwrap())
            .unwrap()
            .id();
        store.values[&id].value.to_string()
    };
    assert_eq!("sk-gw-SENTINEL-91aa", value_of(&gw()));
    assert_eq!("sk-own$x", value_of(&ModelKeySlot::model("own")));

    let store_bytes = std::fs::read(home.store_file()).unwrap();
    let again = migrate_model_keys().await.unwrap();
    assert!(again.moved.is_empty());
    assert_eq!(migration.skipped, again.skipped);
    assert_eq!(text, home.text());
    assert_eq!(store_bytes, std::fs::read(home.store_file()).unwrap());
}

#[tokio::test]
#[serial_test::serial]
async fn migrate_with_nothing_to_move_never_opens_the_store() {
    let config = "[model_providers.var]\nbase_url = \"https://var.example/v1\"\napi_key = \
                  \"${MIGRATE_VAR_KEY}\"\n\n[model.r]\nmodel = \"r\"\nbase_url = \
                  \"https://r.example/v1\"\napi_key = \"secret:model.r.api_key.0a0b0c0d\"\n";
    let home = Home::new(config);

    let migration = migrate_model_keys().await.unwrap();

    assert_eq!(
        (true, true),
        (migration.moved.is_empty(), migration.skipped.is_empty())
    );
    assert_eq!(config, home.text());
    assert!(home.store_never_opened());
}

#[tokio::test]
#[serial_test::serial]
async fn migrate_that_only_leaves_keys_as_text_never_opens_the_store() {
    let config = "[model_providers.fb]\nbase_url = \"https://fb.example/v1\"\napi_key = \
                  \"${MIGRATE_FB_KEY:-sk-fallback}\"\n";
    let home = Home::new(config);

    let migration = migrate_model_keys().await.unwrap();

    assert!(migration.moved.is_empty());
    assert_eq!(
        vec![(ModelKeySlot::provider("fb"), ModelKeySkip::EnvFallback)],
        migration.skipped
    );
    assert_eq!(config, home.text());
    assert!(home.store_never_opened());
}
