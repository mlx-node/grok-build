use std::fs::{File, Permissions};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use super::tighten_to_owner_only;
use crate::PLAINTEXT_FILE;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn file_with_mode(path: &Path, mode: u32) {
    std::fs::write(path, "{}").unwrap();
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn tighten_opened(home: &Path, name: &Path, opened: &Path) {
    let file = File::open(opened).unwrap();
    let metadata = file.metadata().unwrap();
    tighten_to_owner_only(home, name, &file, &metadata);
}

/// The store name can lead to another file by the time a read tightens what it opened: the link
/// it opened through was replaced by the home's own file. The file read is then left as it is: it
/// was reached through a link that pointed outside the home.
#[test]
fn a_name_that_leads_to_another_file_after_the_open_leaves_the_opened_file_as_it_is() {
    let home = tempfile::tempdir().unwrap();
    let home = dunce::canonicalize(home.path()).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let opened = outside.path().join("shared.json");
    let name = home.join(PLAINTEXT_FILE);
    file_with_mode(&opened, 0o644);
    file_with_mode(&name, 0o644);

    tighten_opened(&home, &name, &opened);
    assert_eq!(mode(&opened), 0o644, "the file opened before the swap");
    assert_eq!(
        mode(&name),
        0o644,
        "the file the name leads to now was not read"
    );

    tighten_opened(&home, &name, &name);
    assert_eq!(mode(&name), 0o600, "the same name, read and tightened");

    file_with_mode(&name, 0o400);
    tighten_opened(&home, &name, &name);
    assert_eq!(mode(&name), 0o400, "no group or world bits: left as it is");
}
