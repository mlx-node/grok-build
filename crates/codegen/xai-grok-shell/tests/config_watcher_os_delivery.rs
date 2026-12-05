//! The OS delivers a `config.toml` write to the real config watcher, on every OS.
//!
//! A binary of its own: cargo runs test binaries one at a time, so no sibling test churns temp
//! files while this one waits. Under the lib suite's churn fseventsd hands a watched write to every
//! FSEvents client seconds to over a minute late, so the lib suite checks OS delivery on Linux only.

use std::time::{Duration, Instant};

use xai_grok_shell::config::watcher::{ConfigChangeEvent, ConfigFileWatcher};

/// The longest wait for the event, not the expected delay: an idle machine delivers in tens of
/// milliseconds, and the wait ends as soon as the event arrives.
const DELIVERY_BOUND: Duration = Duration::from_secs(30);

const DEBOUNCE: Duration = Duration::from_millis(50);

#[tokio::test]
async fn a_config_toml_write_reaches_the_config_watcher() {
    let home = tempfile::TempDir::new().unwrap();
    let (_watcher, mut rx) = ConfigFileWatcher::start(home.path(), &[], None, Some(DEBOUNCE))
        .expect("the OS file watcher starts");

    let written = Instant::now();
    std::fs::write(home.path().join("config.toml"), "version = 1\n").unwrap();

    let deadline = tokio::time::Instant::from_std(written + DELIVERY_BOUND);
    let mut others = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Some(ConfigChangeEvent::GlobalConfigChanged)) => break,
            Ok(Some(other)) => others.push(other),
            Ok(None) => panic!("the watcher stopped before the write reached it; got {others:?}"),
            Err(_) => panic!(
                "no GlobalConfigChanged within {DELIVERY_BOUND:?} of the write; got {others:?}"
            ),
        }
    }
    println!(
        "config.toml write reached the watcher after {} ms ({} ms debounce)",
        written.elapsed().as_millis(),
        DEBOUNCE.as_millis()
    );
}
