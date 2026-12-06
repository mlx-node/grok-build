use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::{
    ForcedExit, HeadlessSignals, SignalRoute, SignalSource, forced_exit, route_signal,
    spawn_watcher,
};

impl SignalSource for mpsc::UnboundedReceiver<i32> {
    async fn next_code(&mut self) -> i32 {
        self.recv().await.expect("the test holds the sender")
    }
}

fn uninstalled_signals() -> HeadlessSignals {
    HeadlessSignals {
        handoff: Arc::default(),
    }
}

#[test]
fn signal_parked_while_deferred_is_claimed_on_release() {
    let signals = uninstalled_signals();
    let deferred_exit = signals.defer_exit();

    assert_eq!(SignalRoute::Pending, route_signal(&signals.handoff, 143));
    assert_eq!(Some(143), deferred_exit.release());
}

#[test]
fn deferred_turn_wakes_only_once_a_signal_is_parked() {
    let signals = uninstalled_signals();
    let deferred_exit = signals.defer_exit();
    let mut signalled = pin!(deferred_exit.signalled());
    let mut context = Context::from_waker(Waker::noop());

    assert_eq!(Poll::Pending, signalled.as_mut().poll(&mut context));
    assert_eq!(SignalRoute::Pending, route_signal(&signals.handoff, 130));
    assert_eq!(Poll::Ready(()), signalled.as_mut().poll(&mut context));
}

#[tokio::test(start_paused = true)]
async fn parked_signal_waits_for_the_turn_and_a_second_signal_exits_at_once() {
    let signals = uninstalled_signals();
    let _deferred_exit = signals.defer_exit();
    let (sender, mut received) = mpsc::unbounded_channel();
    let mut forced = pin!(forced_exit(&mut received, &signals.handoff));

    sender.send(143).expect("the receiver is alive");
    let during_turn_cleanup =
        tokio::time::timeout(Duration::from_secs(24 * 60 * 60), forced.as_mut()).await;
    assert_eq!(None, during_turn_cleanup.ok());

    sender.send(130).expect("the receiver is alive");
    let after_second_signal = tokio::time::timeout(Duration::from_secs(1), forced).await;
    assert_eq!(
        Some(ForcedExit {
            code: 130,
            after_parked: true
        }),
        after_second_signal.ok()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn signal_exits_while_the_run_blocks_its_only_worker() {
    let (sender, received) = mpsc::unbounded_channel();
    let (exited, exit_code) = std::sync::mpsc::channel();
    spawn_watcher(
        move || received,
        Arc::default(),
        async {},
        move |code| {
            exited.send(code).expect("the test waits for the exit");
        },
    )
    .await
    .expect("the watcher starts");

    sender.send(143).expect("the watcher is listening");

    assert_eq!(Ok(143), exit_code.recv_timeout(Duration::from_secs(5)));
}

/// The watcher of `signals`, with a `before_exit` that reports its start and then waits until
/// `finish` is sent or dropped. Returns the senders of signals, the starts and the exit codes.
async fn watch_with_before_exit(
    signals: &HeadlessSignals,
    finish: std::sync::mpsc::Receiver<()>,
) -> (
    mpsc::UnboundedSender<i32>,
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Receiver<i32>,
) {
    let (sender, received) = mpsc::unbounded_channel();
    let (started, before_exit_started) = std::sync::mpsc::channel();
    let (exited, exit_code) = std::sync::mpsc::channel();
    let before_exit = async move {
        started.send(()).expect("the test is listening");
        tokio::task::spawn_blocking(move || {
            let _ = finish.recv();
        })
        .await
        .expect("the wait for the test");
    };
    spawn_watcher(
        move || received,
        Arc::clone(&signals.handoff),
        before_exit,
        move |code| {
            exited.send(code).expect("the test waits for the exit");
        },
    )
    .await
    .expect("the watcher starts");
    (sender, before_exit_started, exit_code)
}

/// A signal outside a turn exits once `before_exit` is done (the notices no later run can print).
#[tokio::test(flavor = "current_thread")]
async fn a_signal_outside_a_turn_exits_after_before_exit() {
    let signals = uninstalled_signals();
    let (finish, finished) = std::sync::mpsc::channel();
    let (sender, before_exit_started, exit_code) = watch_with_before_exit(&signals, finished).await;

    sender.send(143).expect("the watcher is listening");

    assert_eq!(
        Ok(()),
        before_exit_started.recv_timeout(Duration::from_secs(5))
    );
    assert_eq!(
        Err(std::sync::mpsc::RecvTimeoutError::Timeout),
        exit_code.recv_timeout(Duration::from_millis(200)),
        "the exit waits for before_exit"
    );
    finish.send(()).expect("before_exit is waiting");
    assert_eq!(Ok(143), exit_code.recv_timeout(Duration::from_secs(5)));
}

/// A second signal while `before_exit` runs exits at once, with its own code.
#[tokio::test(flavor = "current_thread")]
async fn a_second_signal_cuts_before_exit_short() {
    let signals = uninstalled_signals();
    let (_finish, finished) = std::sync::mpsc::channel();
    let (sender, before_exit_started, exit_code) = watch_with_before_exit(&signals, finished).await;

    sender.send(143).expect("the watcher is listening");
    assert_eq!(
        Ok(()),
        before_exit_started.recv_timeout(Duration::from_secs(5))
    );
    sender.send(130).expect("the watcher is listening");

    assert_eq!(Ok(130), exit_code.recv_timeout(Duration::from_secs(5)));
}

/// The run ends the turn of a parked signal and prints the notices itself: a second signal exits
/// at once, without `before_exit`.
#[tokio::test(flavor = "current_thread")]
async fn a_signal_after_a_parked_one_exits_without_before_exit() {
    let signals = uninstalled_signals();
    let _deferred_exit = signals.defer_exit();
    let (_finish, finished) = std::sync::mpsc::channel();
    let (sender, before_exit_started, exit_code) = watch_with_before_exit(&signals, finished).await;

    sender.send(143).expect("the watcher is listening");
    sender.send(130).expect("the watcher is listening");

    assert_eq!(Ok(130), exit_code.recv_timeout(Duration::from_secs(5)));
    assert_eq!(
        Err(std::sync::mpsc::TryRecvError::Disconnected),
        before_exit_started.try_recv()
    );
}

/// The store notices bound their wait with a timer: on a watcher runtime without one, they panic
/// the watcher and the signal never exits.
#[tokio::test(flavor = "current_thread")]
async fn a_signal_exits_after_store_notices_bounded_by_a_timer() {
    let (sender, received) = mpsc::unbounded_channel();
    let (exited, exit_code) = std::sync::mpsc::channel();
    spawn_watcher(
        move || received,
        Arc::default(),
        async {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            crate::headless::credential_notices::write_store_notices_until(
                Vec::new,
                deadline,
                &mut Vec::new(),
            )
            .await;
        },
        move |code| {
            exited.send(code).expect("the test waits for the exit");
        },
    )
    .await
    .expect("the watcher starts");

    sender.send(143).expect("the watcher is listening");

    assert_eq!(Ok(143), exit_code.recv_timeout(Duration::from_secs(5)));
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn install_claims_every_mapped_signal() {
    let _signals = HeadlessSignals::install()
        .await
        .expect("the watcher starts");

    let unclaimed: Vec<libc::c_int> = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP]
        .into_iter()
        .filter(|signal| {
            let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
            assert_eq!(0, unsafe {
                libc::sigaction(*signal, std::ptr::null(), &mut action)
            });
            action.sa_sigaction == libc::SIG_DFL
        })
        .collect();

    assert_eq!(Vec::<libc::c_int>::new(), unclaimed);
}
