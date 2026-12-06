//! Secret values typed at the terminal without echo, or read from stdin.

use xai_grok_secrets::Zeroizing;

/// Where values named without one come from.
pub(crate) trait ValueInput {
    /// Whether a person is at the terminal to type a value.
    fn is_terminal(&self) -> bool;
    /// Ask for `name`'s value without echoing it.
    fn prompt(&mut self, name: &str) -> std::io::Result<Zeroizing<String>>;
    /// All of stdin, less one trailing newline.
    fn read_stdin(&mut self) -> std::io::Result<Zeroizing<String>>;
}

pub(crate) struct Terminal;

impl ValueInput for Terminal {
    fn is_terminal(&self) -> bool {
        use std::io::IsTerminal as _;
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }

    fn prompt(&mut self, name: &str) -> std::io::Result<Zeroizing<String>> {
        read_hidden_line(&format!("Value for {name} (not shown)"))
    }

    fn read_stdin(&mut self) -> std::io::Result<Zeroizing<String>> {
        use std::io::Read as _;
        let mut bytes = Zeroizing::new(Vec::with_capacity(4096));
        std::io::stdin().read_to_end(&mut bytes)?;
        let text = std::str::from_utf8(&bytes).map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "stdin is not UTF-8 text")
        })?;
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(text);
        Ok(Zeroizing::new(text.to_owned()))
    }
}

/// Read one line from the terminal in raw mode, echoing nothing.
pub(crate) fn read_hidden_line(label: &str) -> std::io::Result<Zeroizing<String>> {
    use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
    use std::io::Write as _;

    struct RawMode;
    impl Drop for RawMode {
        fn drop(&mut self) {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }

    let cancelled = || std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled");
    let mut stderr = std::io::stderr();
    write!(stderr, "{label}: ")?;
    stderr.flush()?;
    crossterm::terminal::enable_raw_mode()?;
    let raw = RawMode;
    // Sized up front so typing does not leave grown-and-freed copies of the value behind.
    let mut value = Zeroizing::new(String::with_capacity(4096));
    loop {
        match crossterm::event::read()? {
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter => break,
                KeyCode::Esc => return Err(cancelled()),
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Err(cancelled());
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char(c) => value.push(c),
                _ => {}
            },
            Event::Paste(text) => value.push_str(&text),
            _ => {}
        }
    }
    drop(raw);
    writeln!(stderr)?;
    Ok(value)
}
