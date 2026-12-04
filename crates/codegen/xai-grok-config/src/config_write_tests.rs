use super::*;

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn add_key(content: &str, key: &str) -> io::Result<Option<String>> {
    let mut table: toml::Table = toml::from_str(content).map_err(io::Error::other)?;
    table.insert(key.to_owned(), toml::Value::Boolean(true));
    Ok(Some(toml::to_string(&table).map_err(io::Error::other)?))
}

#[cfg(unix)]
#[test]
fn a_new_config_file_is_owner_only() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    edit_config_file(home.path(), &path, ConfigLeaf::Follow, |c| add_key(c, "a")).unwrap();
    assert_eq!(mode_of(&path), 0o600);
}

#[cfg(unix)]
#[test]
fn a_world_readable_config_file_becomes_owner_only_on_write() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, "a = 1\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    edit_config_file(home.path(), &path, ConfigLeaf::Replace, |c| add_key(c, "b")).unwrap();
    assert_eq!(mode_of(&path), 0o600);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("a = 1") && text.contains("b = true"),
        "{text}"
    );
}

#[test]
fn an_edit_that_returns_none_leaves_the_file_untouched() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, "keep = 1\n").unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    let wrote = edit_config_file::<io::Error>(home.path(), &path, ConfigLeaf::Follow, |_| Ok(None))
        .unwrap();
    assert!(!wrote);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "keep = 1\n");
    assert_eq!(
        std::fs::metadata(&path).unwrap().modified().unwrap(),
        before
    );
}

#[cfg(unix)]
#[test]
fn an_unreadable_config_file_is_never_overwritten() {
    use std::os::unix::fs::PermissionsExt as _;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    std::fs::write(&path, "secret = 1\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read_to_string(&path).is_ok() {
        // Running as root: permission bits do not stop the read.
        return;
    }
    let mut called = false;
    let result = edit_config_file(home.path(), &path, ConfigLeaf::Follow, |c| {
        called = true;
        add_key(c, "x")
    });
    assert!(result.is_err());
    assert!(
        !called,
        "the edit must not run on a file that could not be read"
    );
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "secret = 1\n");
}

#[test]
fn concurrent_writers_keep_every_edit() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("config.toml");
    let writers = 12;
    std::thread::scope(|scope| {
        for i in 0..writers {
            let (home, path) = (home.path(), path.as_path());
            scope.spawn(move || {
                edit_config_file(home, path, ConfigLeaf::Follow, |c| {
                    // Widen the read-modify-write window so an unlocked writer would lose edits.
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    add_key(c, &format!("k{i}"))
                })
                .unwrap();
            });
        }
    });
    let table: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for i in 0..writers {
        assert!(table.contains_key(&format!("k{i}")), "lost k{i}: {table:?}");
    }
}

#[test]
fn a_held_lock_excludes_another_holder_in_the_same_process() {
    let home = tempfile::tempdir().unwrap();
    let _held = ConfigWriteLock::acquire(home.path()).unwrap();
    let err = ConfigWriteLock::acquire(home.path()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
}

#[cfg(unix)]
#[test]
fn follow_writes_the_link_target_and_replace_swaps_the_link() {
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("dotfiles.toml");
    std::fs::write(&target, "a = 1\n").unwrap();

    let user = home.path().join("config.toml");
    std::os::unix::fs::symlink(&target, &user).unwrap();
    edit_config_file(home.path(), &user, ConfigLeaf::Follow, |c| add_key(c, "u")).unwrap();
    assert!(
        std::fs::symlink_metadata(&user)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(
        std::fs::read_to_string(&target)
            .unwrap()
            .contains("u = true")
    );
    assert_eq!(mode_of(&target), 0o600);

    let project = home.path().join("project.toml");
    std::os::unix::fs::symlink(&target, &project).unwrap();
    edit_config_file(home.path(), &project, ConfigLeaf::Replace, |c| {
        add_key(c, "p")
    })
    .unwrap();
    assert!(std::fs::symlink_metadata(&project).unwrap().is_file());
    assert!(
        !std::fs::read_to_string(&target)
            .unwrap()
            .contains("p = true")
    );
}

#[cfg(unix)]
#[test]
fn a_path_retargeted_after_the_read_is_not_written() {
    let home = tempfile::tempdir().unwrap();
    let first = home.path().join("first.toml");
    let second = home.path().join("second.toml");
    std::fs::write(&first, "").unwrap();
    std::fs::write(&second, "").unwrap();
    let link = home.path().join("config.toml");
    std::os::unix::fs::symlink(&first, &link).unwrap();

    let lock = ConfigWriteLock::acquire(home.path()).unwrap();
    let (dest, _) = read_config(&link, ConfigLeaf::Follow).unwrap();
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&second, &link).unwrap();
    assert!(lock.publish_to(&link, &dest, "x = 1\n").is_err());
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "");
}
