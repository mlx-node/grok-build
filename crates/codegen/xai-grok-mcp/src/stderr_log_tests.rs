use super::*;

const SECRET: &str = "sk-stderr-sentinel-4b7d2e19";
const PEM: &str = "-----BEGIN KEY-----\nMIIEvQIBADANBgkqhkiG9w0BAQEFAASC\n-----END KEY-----";

fn run(secrets: &[&str], chunks: &[&[u8]]) -> String {
    let mut scrubber = StderrScrubber::new(secrets.iter().copied());
    let mut out = Vec::new();
    for chunk in chunks {
        out.extend(scrubber.feed(chunk));
    }
    out.extend(scrubber.finish());
    String::from_utf8(out).expect("utf-8")
}

/// The output of `text` in one chunk, after checking that every two-chunk split and a
/// byte-at-a-time feed give the same output.
fn scrubbed(secrets: &[&str], text: &str) -> String {
    let bytes = text.as_bytes();
    let whole = run(secrets, &[bytes]);
    for at in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(at);
        assert_eq!(whole, run(secrets, &[head, tail]), "split at {at}");
    }
    let bytes: Vec<&[u8]> = bytes.chunks(1).collect();
    assert_eq!(whole, run(secrets, &bytes), "byte at a time");
    whole
}

#[test]
fn a_stored_value_is_redacted_wherever_the_chunks_split_it() {
    let text = format!("starting\ntoken={SECRET}; again {SECRET}{SECRET}\ndone\n");
    assert_eq!(
        "starting\ntoken=[REDACTED]; again [REDACTED]\ndone\n",
        scrubbed(&[SECRET], &text)
    );
}

#[test]
fn a_value_that_spans_lines_is_redacted_whole() {
    let text = format!("key:\n{PEM}\nloaded\n");
    assert_eq!("key:\n[REDACTED]\nloaded\n", scrubbed(&[PEM], &text));
}

#[test]
fn authorization_values_and_bearer_tokens_are_redacted() {
    let cases = [
        (
            "> Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.e30.abc\n",
            "> Authorization: Bearer [REDACTED]\n",
        ),
        (
            "{\"authorization\":\"Basic dXNlcjpwYXNz\",\"x\":1}\n",
            "{\"authorization\":\"Basic [REDACTED]\",\"x\":1}\n",
        ),
        (
            "headers: {'Authorization': 'token ghp_abcdef123456'}\n",
            "headers: {'Authorization': 'token [REDACTED]'}\n",
        ),
        (
            "authorization=raw-credential-value\r\n",
            "authorization=[REDACTED]\r\n",
        ),
        (
            "retry with bearer ghp_0123456789abcdef now\n",
            "retry with bearer [REDACTED] now\n",
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(expected, scrubbed(&[], text), "{text}");
    }
}

#[test]
fn ordinary_text_is_left_alone() {
    for text in [
        "Authorization required for this tool\n",
        "missing authorization header\n",
        "the bearer of news\n",
        "server listening on 127.0.0.1:8080\n",
    ] {
        assert_eq!(text, scrubbed(&[], text));
    }
}

#[test]
fn a_short_value_is_not_scrubbed() {
    let short = "a".repeat(MIN_SCRUBBED_LEN - 1);
    let text = format!("mode={short} debug=1\n");
    assert_eq!(text, scrubbed(&[short.as_str(), "1"], &text));
}

#[test]
fn a_complete_line_is_written_at_once_and_a_partial_one_at_its_newline() {
    let mut scrubber = StderrScrubber::new([SECRET]);
    assert_eq!(b"ready\n".to_vec(), scrubber.feed(b"ready\nwaiting for"));
    assert!(scrubber.feed(b" input").is_empty());
    assert_eq!(b"waiting for input\n".to_vec(), scrubber.feed(b"\n"));
    assert_eq!(b"tail".to_vec(), {
        assert!(scrubber.feed(b"tail").is_empty());
        scrubber.finish()
    });
}

#[test]
fn the_start_of_a_value_at_the_end_of_the_stream_is_redacted() {
    let start = SECRET.get(..MIN_SCRUBBED_LEN + 2).unwrap();
    assert_eq!(
        "cut: [REDACTED]",
        run(&[SECRET], &[format!("cut: {start}").as_bytes()])
    );
    let short = SECRET.get(..MIN_SCRUBBED_LEN - 1).unwrap();
    assert_eq!(
        format!("cut: {short}"),
        run(&[SECRET], &[format!("cut: {short}").as_bytes()])
    );
}

#[test]
fn a_long_line_is_written_in_parts_without_splitting_a_value() {
    for offset in [MAX_LINE - 10, MAX_LINE - 1, MAX_LINE, MAX_LINE + 3] {
        let mut text = "x".repeat(offset);
        text.push_str(SECRET);
        text.push_str(&"y".repeat(MAX_LINE));
        text.push('\n');
        let mut scrubber = StderrScrubber::new([SECRET]);
        let mut out = Vec::new();
        let mut written_before_newline = false;
        for chunk in text.as_bytes().chunks(READ_CHUNK) {
            let part = scrubber.feed(chunk);
            written_before_newline |= !part.is_empty() && !part.ends_with(b"\n");
            out.extend(part);
        }
        out.extend(scrubber.finish());
        let out = String::from_utf8(out).unwrap();
        assert!(written_before_newline, "a long line is not held whole");
        assert!(!out.contains(SECRET), "offset {offset}");
        assert_eq!(text.replace(SECRET, "[REDACTED]"), out, "offset {offset}");
    }
}

#[test]
fn a_long_line_cut_inside_a_token_drops_the_rest_of_that_line() {
    let token = "A".repeat(2 * MAX_LINE);
    let text = format!("Authorization: Bearer {token}\nnext line\n");
    let out = run(&[], &text.as_bytes().chunks(READ_CHUNK).collect::<Vec<_>>());
    assert_eq!("Authorization: Bearer [REDACTED]\nnext line\n", out);
}

#[cfg(unix)]
#[test]
fn the_log_file_is_private_and_truncated_even_when_it_existed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("server.stderr.log");
    std::fs::write(&path, "old output with a token").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

    drop(open_private(&path).unwrap());

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(0o600, mode);
    assert_eq!("", std::fs::read_to_string(&path).unwrap());

    std::fs::remove_file(&path).unwrap();
    drop(open_private(&path).unwrap());
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(0o600, mode);
}

/// Log output at WARN and above while `f` runs on this thread.
#[cfg(unix)]
fn warnings_of<T>(f: impl FnOnce() -> T) -> (T, String) {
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

/// A log name that is a link gets a private file of its own; the file the link pointed at is
/// neither written nor made private, and a warning names it.
#[cfg(unix)]
#[test]
fn a_log_name_that_is_a_link_is_replaced_and_its_target_left_alone() {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("notes.txt");
    std::fs::write(&target, "kept as it is").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = dir.path().join("server.stderr.log");
    std::os::unix::fs::symlink(&target, &path).unwrap();

    let (opened, warnings) = warnings_of(|| open_private(&path));
    let mut file = opened.unwrap();
    file.write_all(b"server output").unwrap();
    drop(file);

    assert_eq!("kept as it is", std::fs::read_to_string(&target).unwrap());
    let target_mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(0o644, target_mode);
    let log = std::fs::symlink_metadata(&path).unwrap();
    assert!(log.file_type().is_file());
    assert_eq!(0o600, log.permissions().mode() & 0o777);
    assert_eq!("server output", std::fs::read_to_string(&path).unwrap());
    assert!(
        warnings.contains(&target.display().to_string()),
        "the warning names the file left alone: {warnings}"
    );
}

/// A link made at the log name after the link check (another process) fails the open: the file it
/// points at is neither truncated nor chmodded.
#[cfg(unix)]
#[test]
fn a_link_made_after_the_check_fails_the_open_and_is_never_followed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("notes.txt");
    std::fs::write(&target, "kept as it is").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = dir.path().join("server.stderr.log");
    std::os::unix::fs::symlink(&target, &path).unwrap();

    assert!(open_no_follow(&path).is_err());

    assert_eq!("kept as it is", std::fs::read_to_string(&target).unwrap());
    let target_mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(0o644, target_mode);
}

/// A log name that is a second hard link to another file gets a private file of its own: the
/// other file is neither truncated nor made private, and one warning says so.
#[cfg(unix)]
#[test]
fn a_log_name_with_another_hard_link_is_replaced_and_the_other_file_left_alone() {
    use std::io::Write as _;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes.txt");
    std::fs::write(&target, "kept as it is").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = dir.path().join("server.stderr.log");
    std::fs::hard_link(&target, &path).unwrap();

    let (opened, warnings) = warnings_of(|| open_private(&path));
    let mut file = opened.unwrap();
    file.write_all(b"server output").unwrap();
    drop(file);

    assert_eq!("kept as it is", std::fs::read_to_string(&target).unwrap());
    let target_meta = std::fs::metadata(&target).unwrap();
    assert_eq!(0o644, target_meta.permissions().mode() & 0o777);
    assert_eq!(1, target_meta.nlink());
    let log = std::fs::symlink_metadata(&path).unwrap();
    assert!(log.file_type().is_file());
    assert_eq!(1, log.nlink());
    assert_eq!(0o600, log.permissions().mode() & 0o777);
    assert_eq!("server output", std::fs::read_to_string(&path).unwrap());
    assert_eq!(1, warnings.lines().count(), "{warnings}");
    assert!(
        warnings.contains(&path.display().to_string()),
        "the warning names the log: {warnings}"
    );
}

/// A hard link made at the log name after the link check fails the open: the other file is
/// neither truncated nor chmodded.
#[cfg(unix)]
#[test]
fn a_hard_link_made_after_the_check_fails_the_open_and_truncates_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("notes.txt");
    std::fs::write(&target, "kept as it is").unwrap();
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = dir.path().join("server.stderr.log");
    std::fs::hard_link(&target, &path).unwrap();

    assert!(open_no_follow(&path).is_err());

    assert_eq!("kept as it is", std::fs::read_to_string(&target).unwrap());
    let target_mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
    assert_eq!(0o644, target_mode);
}

#[tokio::test]
async fn the_copy_scrubs_what_it_writes() {
    let text = format!("Authorization: Bearer {SECRET}\nvalue {SECRET}\n");
    let mut written = Vec::new();
    copy_scrubbed(text.as_bytes(), &mut written, StderrScrubber::new([SECRET]))
        .await
        .unwrap();
    assert_eq!(
        "Authorization: Bearer [REDACTED]\nvalue [REDACTED]\n",
        String::from_utf8(written).unwrap()
    );
}

#[test]
fn a_server_name_becomes_a_safe_file_name() {
    assert_eq!("my_server_.v2", log_file_stem("my server/.v2"));
    assert_eq!("server", log_file_stem(""));
    assert_eq!(96, log_file_stem(&"n".repeat(200)).len());
}
