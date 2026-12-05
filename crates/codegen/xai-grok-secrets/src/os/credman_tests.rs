use std::time::Duration;

use super::*;
use crate::key::KeyFetcher;
use crate::os::fake::FakeKeyStore;

const NO_SESSION_TEXT: &str = "A specified logon session does not exist. It may already have been \
                               terminated. (0x80070520)";

#[test]
fn a_logon_with_no_credential_set_says_so_and_never_asks_to_unlock() {
    let read = failure(
        Some(ERROR_NO_SUCH_LOGON_SESSION),
        NO_SESSION_TEXT.to_owned(),
    );
    assert!(!read.is_reachable(), "auto falls back to the file store");
    let keys = FakeKeyStore::new();
    keys.answer_reads(Some(read));
    let err = KeyFetcher::new(keys, "account".to_owned(), Duration::from_secs(5))
        .fetch()
        .unwrap_err();
    assert_eq!(err.status(), "credentials_locked", "still fails closed");
    assert_eq!(
        err.reason(),
        Some("no_session"),
        "what a status surface tells apart from a locked store"
    );
    let text = err.to_string();
    assert!(
        text.contains("not available in this logon session"),
        "{text}"
    );
    assert!(text.contains("SSH"), "{text}");
    assert!(!text.contains("unlock"), "{text}");
    assert!(!text.contains("locked"), "{text}");
}

#[test]
fn every_known_code_has_its_state_and_the_rest_keep_the_os_message() {
    let detail = || "the OS message".to_owned();
    assert!(matches!(
        failure(Some(ERROR_NOT_FOUND), detail()),
        KeyRead::NotFound
    ));
    assert!(matches!(
        failure(Some(ERROR_ACCESS_DENIED), detail()),
        KeyRead::Denied
    ));
    assert!(matches!(
        failure(Some(ERROR_TIMEOUT), detail()),
        KeyRead::TimedOut
    ));
    for code in [Some(87), Some(1004), None] {
        assert!(
            matches!(failure(code, detail()), KeyRead::Failed { detail } if detail == "the OS message"),
            "{code:?}"
        );
    }

    assert!(matches!(
        delete_failure(Some(ERROR_NOT_FOUND), detail()),
        KeyDelete::NotFound
    ));
    assert!(matches!(
        delete_failure(Some(ERROR_ACCESS_DENIED), detail()),
        KeyDelete::Denied
    ));
    assert!(matches!(
        delete_failure(Some(ERROR_TIMEOUT), detail()),
        KeyDelete::Failed { .. }
    ));
    // A write with no CRED_PRESERVE_CREDENTIAL_BLOB flag has no item to miss.
    assert!(matches!(
        add_failure(Some(ERROR_NOT_FOUND), detail()),
        KeyAdd::Failed { .. }
    ));
    assert!(matches!(
        add_failure(Some(ERROR_ACCESS_DENIED), detail()),
        KeyAdd::Denied
    ));
}

#[test]
fn a_write_or_delete_in_a_logon_with_no_credential_set_is_no_session() {
    assert!(matches!(
        add_failure(
            Some(ERROR_NO_SUCH_LOGON_SESSION),
            NO_SESSION_TEXT.to_owned()
        ),
        KeyAdd::NoSession
    ));
    assert!(matches!(
        delete_failure(
            Some(ERROR_NO_SUCH_LOGON_SESSION),
            NO_SESSION_TEXT.to_owned()
        ),
        KeyDelete::NoSession
    ));
}
