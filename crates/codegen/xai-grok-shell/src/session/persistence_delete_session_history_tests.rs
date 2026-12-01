use super::SessionDeletion;

#[test]
fn any_removed_reflects_either_location() {
    assert!(!SessionDeletion::default().any_removed());
    assert!(
        SessionDeletion {
            local_removed: true,
            remote_removed: false,
        }
        .any_removed()
    );
    assert!(
        SessionDeletion {
            local_removed: false,
            remote_removed: true,
        }
        .any_removed(),
    );
}
