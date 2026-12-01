//! Voice diagnostics: input-device lookup, silent-mic fix text, and probe report formatting.

use crate::auth::SharedVoiceAuth;
use crate::config::VoiceConfig;
use crate::error::VoiceError;

/// Options for [`run_streaming_probe`].
#[derive(Debug, Clone)]
pub struct VoiceProbeOptions {
    pub config: VoiceConfig,
    pub auth: SharedVoiceAuth,
    /// How long to capture microphone audio before `audio.done`.
    pub capture_secs: u32,
}

/// Collected probe output.
#[derive(Debug)]
pub struct VoiceProbeReport {
    pub pcm_bytes: usize,
    pub stt_log: Vec<String>,
    pub transcript: Option<String>,
}

pub async fn run_streaming_probe(_opts: VoiceProbeOptions) -> Result<VoiceProbeReport, VoiceError> {
    Err(VoiceError::Config(
        "voice audio capture disabled in this build".into(),
    ))
}

/// The input device capture would use when audio capture is enabled.
/// It stays available so `/terminal-setup` compiles in no-audio builds.
#[derive(Debug, Clone)]
pub struct InputDeviceInfo {
    pub name: String,
    pub detail: String,
}

/// Look up the input device without opening a stream.
pub fn input_device_info() -> Result<InputDeviceInfo, VoiceError> {
    Err(VoiceError::Config(
        "voice audio capture disabled in this build".into(),
    ))
}

/// Platform-specific fix text for a mic that isn't being picked up.
/// On macOS the grant is for the terminal app and only applies after that app restarts.
pub fn mic_fix_help() -> &'static str {
    if cfg!(target_os = "macos") {
        "Allow microphone access for your terminal in System Settings → Privacy & Security → \
         Microphone, then restart the terminal. If access is already on, check the input device \
         and level in System Settings → Sound → Input."
    } else if cfg!(target_os = "windows") {
        "allow microphone access in Settings → Privacy & security → \
         Microphone, and check the input device and level in Settings → \
         System → Sound."
    } else {
        "check the default input device and its volume in your sound settings \
         (e.g. `pavucontrol`, or `wpctl status` on PipeWire)."
    }
}

/// Human-readable multi-line report for terminal output.
pub fn format_probe_report(report: &VoiceProbeReport) -> String {
    let mut out = String::from("=== xai-grok-voice probe ===\n\n");

    out.push_str(&format!(
        "Mic capture (streamed)\n  pcm_bytes: {}\n",
        report.pcm_bytes
    ));
    if report.pcm_bytes == 0 {
        out.push_str("  WARNING: no PCM captured — check mic permission / default input device\n");
    } else {
        let secs_approx = report.pcm_bytes as f64 / (16000.0 * 2.0);
        out.push_str(&format!(
            "  approx duration: {secs_approx:.2}s @ 16kHz mono PCM16\n"
        ));
    }

    out.push_str("\nSTT events\n");
    if report.stt_log.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for line in &report.stt_log {
            out.push_str(&format!("  {line}\n"));
        }
    }

    out.push_str("\nTranscript\n");
    match &report.transcript {
        Some(t) if !t.trim().is_empty() => out.push_str(&format!("  {t}\n")),
        Some(_) => out.push_str("  (empty string)\n"),
        None => out.push_str("  (none — STT returned no text)\n"),
    }

    out
}
