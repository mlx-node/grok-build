//! Log capture for tests.

use std::sync::LazyLock;

/// While only one subscriber is registered, tracing-core caches a new callsite's interest from the
/// default subscriber of the thread that hits it first. With the scoped subscriber of
/// [`warnings_of`] as the only one, a callsite that another test thread hits first is cached as
/// never enabled, for every thread, and its warnings are lost here. A second subscriber that lives
/// as long as the process makes every callsite ask the subscriber of the thread it runs on.
static SECOND_SUBSCRIBER: LazyLock<tracing::Dispatch> =
    LazyLock::new(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));

/// Log output at WARN and above while `f` runs on this thread.
pub(crate) fn warnings_of<T>(f: impl FnOnce() -> T) -> (T, String) {
    LazyLock::force(&SECOND_SUBSCRIBER);
    #[derive(Clone, Default)]
    struct Logs(std::sync::Arc<parking_lot::Mutex<Vec<u8>>>);
    impl std::io::Write for Logs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let output = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(logs.0.lock().clone()).unwrap();
    (output, text)
}

#[test]
fn a_warning_is_captured_after_another_thread_hit_its_callsite_first() {
    fn warn() {
        tracing::warn!("first hit on another thread");
    }
    let ((), text) = warnings_of(|| {
        std::thread::spawn(warn).join().unwrap();
        warn();
    });
    assert!(text.contains("first hit on another thread"), "{text:?}");
}
