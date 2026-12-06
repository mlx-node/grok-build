use super::*;

const BINDING: ValueBinding<'static> = ValueBinding {
    origin: "user",
    server: "github",
    dest: "cmd:abc",
};

#[test]
fn a_new_ref_is_a_parseable_ref_for_the_slot() {
    let made = new_ref("github", SecretRefKind::Env, "GITHUB_TOKEN").expect("valid slot");
    let parsed = SecretRef::parse(&made.to_string()).expect("parses");
    assert_eq!(
        ("github", SecretRefKind::Env, "GITHUB_TOKEN"),
        (parsed.server(), parsed.kind(), parsed.name())
    );
    assert_ne!(
        made,
        new_ref("github", SecretRefKind::Env, "GITHUB_TOKEN").expect("valid slot"),
        "each new ref gets its own nonce"
    );
    assert!(new_ref("git.hub", SecretRefKind::Env, "T").is_none());
    assert!(new_ref("github", SecretRefKind::Header, "X Key").is_none());
}

#[test]
fn an_inserted_value_is_bound_to_its_origin_server_and_destination() {
    let mut credentials = Credentials::default();
    let secret_ref = new_ref("github", SecretRefKind::Env, "TOKEN").unwrap();
    assert!(credentials.insert_value(&secret_ref, Zeroizing::new("ghp_1".into()), BINDING));
    assert!(credentials.value_is_bound(&secret_ref, BINDING));
    for other in [
        ValueBinding {
            origin: "project:/p",
            ..BINDING
        },
        ValueBinding {
            server: "gitlab",
            ..BINDING
        },
        ValueBinding {
            dest: "cmd:def",
            ..BINDING
        },
    ] {
        assert!(!credentials.value_is_bound(&secret_ref, other), "{other:?}");
    }
    let stored = credentials.values.get(&secret_ref.id()).expect("stored");
    assert_eq!("ghp_1", stored.value.as_str());
    assert!(stored.created_at > 0);
}

#[test]
fn a_taken_id_is_never_overwritten() {
    let mut credentials = Credentials::default();
    let secret_ref = new_ref("github", SecretRefKind::Env, "TOKEN").unwrap();
    assert!(credentials.insert_value(&secret_ref, Zeroizing::new("first".into()), BINDING));
    assert!(!credentials.insert_value(&secret_ref, Zeroizing::new("second".into()), BINDING));
    assert_eq!(
        "first",
        credentials
            .values
            .get(&secret_ref.id())
            .unwrap()
            .value
            .as_str()
    );
}

#[test]
fn removing_values_counts_only_the_stored_ones() {
    let mut credentials = Credentials::default();
    let kept = new_ref("github", SecretRefKind::Env, "A").unwrap();
    let dropped = new_ref("github", SecretRefKind::Env, "B").unwrap();
    credentials.insert_value(&kept, Zeroizing::new("a".into()), BINDING);
    credentials.insert_value(&dropped, Zeroizing::new("b".into()), BINDING);
    let dropped_id = dropped.id();
    assert_eq!(
        1,
        credentials.remove_values([dropped_id.as_str(), "mcp.github.env.C.00000000"])
    );
    assert!(credentials.values.contains_key(&kept.id()));
    assert!(!credentials.values.contains_key(&dropped_id));
}

#[test]
fn removing_values_of_an_origin_leaves_other_origins_values() {
    let mut credentials = Credentials::default();
    let a = new_ref("github", SecretRefKind::Env, "TOKEN").unwrap();
    let b = new_ref("github", SecretRefKind::Env, "TOKEN").unwrap();
    credentials.insert_value(
        &a,
        Zeroizing::new("a".into()),
        ValueBinding {
            origin: "project:/a",
            ..BINDING
        },
    );
    credentials.insert_value(
        &b,
        Zeroizing::new("b".into()),
        ValueBinding {
            origin: "project:/b",
            ..BINDING
        },
    );
    let (a_id, b_id) = (a.id(), b.id());
    assert_eq!(
        1,
        credentials.remove_values_of_origin(
            [a_id.as_str(), b_id.as_str(), "mcp.github.env.C.00000000"],
            "project:/b"
        )
    );
    assert_eq!("a", credentials.values.get(&a_id).unwrap().value.as_str());
    assert!(!credentials.values.contains_key(&b_id));
}

#[test]
fn a_copy_is_bound_to_the_new_destination_and_the_old_value_stays() {
    let mut credentials = Credentials::default();
    let old = new_ref("x", SecretRefKind::Env, "T").unwrap();
    let from = ValueBinding {
        origin: "user",
        server: "x",
        dest: "cmd:old",
    };
    assert!(credentials.insert_value(&old, Zeroizing::new("v".into()), from));
    let new = new_ref("x", SecretRefKind::Env, "T").unwrap();

    assert!(credentials.copy_value(&old, from, &new, "cmd:new"));

    assert!(credentials.value_is_bound(&old, from));
    assert!(credentials.value_is_bound(
        &new,
        ValueBinding {
            dest: "cmd:new",
            ..from
        }
    ));
    assert_eq!("v", credentials.values[&new.id()].value.as_str());
}

#[test]
fn a_value_bound_elsewhere_or_a_taken_id_is_never_copied() {
    let mut credentials = Credentials::default();
    let from = ValueBinding {
        origin: "user",
        server: "x",
        dest: "cmd:old",
    };
    let old = new_ref("x", SecretRefKind::Env, "T").unwrap();
    assert!(credentials.insert_value(&old, Zeroizing::new("v".into()), from));
    let taken = new_ref("x", SecretRefKind::Env, "T").unwrap();
    assert!(credentials.insert_value(&taken, Zeroizing::new("w".into()), from));
    let unstored = new_ref("x", SecretRefKind::Env, "T").unwrap();
    let before = credentials.clone();

    for other in [
        ValueBinding {
            dest: "cmd:other",
            ..from
        },
        ValueBinding {
            origin: "project:/r",
            ..from
        },
        ValueBinding {
            server: "y",
            ..from
        },
    ] {
        let new = new_ref("x", SecretRefKind::Env, "T").unwrap();
        assert!(
            !credentials.copy_value(&old, other, &new, "cmd:new"),
            "{other:?}"
        );
    }
    let new = new_ref("x", SecretRefKind::Env, "T").unwrap();
    assert!(!credentials.copy_value(&unstored, from, &new, "cmd:new"));
    assert!(!credentials.copy_value(&old, from, &taken, "cmd:new"));
    assert!(before == credentials, "nothing changed");
}

#[test]
fn a_model_key_value_is_bound_to_its_table_owner() {
    use xai_grok_config::model_keys::{ModelKeyRef, ModelKeySlot};
    let slot = ModelKeySlot::model("gpt-5.1");
    let made = new_model_key_ref(&slot).expect("random source");
    assert!(made.names(&slot));
    assert_eq!(Some(&made), ModelKeyRef::parse(&made.to_string()).as_ref());
    assert_ne!(
        made,
        new_model_key_ref(&slot).expect("random source"),
        "each new ref gets its own nonce"
    );

    let owner = slot.owner();
    let binding = ValueBinding {
        origin: "user",
        server: &owner,
        dest: "url:https://api.example.com:443",
    };
    let mut credentials = Credentials::default();
    assert!(credentials.insert_value(&made, Zeroizing::new("sk-model".into()), binding));
    let stored = credentials
        .values
        .get(&made.id())
        .expect("stored under the ref's id");
    assert_eq!(
        ("sk-model", "user", "model.gpt-5.1"),
        (
            stored.value.as_str(),
            stored.origin.as_str(),
            stored.server.as_str()
        )
    );
    assert!(credentials.value_is_bound(&made, binding));
    let copied_table = ModelKeySlot::model("gpt-5_1").owner();
    assert!(
        !credentials.value_is_bound(
            &made,
            ValueBinding {
                server: &copied_table,
                ..binding
            }
        ),
        "a table with the same label is another owner"
    );
    assert!(!credentials.insert_value(&made, Zeroizing::new("other".into()), binding));
}
