//! Voice input for Grok Build CLI: an xAI streaming STT client and the [`run_voice_pipeline`] task that emits [`VoiceEvent`]s for the pager.
//!
//! Voice is dictation only: the mic streams to STT and the transcript lands in the prompt box.
//! Audio capture is disabled in this build (`AUDIO_SUPPORTED == false`).

#![deny(clippy::indexing_slicing)]

pub mod auth;
pub mod config;
pub mod error;
pub mod event;
pub mod language;
pub mod pipeline;
pub mod probe;
pub mod stt;
pub mod transcriber;

pub use auth::{SharedVoiceAuth, StaticVoiceAuth, VoiceAuthError, VoiceAuthProvider};
pub use config::VoiceConfig;
pub use error::VoiceError;
pub use event::{TaggedVoiceEvent, VoiceEvent, VoiceRoute, VoiceSessionId};
pub use language::{
    STT_LANGUAGE_AUTO, STT_LANGUAGE_DEFAULT, STT_LANGUAGES, SttLanguage, canonicalize_stt_language,
    language_for_api, stt_language_by_code,
};
pub use pipeline::{SttRoutes, VoiceCommand, run_voice_pipeline};
pub use probe::{
    InputDeviceInfo, VoiceProbeOptions, VoiceProbeReport, format_probe_report, input_device_info,
    run_streaming_probe,
};
pub use transcriber::{
    AudioClip, ClipTranscriber, FINAL_TIMEOUT, SharedClipTranscriber, TranscribeError,
};

/// Microphone capture is not compiled into this build.
/// Consumers gate voice on this so a no-audio build never advertises a mic it can't open.
/// The [`ClipTranscriber`] seam is exported regardless; without capture nothing ever calls it.
pub const AUDIO_SUPPORTED: bool = false;

/// Hidden subcommand name for the mic-capture helper intercept.
pub const MIC_CAPTURE_SUBCOMMAND: &str = "__mic-capture";

/// If this process was invoked with the hidden mic-capture helper subcommand, report it unavailable
/// and return `Some(2)`; otherwise return `None` (a normal invocation).
pub fn maybe_run_capture_subprocess() -> Option<i32> {
    let argv: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if !is_capture_subcommand(&argv) {
        return None;
    }
    // `write!` instead of `println!` so a closed pipe never panics.
    use std::io::Write;
    let _ = writeln!(
        std::io::stdout(),
        "ERR mic-capture helper unavailable in this build"
    );
    Some(2)
}

/// Whether `argv` (the full process argv, including argv[0]) invokes the hidden mic-capture helper, i.e. argv[1] is [`MIC_CAPTURE_SUBCOMMAND`].
/// Pure so the dispatch decision is unit-testable without mutating the process's real args.
fn is_capture_subcommand(argv: &[std::ffi::OsString]) -> bool {
    argv.get(1).and_then(|a| a.to_str()) == Some(MIC_CAPTURE_SUBCOMMAND)
}

#[cfg(test)]
mod intercept_tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<std::ffi::OsString> {
        items.iter().map(std::ffi::OsString::from).collect()
    }

    #[test]
    fn capture_subcommand_matches_only_argv1() {
        assert!(is_capture_subcommand(&argv(&["grok", "__mic-capture"])));
        assert!(is_capture_subcommand(&argv(&[
            "grok",
            "__mic-capture",
            "--rate",
            "16000"
        ])));
        assert!(!is_capture_subcommand(&argv(&["grok"])));
        assert!(!is_capture_subcommand(&argv(&["grok", "chat"])));
        assert!(!is_capture_subcommand(&argv(&[
            "grok",
            "chat",
            "__mic-capture"
        ])));
    }
}
