//! Process chat mode flag (disabled in local mlx-node builds).

pub const GROK_CHAT_MODE_ENV: &str = "GROK_CHAT_MODE";

pub fn process_chat_mode_enabled() -> bool {
    false
}
