use std::io::ErrorKind;
use std::time::Duration;

use super::*;
use crate::key::KeyFetcher;
use crate::os::fake::FakeKeyStore;

fn detail() -> String {
    "the zbus message".to_owned()
}

fn no_session_answers() -> Vec<Failure> {
    vec![
        connect_failure(Some(ErrorKind::NotFound), detail()),
        connect_failure(Some(ErrorKind::ConnectionRefused), detail()),
        call_failure(Some(SERVICE_UNKNOWN), false, detail()),
        call_failure(Some(NAME_HAS_NO_OWNER), false, detail()),
    ]
}

#[test]
fn no_session_bus_and_no_secret_service_are_no_session_and_never_ask_to_unlock() {
    for failure in no_session_answers() {
        assert!(matches!(failure, Failure::NoSession));
    }
    for failure in no_session_answers() {
        assert!(matches!(failure.add(), KeyAdd::NoSession));
    }
    for failure in no_session_answers() {
        assert!(matches!(failure.delete(), KeyDelete::NoSession));
    }
    for failure in no_session_answers() {
        let read = failure.read();
        assert!(matches!(read, KeyRead::NoSession));
        assert!(!read.is_reachable(), "auto falls back to the file store");
        let keys = FakeKeyStore::new();
        keys.answer_reads(Some(read));
        let err = KeyFetcher::new(keys, "account".to_owned(), Duration::from_secs(5))
            .fetch()
            .unwrap_err();
        assert_eq!(err.status(), "credentials_locked", "still fails closed");
        assert_eq!(err.reason(), Some("no_session"));
        let text = err.to_string();
        assert!(!text.contains("unlock"), "{text}");
        assert!(!text.contains("locked"), "{text}");
    }
}

#[test]
fn each_known_error_name_has_its_state_and_the_rest_keep_the_message() {
    let named = |name| call_failure(Some(name), false, detail());
    assert!(matches!(named(IS_LOCKED), Failure::Locked));
    assert!(matches!(named(ACCESS_DENIED), Failure::Denied));
    assert!(matches!(named(KEYRING_DENIED), Failure::Denied));
    assert!(matches!(named(NO_SUCH_OBJECT), Failure::Gone));
    assert!(matches!(named(UNKNOWN_OBJECT), Failure::Gone));
    for name in [
        Some("org.freedesktop.DBus.Error.UnknownMethod"),
        Some("org.freedesktop.DBus.Error.Spawn.ChildExited"),
        None,
    ] {
        assert!(
            matches!(
                call_failure(name, false, detail()),
                Failure::Failed { detail } if detail == "the zbus message"
            ),
            "{name:?}"
        );
    }
    for kind in [
        Some(ErrorKind::PermissionDenied),
        Some(ErrorKind::InvalidData),
        None,
    ] {
        assert!(
            matches!(
                connect_failure(kind, detail()),
                Failure::Failed { detail } if detail == "the zbus message"
            ),
            "{kind:?}"
        );
    }

    assert!(matches!(named(IS_LOCKED).read(), KeyRead::Locked));
    assert!(matches!(named(IS_LOCKED).add(), KeyAdd::Locked));
    assert!(matches!(named(IS_LOCKED).delete(), KeyDelete::Locked));
    assert!(matches!(named(ACCESS_DENIED).read(), KeyRead::Denied));
    assert!(matches!(named(ACCESS_DENIED).add(), KeyAdd::Denied));
    assert!(matches!(named(ACCESS_DENIED).delete(), KeyDelete::Denied));
    let gone = named(NO_SUCH_OBJECT).read();
    assert!(
        matches!(&gone, KeyRead::Failed { detail } if detail.contains("deleted while")),
        "{gone:?}"
    );
    assert!(matches!(named(NO_SUCH_OBJECT).add(), KeyAdd::Failed { .. }));
    assert!(
        matches!(named(NO_SUCH_OBJECT).delete(), KeyDelete::NotFound),
        "an item that went away needs no delete"
    );
}

#[test]
fn a_timeout_is_timed_out_for_a_read_and_a_failure_for_a_write() {
    let timeouts = || {
        [
            call_failure(None, true, detail()),
            call_failure(Some(NO_REPLY), false, detail()),
            call_failure(Some(TIMEOUT), false, detail()),
            call_failure(Some(TIMED_OUT), false, detail()),
            connect_failure(Some(ErrorKind::TimedOut), detail()),
        ]
    };
    for failure in timeouts() {
        assert!(matches!(failure.read(), KeyRead::TimedOut));
    }
    for failure in timeouts() {
        let add = failure.add();
        assert!(
            matches!(&add, KeyAdd::Failed { detail } if detail.contains("within 8 s")),
            "{add:?}"
        );
    }
    for failure in timeouts() {
        let delete = failure.delete();
        assert!(
            matches!(&delete, KeyDelete::Failed { detail } if detail.contains("within 8 s")),
            "{delete:?}"
        );
    }
    assert!(
        matches!(
            call_failure(Some(IS_LOCKED), true, detail()),
            Failure::TimedOut
        ),
        "a call that never answered has no error name to trust"
    );
}

#[test]
fn a_dismissed_prompt_is_denied_and_an_unanswered_one_stays_locked() {
    assert!(prompt_failure(PromptEnd::Completed).is_none());
    assert!(matches!(
        prompt_failure(PromptEnd::Dismissed),
        Some(Failure::Denied)
    ));
    assert!(matches!(
        prompt_failure(PromptEnd::Unanswered),
        Some(Failure::Locked)
    ));
    assert!(matches!(
        prompt_failure(PromptEnd::Broken("the stream ended".to_owned())),
        Some(Failure::Failed { detail }) if detail == "the stream ended"
    ));
}

#[test]
fn the_oldest_of_several_items_wins_whatever_their_order() {
    let items = [("/c/login/9", 5), ("/c/login/10", 3), ("/c/x/1", 3)];
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for order in orders {
        let listed: Vec<(String, u64)> = order
            .iter()
            .map(|&i| (items[i].0.to_owned(), items[i].1))
            .collect();
        let picked = oldest(&listed).expect("three items");
        assert_eq!(
            (listed[picked].0.as_str(), listed[picked].1),
            ("/c/login/10", 3),
            "{listed:?}"
        );
    }
    assert_eq!(oldest(&[]), None);
}

#[test]
fn a_secret_that_is_not_32_bytes_fails_without_its_bytes() {
    for len in [31, 33, 0] {
        let value = vec![0x5a; len];
        let read = key_from_secret(&value);
        let KeyRead::Failed { detail } = &read else {
            panic!("{len} bytes: {read:?}");
        };
        assert_eq!(detail, &format!("the key item holds {len} bytes, not 32"));
        assert!(!detail.contains("5a") && !detail.contains("90"), "{detail}");
    }
    let value: Vec<u8> = (0..32).collect();
    let KeyRead::Found(key) = key_from_secret(&value) else {
        panic!("32 bytes are a key");
    };
    assert_eq!(key.as_bytes().as_slice(), value.as_slice());
}

#[cfg(target_os = "linux")]
#[test]
fn the_linux_texts_name_the_secret_service_and_the_desktop_session() {
    let no_session = crate::SecretsError::NoSession.to_string();
    assert!(no_session.contains("Secret Service"), "{no_session}");
    assert!(no_session.contains("desktop session"), "{no_session}");
    assert!(!no_session.contains("unlock"), "{no_session}");
    assert!(!no_session.contains("locked"), "{no_session}");
    let denied = crate::SecretsError::Denied.to_string();
    assert!(denied.contains("keyring"), "{denied}");
    assert!(denied.contains("desktop session"), "{denied}");
}
