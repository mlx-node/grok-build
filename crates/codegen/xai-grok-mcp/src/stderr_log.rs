//! A stdio MCP server's stderr, copied to `logs/mcp/<server>.stderr.log` (mode 0600 on unix,
//! truncated per spawn, never shared with another name) with the secret values it was started
//! with, and any `Authorization` value or bearer token, written as `[REDACTED]`.
//!
//! ```text
//! stderr ─► pending bytes ─► cut at the last newline, never inside a value or before the end of
//!                            a possible one ─► stored values ─► Authorization / Bearer ─► file
//! ```

use std::ops::Range;
use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zeroize::Zeroizing;

#[cfg(test)]
#[path = "stderr_log_tests.rs"]
mod tests;

const REDACTED: &[u8] = b"[REDACTED]";

/// A value shorter than this stays in the log: every `-e` value is stored as a secret, and values
/// like `1` or `true` would erase ordinary text.
pub(crate) const MIN_SCRUBBED_LEN: usize = 8;

/// A line longer than this is written in parts.
const MAX_LINE: usize = 64 * 1024;

const READ_CHUNK: usize = 8 * 1024;

const AUTHORIZATION: &[u8] = b"authorization";
const BEARER: &[u8] = b"bearer";

/// Copy `stderr` to the server's log file in a background task.
pub(crate) fn drain_to_log(
    server_name: &str,
    stderr: tokio::process::ChildStderr,
    scrubber: StderrScrubber,
) {
    let log_dir = xai_grok_config::grok_home().join("logs").join("mcp");
    if let Err(e) = std::fs::create_dir_all(&log_dir) {
        tracing::warn!("MCP stderr drain: failed to create log dir: {e}");
        return;
    }
    let log_path = log_dir.join(format!("{}.stderr.log", log_file_stem(server_name)));
    let file = match open_private(&log_path) {
        Ok(file) => file,
        Err(e) => {
            tracing::warn!(
                "MCP stderr drain: failed to open {}: {e}",
                log_path.display()
            );
            return;
        }
    };
    let server_name = server_name.to_owned();
    tokio::spawn(async move {
        if let Err(e) = copy_scrubbed(stderr, tokio::fs::File::from_std(file), scrubber).await {
            tracing::warn!("MCP stderr drain '{server_name}': {e}");
        }
    });
}

/// Truncated, and 0600 on unix also when the file already existed with another mode. A link at
/// `path`, symbolic or a second hard link, is replaced by a file of its own: the file it shares
/// is never written, truncated or chmodded.
fn open_private(path: &Path) -> std::io::Result<std::fs::File> {
    remove_link(path)?;
    open_no_follow(path)
}

/// [`open_private`] after the link check: a link at `path` (one made after the check) fails the
/// open on unix instead of being followed, truncated or chmodded.
fn open_no_follow(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        // Not truncated at open: the link count of the file opened decides first.
        options
            .create(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW);
        let file = options.open(path)?;
        if file.metadata()?.nlink() > 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "the log file has another hard link",
            ));
        }
        file.set_len(0)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }
    #[cfg(not(unix))]
    options.create(true).write(true).truncate(true).open(path)
}

/// Remove `path` if it is a symbolic link, naming the file it pointed at, or a hard link shared
/// with another name; the other file stays as it is.
fn remove_link(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            let target = std::fs::read_link(path)?;
            std::fs::remove_file(path)?;
            tracing::warn!(
                log = %path.display(),
                target = %target.display(),
                "MCP stderr log: replaced the link with a private file; the file it pointed at was \
                 left as it is"
            );
            Ok(())
        }
        #[cfg(unix)]
        Ok(metadata) if std::os::unix::fs::MetadataExt::nlink(&metadata) > 1 => {
            std::fs::remove_file(path)?;
            tracing::warn!(
                log = %path.display(),
                "MCP stderr log: the log file had another hard link; replaced it with a private \
                 file and left the other name's file as it is"
            );
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

async fn copy_scrubbed(
    mut from: impl tokio::io::AsyncRead + Unpin,
    mut to: impl tokio::io::AsyncWrite + Unpin,
    mut scrubber: StderrScrubber,
) -> std::io::Result<()> {
    let mut chunk = Zeroizing::new(vec![0u8; READ_CHUNK]);
    loop {
        let read = from.read(&mut chunk).await?;
        let Some(bytes) = chunk.get(..read) else {
            break;
        };
        if bytes.is_empty() {
            break;
        }
        let out = scrubber.feed(bytes);
        to.write_all(&out).await?;
    }
    let out = scrubber.finish();
    to.write_all(&out).await?;
    to.flush().await
}

/// A server name as a safe file name.
fn log_file_stem(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .take(96)
        .map(|c| match c {
            c if c.is_ascii_alphanumeric() => c,
            '.' | '_' | '-' => c,
            _ => '_',
        })
        .collect();
    if sanitized.is_empty() {
        "server".into()
    } else {
        sanitized
    }
}

/// Redacts a byte stream that arrives in arbitrary chunks. A value split across chunks is held
/// until it completes; nothing else waits past its line's newline.
pub(crate) struct StderrScrubber {
    /// Longest first.
    secrets: Vec<Zeroizing<Vec<u8>>>,
    pending: Zeroizing<Vec<u8>>,
    /// A line cut at [`MAX_LINE`] ended inside an `Authorization` value or a bearer token: the
    /// rest of that line is not written.
    dropping: bool,
}

impl StderrScrubber {
    pub(crate) fn new<'a>(secrets: impl IntoIterator<Item = &'a str>) -> Self {
        let mut secrets: Vec<Zeroizing<Vec<u8>>> = secrets
            .into_iter()
            .filter(|value| value.len() >= MIN_SCRUBBED_LEN)
            .map(|value| Zeroizing::new(value.as_bytes().to_vec()))
            .collect();
        secrets.sort_by(|a, b| {
            b.len()
                .cmp(&a.len())
                .then_with(|| a.as_slice().cmp(b.as_slice()))
        });
        secrets.dedup_by(|a, b| a.as_slice() == b.as_slice());
        Self {
            secrets,
            pending: Zeroizing::new(Vec::new()),
            dropping: false,
        }
    }

    /// What of the stream so far can be written now.
    pub(crate) fn feed(&mut self, mut chunk: &[u8]) -> Vec<u8> {
        if self.dropping {
            let Some(newline) = chunk.iter().position(|&b| b == b'\n') else {
                return Vec::new();
            };
            chunk = chunk.get(newline..).unwrap_or_default();
            self.dropping = false;
        }
        self.pending.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            let cut = self.cut();
            if cut == 0 {
                return out;
            }
            out.extend(self.emit(cut));
        }
    }

    /// The rest of the stream, at its end. A value can no longer complete there; a start of one at
    /// least [`MIN_SCRUBBED_LEN`] long is redacted.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        let mut spans = self.secret_spans();
        if let Some(start) = self.partial_secret_start()
            && self.pending.len() - start >= MIN_SCRUBBED_LEN
        {
            spans.push(start..self.pending.len());
            spans = merge(spans);
        }
        let (out, _) = scrub(&self.pending, &spans);
        self.pending.clear();
        out
    }

    /// How many pending bytes can be written now: whole lines (or all of a line past
    /// [`MAX_LINE`]), but not into a stored value and not where one may still be completing.
    fn cut(&self) -> usize {
        let len = self.pending.len();
        let last_line = line_start(&self.pending, len);
        let forced = len - last_line > MAX_LINE;
        let mut cut = if forced { len } else { last_line };
        if let Some(start) = self.partial_secret_start() {
            cut = cut.min(start);
        }
        if let Some(start) = partial_keyword_start(&self.pending) {
            cut = cut.min(start);
        }
        for span in self.secret_spans() {
            if span.start < cut && cut < span.end {
                cut = span.start;
            }
        }
        if forced {
            cut
        } else {
            // A value that spans lines held part of a line back: hold that whole line, so the
            // `Authorization` scan only ever sees whole lines.
            line_start(&self.pending, cut)
        }
    }

    /// Writes the first `cut` pending bytes.
    fn emit(&mut self, cut: usize) -> Vec<u8> {
        let spans: Vec<Range<usize>> = self
            .secret_spans()
            .into_iter()
            .filter(|span| span.end <= cut)
            .collect();
        let piece = self.pending.get(..cut).unwrap_or_default();
        let (out, open) = scrub(piece, &spans);
        let ends_line = piece.last() == Some(&b'\n');
        self.pending.drain(..cut);
        if open && !ends_line {
            match self.pending.iter().position(|&b| b == b'\n') {
                Some(newline) => {
                    self.pending.drain(..newline);
                }
                None => {
                    self.pending.clear();
                    self.dropping = true;
                }
            }
        }
        out
    }

    /// Every place a stored value occurs in the pending bytes, merged.
    fn secret_spans(&self) -> Vec<Range<usize>> {
        let mut spans = Vec::new();
        for secret in &self.secrets {
            let len = secret.len();
            for (start, window) in self.pending.windows(len).enumerate() {
                if window == secret.as_slice() {
                    spans.push(start..start + len);
                }
            }
        }
        merge(spans)
    }

    /// Where the longest pending tail that a stored value starts with begins.
    fn partial_secret_start(&self) -> Option<usize> {
        let len = self.pending.len();
        self.secrets
            .iter()
            .filter_map(|secret| {
                let longest = (1..secret.len().min(len + 1)).rev().find(|&k| {
                    secret
                        .get(..k)
                        .is_some_and(|prefix| self.pending.ends_with(prefix))
                })?;
                Some(len - longest)
            })
            .min()
    }
}

/// Where the line that holds `bytes[at - 1]` starts; `at` itself when `bytes[at - 1]` is a newline.
fn line_start(bytes: &[u8], at: usize) -> usize {
    bytes
        .get(..at)
        .and_then(|head| head.iter().rposition(|&b| b == b'\n'))
        .map_or(0, |newline| newline + 1)
}

/// Where a pending tail that `Authorization` or `Bearer` starts with begins.
fn partial_keyword_start(pending: &[u8]) -> Option<usize> {
    let len = pending.len();
    [AUTHORIZATION, BEARER]
        .into_iter()
        .filter_map(|keyword| {
            let longest = (1..keyword.len().min(len + 1)).rev().find(|&k| {
                match (keyword.get(..k), pending.get(len - k..)) {
                    (Some(prefix), Some(tail)) => tail.eq_ignore_ascii_case(prefix),
                    _ => false,
                }
            })?;
            Some(len - longest)
        })
        .min()
}

fn merge(mut spans: Vec<Range<usize>>) -> Vec<Range<usize>> {
    spans.sort_by_key(|span| (span.start, span.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(spans.len());
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start <= last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

/// `piece` with `spans` and then every `Authorization` value and bearer token redacted, and
/// whether its last line, with no newline, ends inside one of those.
fn scrub(piece: &[u8], spans: &[Range<usize>]) -> (Vec<u8>, bool) {
    let replaced = replace(piece, spans);
    let mut out = Vec::with_capacity(replaced.len());
    let mut open = false;
    for line in replaced.split_inclusive(|&b| b == b'\n') {
        let (spans, line_open) = auth_spans(line);
        out.extend(replace(line, &spans).iter());
        open = line_open;
    }
    (out, open)
}

fn replace(bytes: &[u8], spans: &[Range<usize>]) -> Zeroizing<Vec<u8>> {
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
    let mut at = 0;
    for span in spans {
        out.extend_from_slice(bytes.get(at..span.start).unwrap_or_default());
        out.extend_from_slice(REDACTED);
        at = span.end;
    }
    out.extend_from_slice(bytes.get(at..).unwrap_or_default());
    out
}

/// A found `Authorization` value or bearer token.
struct AuthValue {
    span: Range<usize>,
    /// It runs to the end of a line that has no newline yet.
    open: bool,
}

/// The `Authorization` values and bearer tokens of one line (ending in its newline, if any).
fn auth_spans(line: &[u8]) -> (Vec<Range<usize>>, bool) {
    let terminated = line.last() == Some(&b'\n');
    let mut end = line.len();
    if terminated {
        end -= 1;
        if line.get(..end).and_then(<[u8]>::last) == Some(&b'\r') {
            end -= 1;
        }
    }
    let text = line.get(..end).unwrap_or_default();
    let mut spans = Vec::new();
    let mut open = false;
    let mut at = 0;
    while at < text.len() {
        let found = authorization_value(text, at, terminated)
            .or_else(|| bearer_token(text, at, terminated));
        match found {
            Some(value) => {
                at = value.span.end.max(at + 1);
                open = value.open;
                if !value.span.is_empty() {
                    spans.push(value.span);
                }
            }
            None => at += 1,
        }
    }
    (spans, open)
}

/// `Authorization` followed by `:` or `=` (quotes and blanks allowed around it): the value up to
/// its closing quote or the line end, after a leading scheme word such as `Bearer` or `Basic`.
fn authorization_value(text: &[u8], at: usize, terminated: bool) -> Option<AuthValue> {
    let rest = text.get(at..)?;
    if !starts_with_ignore_case(rest, AUTHORIZATION) {
        return None;
    }
    let mut i = skip(text, at + AUTHORIZATION.len(), b" \t\"'");
    match text.get(i) {
        None => {
            return Some(AuthValue {
                span: text.len()..text.len(),
                open: !terminated,
            });
        }
        Some(b':' | b'=') => i += 1,
        Some(_) => return None,
    }
    i = skip(text, i, b" \t");
    let (start, stop, open) = match text.get(i) {
        Some(&quote @ (b'"' | b'\'')) => {
            let start = i + 1;
            let rest = text.get(start..).unwrap_or_default();
            match rest.iter().position(|&b| b == quote) {
                Some(len) => (start, start + len, false),
                None => (start, text.len(), !terminated),
            }
        }
        _ => (i, text.len(), !terminated),
    };
    let value = text.get(start..stop).unwrap_or_default();
    let scheme = value.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    let gap = value
        .iter()
        .skip(scheme)
        .take_while(|&&b| b == b' ' || b == b'\t')
        .count();
    let start = if scheme > 0 && gap > 0 && scheme + gap < value.len() {
        start + scheme + gap
    } else {
        start
    };
    Some(AuthValue {
        span: start..stop,
        open,
    })
}

/// `Bearer`, blanks, then a token68 run at least [`MIN_SCRUBBED_LEN`] long.
fn bearer_token(text: &[u8], at: usize, terminated: bool) -> Option<AuthValue> {
    let rest = text.get(at..)?;
    if !starts_with_ignore_case(rest, BEARER) {
        return None;
    }
    let after = at + BEARER.len();
    let start = skip(text, after, b" \t");
    if start == after {
        return None;
    }
    let len = text
        .get(start..)
        .unwrap_or_default()
        .iter()
        .take_while(|&&b| is_token68(b))
        .count();
    let stop = start + len;
    let open = stop == text.len() && !terminated;
    // A word after "bearer" in prose is not a token; a token still arriving may be one.
    if len < MIN_SCRUBBED_LEN && !open {
        return None;
    }
    Some(AuthValue {
        span: start..stop,
        open,
    })
}

fn starts_with_ignore_case(text: &[u8], keyword: &[u8]) -> bool {
    text.get(..keyword.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(keyword))
}

fn skip(text: &[u8], mut i: usize, set: &[u8]) -> usize {
    while text.get(i).is_some_and(|b| set.contains(b)) {
        i += 1;
    }
    i
}

fn is_token68(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
}
