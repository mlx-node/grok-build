//! Voice pipeline: mic capture goes to STT and transcripts come back as pager events.
//!
//! Two STT routes share one capture path, chosen per session by [`SttRoutes`]: streaming when `api.x.ai` accepts
//! the bearer, else the host's clip transcriber. The pager sees the same commands and events either way, plus
//! [`VoiceEvent::Transcribing`] after a clip stops.
//!
//! The pager drives capture with press/release commands.
//! They back both a toggle (`/voice`, `Ctrl+Shift+M`) and true push-to-talk (F12 hold), hence the `Ptt*` names.
//! A press may be followed by a release after a long hold or, for a toggle, a later stop.

use std::future::Future;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::auth::SharedVoiceAuth;
#[cfg(test)]
use crate::auth::VoiceAuthError;
use crate::config::VoiceConfig;
use crate::error::VoiceError;
#[cfg(test)]
use crate::event::VoiceRoute;
use crate::event::{TaggedVoiceEvent, VoiceEvent, VoiceSessionId};
use crate::transcriber::SharedClipTranscriber;

/// Commands from the pager event loop (toggle start/stop, or F12 push-to-talk).
#[derive(Debug, PartialEq, Eq)]
pub enum VoiceCommand {
    /// Begin a capture session (mic open until [`VoiceCommand::PttRelease`]); its events carry `session`.
    PttPress { session: VoiceSessionId },
    /// End the current capture session and deliver its transcript (`audio.done`, or the clip upload).
    PttRelease,
    /// Drop the current capture session without a transcript: the mic closes and no transcript is delivered. An
    /// interim request already in flight may have left the process; nothing further is sent.
    Abort,
    /// Tear down the pipeline task.
    Shutdown,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionEvents {
    session: VoiceSessionId,
    tx: mpsc::Sender<TaggedVoiceEvent>,
}

impl SessionEvents {
    pub(crate) async fn send(
        &self,
        event: VoiceEvent,
    ) -> Result<(), mpsc::error::SendError<TaggedVoiceEvent>> {
        self.tx
            .send(TaggedVoiceEvent {
                session: self.session,
                event,
            })
            .await
    }
}

/// The STT backends a pipeline may use, resolved again at every capture start so a login change mid-session
/// takes effect on the next press.
#[derive(Debug, Clone)]
pub struct SttRoutes {
    pub auth: SharedVoiceAuth,
    /// Whole-clip fallback for an account whose login the streaming socket refuses; `None` keeps that refusal
    /// as the user-facing error.
    pub clip_transcriber: Option<SharedClipTranscriber>,
}

/// Generic so the choice is made from the bearer alone (`RouteChoice<String>`, testable without a socket) before
/// the streaming leg connects.
#[cfg(test)]
#[derive(Debug)]
enum RouteChoice<S> {
    Streaming(S),
    Clip(SharedClipTranscriber),
}

#[cfg(test)]
impl<S> RouteChoice<S> {
    fn kind(&self) -> VoiceRoute {
        match self {
            RouteChoice::Streaming(_) => VoiceRoute::Streaming,
            RouteChoice::Clip(_) => VoiceRoute::Clip,
        }
    }
}

/// # Errors
///
/// [`VoiceError::Auth`] with the bearer error's own text when the streaming socket has no bearer and no clip
/// transcriber can stand in; a foreign login without a transcriber keeps its "needs an xAI credential" message.
#[cfg(test)]
fn choose_route(
    bearer: Result<String, VoiceAuthError>,
    clip_transcriber: Option<&SharedClipTranscriber>,
) -> Result<RouteChoice<String>, VoiceError> {
    match (bearer, clip_transcriber) {
        (Ok(bearer), _) => Ok(RouteChoice::Streaming(bearer)),
        (Err(VoiceAuthError::ForeignSession), Some(transcriber)) => {
            Ok(RouteChoice::Clip(transcriber.clone()))
        }
        (Err(error @ (VoiceAuthError::ForeignSession | VoiceAuthError::NotSignedIn)), _) => {
            Err(VoiceError::Auth(error.to_string()))
        }
    }
}

struct ActivePtt {
    finish_tx: mpsc::Sender<()>,
    reader: JoinHandle<()>,
}

/// The reader task owns the capture handle, so it stops the mic and sends `audio.done` (or uploads the clip) in one
/// place. Non-blocking: the clip reader stops receiving once it leaves collection, and a repeated release must not
/// stall this loop behind a slot it will never drain.
fn release(session: &ActivePtt) {
    if let Err(error) = session.finish_tx.try_send(()) {
        tracing::debug!(%error, "voice: release not delivered; the session is already stopping");
    }
}

/// Run until [`VoiceCommand::Shutdown`].
pub async fn run_voice_pipeline(
    config: VoiceConfig,
    routes: SttRoutes,
    mut cmd_rx: mpsc::Receiver<VoiceCommand>,
    event_tx: mpsc::Sender<TaggedVoiceEvent>,
) {
    let mut active: Option<ActivePtt> = None;

    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            VoiceCommand::Shutdown => break,
            // Dropping the reader closes the mic and the socket or upload with it; nothing more is sent for the session
            VoiceCommand::Abort => {
                if let Some(prev) = active.take() {
                    prev.reader.abort();
                }
            }
            VoiceCommand::PttPress { mut session } => {
                // Aborting drops the old reader's capture and STT session at once.
                if let Some(prev) = active.take() {
                    prev.reader.abort();
                }

                let mut events = SessionEvents {
                    session,
                    tx: event_tx.clone(),
                };
                let start = open_session(&config, &routes, &events);
                match race_start_with_next_command(start, &mut cmd_rx, &events).await {
                    StartOutcome::Opened(opened) => active = opened,
                    StartOutcome::Cancelled => {}
                    StartOutcome::Shutdown => break,
                    // The pager always sends a release between presses, so this is unreachable; start fresh defensively
                    StartOutcome::PressedAgain(next) => {
                        session = next;
                        events.session = session;
                        active = open_session(&config, &routes, &events).await;
                    }
                }
            }
            VoiceCommand::PttRelease => {
                if let Some(session) = active.as_ref() {
                    release(session);
                }
            }
        }
    }

    if let Some(session) = active {
        session.reader.abort();
    }
}

enum StartOutcome {
    /// The session opened (or failed with an `Error` event already sent), before any other command.
    Opened(Option<ActivePtt>),
    /// Released before the mic was ready; the start was dropped and [`VoiceEvent::CaptureCancelled`] sent.
    Cancelled,
    Shutdown,
    PressedAgain(VoiceSessionId),
}

/// `biased`: the start is polled first so a just-completed session is always kept (dropping it would leak its
/// reader). On a release the start future is dropped; a mic-open still in flight completes and its handle is
/// dropped, releasing the device. `CaptureCancelled` tells the pager nothing else follows.
async fn race_start_with_next_command(
    start: impl Future<Output = Option<ActivePtt>>,
    cmd_rx: &mut mpsc::Receiver<VoiceCommand>,
    events: &SessionEvents,
) -> StartOutcome {
    tokio::select! {
        biased;
        opened = start => StartOutcome::Opened(opened),
        next = cmd_rx.recv() => match next {
            Some(VoiceCommand::PttRelease | VoiceCommand::Abort) => {
                let _ = events.send(VoiceEvent::CaptureCancelled).await;
                StartOutcome::Cancelled
            }
            Some(VoiceCommand::Shutdown) | None => StartOutcome::Shutdown,
            Some(VoiceCommand::PttPress { session }) => StartOutcome::PressedAgain(session),
        },
    }
}

/// Open a capture session, emitting a `VoiceEvent::Error` (and returning `None`) on failure.
/// Extracted so the `PttPress` start can be raced against an incoming release in `select!` and reused for the defensive restart path.
async fn open_session(
    config: &VoiceConfig,
    routes: &SttRoutes,
    events: &SessionEvents,
) -> Option<ActivePtt> {
    match start_capture_session(config, routes, events).await {
        Ok(session) => Some(session),
        Err(e) => {
            let _ = events
                .send(VoiceEvent::Error {
                    message: e.to_string(),
                    hint: None,
                })
                .await;
            None
        }
    }
}

async fn start_capture_session(
    _config: &VoiceConfig,
    _routes: &SttRoutes,
    _events: &SessionEvents,
) -> Result<ActivePtt, VoiceError> {
    Err(VoiceError::Config(
        "voice audio capture disabled in this build".into(),
    ))
}

#[cfg(test)]
mod start_race_tests {
    use super::*;

    fn events() -> (SessionEvents, mpsc::Receiver<TaggedVoiceEvent>) {
        let (tx, rx) = mpsc::channel(4);
        (
            SessionEvents {
                session: VoiceSessionId(7),
                tx,
            },
            rx,
        )
    }

    /// Exactly `CaptureCancelled`, stamped with the session; never a `CaptureStarted` the pager would wait on.
    #[tokio::test]
    async fn release_during_start_is_reported_as_cancelled() {
        for cancel in [VoiceCommand::PttRelease, VoiceCommand::Abort] {
            let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
            let (events, mut rx) = events();
            cmd_tx.send(cancel).await.unwrap();

            let outcome =
                race_start_with_next_command(std::future::pending(), &mut cmd_rx, &events).await;

            assert!(matches!(outcome, StartOutcome::Cancelled));
            assert_eq!(
                Some(TaggedVoiceEvent {
                    session: VoiceSessionId(7),
                    event: VoiceEvent::CaptureCancelled,
                }),
                rx.recv().await
            );
            drop(events);
            assert_eq!(None, rx.recv().await, "nothing else is sent for the press");
        }
    }

    #[tokio::test]
    async fn completed_start_is_kept_over_a_queued_release() {
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let (events, mut rx) = events();
        cmd_tx.send(VoiceCommand::PttRelease).await.unwrap();

        let outcome =
            race_start_with_next_command(std::future::ready(None), &mut cmd_rx, &events).await;

        assert!(matches!(outcome, StartOutcome::Opened(None)));
        assert_eq!(
            Ok(VoiceCommand::PttRelease),
            cmd_rx.try_recv(),
            "the release stays queued for the session that just opened"
        );
        drop(events);
        assert_eq!(None, rx.recv().await);
    }

    /// Repeated releases for one session never block the command loop: the slot the reader stopped draining is left
    /// full and the release is dropped.
    #[tokio::test]
    async fn repeated_releases_do_not_block_the_command_loop() {
        let (finish_tx, _finish_rx) = mpsc::channel::<()>(1);
        let session = ActivePtt {
            finish_tx,
            reader: tokio::spawn(std::future::pending()),
        };
        for _ in 0..3 {
            release(&session);
        }
        session.reader.abort();
    }

    #[tokio::test]
    async fn shutdown_closed_channel_and_repress_end_the_start() {
        let (cmd_tx, mut cmd_rx) = mpsc::channel(4);
        let (events, _rx) = events();
        cmd_tx.send(VoiceCommand::Shutdown).await.unwrap();
        let outcome =
            race_start_with_next_command(std::future::pending(), &mut cmd_rx, &events).await;
        assert!(matches!(outcome, StartOutcome::Shutdown));

        cmd_tx
            .send(VoiceCommand::PttPress {
                session: VoiceSessionId(9),
            })
            .await
            .unwrap();
        let outcome =
            race_start_with_next_command(std::future::pending(), &mut cmd_rx, &events).await;
        assert!(matches!(
            outcome,
            StartOutcome::PressedAgain(VoiceSessionId(9))
        ));

        drop(cmd_tx);
        let outcome =
            race_start_with_next_command(std::future::pending(), &mut cmd_rx, &events).await;
        assert!(matches!(outcome, StartOutcome::Shutdown));
    }
}

#[cfg(test)]
mod route_tests {
    use std::future::{Future, ready};
    use std::pin::Pin;
    use std::sync::Arc;

    use super::*;
    use crate::transcriber::{AudioClip, ClipTranscriber, TranscribeError};

    #[derive(Debug)]
    struct StubTranscriber;

    impl ClipTranscriber for StubTranscriber {
        fn transcribe(
            &self,
            _clip: AudioClip,
        ) -> Pin<Box<dyn Future<Output = Result<String, TranscribeError>> + Send + '_>> {
            Box::pin(ready(Ok(String::new())))
        }
    }

    fn stub() -> SharedClipTranscriber {
        Arc::new(StubTranscriber)
    }

    #[test]
    fn xai_bearer_keeps_the_streaming_route() {
        let route = choose_route(Ok("xai-key".to_owned()), Some(&stub())).unwrap();
        assert_eq!(VoiceRoute::Streaming, route.kind());
        assert!(
            matches!(&route, RouteChoice::Streaming(bearer) if bearer == "xai-key"),
            "{route:?}"
        );
    }

    #[test]
    fn foreign_session_with_a_transcriber_takes_the_clip_route() {
        let transcriber = stub();
        let route = choose_route(Err(VoiceAuthError::ForeignSession), Some(&transcriber)).unwrap();
        assert_eq!(VoiceRoute::Clip, route.kind());
        let RouteChoice::Clip(chosen) = route else {
            panic!("expected the clip route: {route:?}");
        };
        assert!(
            Arc::ptr_eq(&chosen, &transcriber),
            "the host's transcriber is the one handed on"
        );
    }

    #[test]
    fn foreign_session_without_a_transcriber_is_the_credential_error() {
        let error = choose_route(Err(VoiceAuthError::ForeignSession), None).unwrap_err();
        assert_eq!(
            VoiceError::Auth(VoiceAuthError::ForeignSession.to_string()).to_string(),
            error.to_string()
        );
    }

    #[test]
    fn not_signed_in_is_an_error_even_with_a_transcriber() {
        let error = choose_route(Err(VoiceAuthError::NotSignedIn), Some(&stub())).unwrap_err();
        assert_eq!(
            VoiceError::Auth(VoiceAuthError::NotSignedIn.to_string()).to_string(),
            error.to_string()
        );
    }
}
