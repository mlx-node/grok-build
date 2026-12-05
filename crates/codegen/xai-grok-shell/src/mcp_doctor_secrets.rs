//! Doctor warnings for secrets written into an MCP server's args or URL. Those are plain text in
//! the config, in process lists and in logs; the doctor names where they are, never prints them,
//! and says how to move them into the credential store.
//!
//! ```text
//! written target (refs and ${VAR} as the file has them)
//!   arg / query value / header value: empty, ${VAR}, a whole ref ─► never a finding
//!   secret-named flag's value, flag=value, header arg, token-like text ─► Arg(n)
//!   URL: password ─► Password · token-like path segment ─► Path · secret query value ─► Query(p)
//! ```

use xai_grok_config::mcp_servers::{
    ConfiguredValue, WrittenTarget, decode_query_value, looks_like_token, replace_query_values,
};

/// Where a secret-looking part of a server's written target is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetPlace {
    /// A stdio argument, 1-based; the whole argument can be stored.
    Arg(usize),
    /// A query parameter of an HTTP server's URL, by name as written; its value can be stored.
    Query(String),
    /// The password of an HTTP server's URL.
    Password,
    /// A path segment of an HTTP server's URL.
    Path,
    /// An HTTP server's URL that does not parse.
    Text,
}

/// One secret-looking part of a written target. Never holds the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetFinding {
    pub place: TargetPlace,
    /// What looks like a secret: `the value of --token`, `--api-key=…`, `query parameter
    /// \`token\``, `password`, ...
    pub what: String,
}

impl TargetFinding {
    /// How messages name the place: `argument 2 (the value of --token)`, `URL query parameter
    /// key`, `URL password`, `URL path` or `URL`.
    pub fn label(&self) -> String {
        match &self.place {
            TargetPlace::Arg(position) => format!("argument {position} ({})", self.what),
            TargetPlace::Query(param) => format!("URL query parameter {param}"),
            TargetPlace::Password => "URL password".to_owned(),
            TargetPlace::Path => "URL path".to_owned(),
            TargetPlace::Text => "URL".to_owned(),
        }
    }

    /// The doctor's warning for this finding of `server`, with how to move the value.
    pub fn warning(&self, server: &str) -> String {
        match &self.place {
            TargetPlace::Arg(position) => format!(
                "argument {position} ({}) looks like a secret; args are plain text in the config \
                 and visible to other programs: move it into the credential store with `mlx agent \
                 mcp secrets migrate --arg {server}:{position}`, or pass it as an env value",
                self.what
            ),
            TargetPlace::Query(param) => format!(
                "the URL {} looks like a secret; URLs are plain text in the config: move it into \
                 the credential store with `mlx agent mcp secrets migrate --query {server}:{param}`, \
                 or send it in a header",
                self.what
            ),
            TargetPlace::Password => format!(
                "the URL {} looks like a secret; URLs are plain text in the config, so send it as \
                 an Authorization header (`mcp add --header`)",
                self.what
            ),
            TargetPlace::Path => format!(
                "the URL {} looks like a secret; a token in the URL path cannot be stored, so send \
                 it in a header (`mcp add --header`) if the server takes one",
                self.what
            ),
            TargetPlace::Text => "the URL does not parse and holds text that looks like a secret; \
                                  send it in a header (`mcp add --header`) if the server takes one"
                .to_owned(),
        }
    }
}

/// A written target with every secret-looking part replaced, and the findings.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TargetScan {
    pub shown: WrittenTarget,
    pub findings: Vec<TargetFinding>,
}

const REDACTED: &str = "<redacted>";
/// [`REDACTED`] for the parts of a URL, where `<` and `>` would be percent-encoded.
const URL_REDACTED: &str = "REDACTED";

/// The words of a name (lowercase, split at `-` and `_`) that mark its value as a secret.
const SECRET_WORDS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "pwd",
    "apikey",
    "accesstoken",
    "accesskey",
    "privatekey",
    "credential",
    "credentials",
    "auth",
    "authorization",
    "bearer",
    "pat",
    "sig",
    "signature",
];

/// Words that make a following `key` a secret: `api-key`, `access_key`, ...
const KEY_QUALIFIERS: &[&str] = &[
    "api",
    "access",
    "private",
    "secret",
    "client",
    "app",
    "auth",
    "license",
    "master",
    "service",
    "subscription",
];

/// Whether a flag, query parameter or header name says its value is a secret.
pub(crate) fn is_secret_name(name: &str) -> bool {
    let name = name.trim_start_matches('-').to_ascii_lowercase();
    let words: Vec<&str> = name
        .split(['-', '_', '.'])
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|word| SECRET_WORDS.contains(word)) {
        return true;
    }
    words.iter().enumerate().any(|(index, word)| {
        *word == "key"
            && (words.len() == 1
                || index
                    .checked_sub(1)
                    .and_then(|before| words.get(before))
                    .is_some_and(|before| KEY_QUALIFIERS.contains(before)))
    })
}

/// Whether a configured value is text the file holds: not empty, not `${VAR}` alone and not a
/// whole `secret:` ref.
fn is_plaintext(value: &str) -> bool {
    ConfiguredValue::describe("", value).plaintext
}

/// Scan a written target: the args of a command, or a URL.
pub(crate) fn scan_target(target: &WrittenTarget) -> TargetScan {
    match target {
        WrittenTarget::Command { command, args } => {
            let (args, findings) = scan_args(args);
            TargetScan {
                shown: WrittenTarget::Command {
                    command: command.clone(),
                    args,
                },
                findings,
            }
        }
        WrittenTarget::Url(url) => {
            let (shown, found) = scan_url(url);
            TargetScan {
                shown: WrittenTarget::Url(shown),
                findings: found
                    .into_iter()
                    .map(|(place, what)| TargetFinding { place, what })
                    .collect(),
            }
        }
    }
}

/// `args` with secret-looking ones replaced, and a finding per replaced argument.
fn scan_args(args: &[String]) -> (Vec<String>, Vec<TargetFinding>) {
    let mut shown = Vec::with_capacity(args.len());
    let mut findings = Vec::new();
    let mut found = |position: usize, what: String| {
        findings.push(TargetFinding {
            place: TargetPlace::Arg(position),
            what,
        });
    };
    let mut value_of: Option<String> = None;
    for (index, arg) in args.iter().enumerate() {
        let position = index + 1;
        if !is_plaintext(arg) {
            value_of = None;
            shown.push(arg.clone());
            continue;
        }
        if let Some(flag) = value_of.take()
            && !arg.starts_with('-')
        {
            found(position, format!("the value of {flag}"));
            shown.push(REDACTED.to_owned());
            continue;
        }
        if arg.starts_with('-') {
            if let Some((flag, value)) = arg.split_once('=') {
                if is_plaintext(value) && (is_secret_name(flag) || looks_like_token(value)) {
                    found(position, format!("{flag}=…"));
                    shown.push(format!("{flag}={REDACTED}"));
                    continue;
                }
            } else if is_secret_name(arg) {
                value_of = Some(arg.clone());
            }
            shown.push(arg.clone());
            continue;
        }
        if arg.contains("://") {
            let (url, found_in_url) = scan_url(arg);
            for (_, what) in found_in_url {
                found(position, format!("URL {what}"));
            }
            shown.push(url);
            continue;
        }
        if let Some((name, value)) = arg.split_once(':')
            && is_plaintext(value.trim())
            && is_secret_name(name.trim())
        {
            found(position, format!("header `{}`", name.trim()));
            shown.push(format!("{name}: {REDACTED}"));
            continue;
        }
        if is_plaintext(arg) && looks_like_token(arg) {
            found(position, "starts like an access token".to_owned());
            shown.push(REDACTED.to_owned());
            continue;
        }
        shown.push(arg.clone());
    }
    (shown, findings)
}

/// `url` with secret-looking parts replaced, and where each finding is with what it is
/// (`password`, `path`, `query parameter \`key\``, `text`). Query values are read as written; a
/// URL that does not parse is shown whole only when nothing in it starts like a token.
pub(super) fn scan_url(url: &str) -> (String, Vec<(TargetPlace, String)>) {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return if url.split(['/', '?', '&', '=', '#']).any(looks_like_token) {
            (
                REDACTED.to_owned(),
                vec![(TargetPlace::Text, "text".to_owned())],
            )
        } else {
            (url.to_owned(), Vec::new())
        };
    };
    let mut findings = Vec::new();
    let mut reparsed = false;
    if let Some(password) = parsed.password()
        && is_plaintext(&decode_query_value(password).unwrap_or_else(|| password.to_owned()))
    {
        findings.push((TargetPlace::Password, "password".to_owned()));
        // `set_password` fails only for URLs that cannot have one, and this one has one.
        let _ = parsed.set_password(Some(URL_REDACTED));
        reparsed = true;
    }
    if parsed
        .path_segments()
        .is_some_and(|mut segments| segments.any(looks_like_token))
    {
        findings.push((TargetPlace::Path, "path".to_owned()));
        let path: Vec<String> = parsed
            .path_segments()
            .into_iter()
            .flatten()
            .map(|segment| {
                if looks_like_token(segment) {
                    URL_REDACTED.to_owned()
                } else {
                    segment.to_owned()
                }
            })
            .collect();
        parsed.set_path(&path.join("/"));
        reparsed = true;
    }
    let base = if reparsed {
        parsed.to_string()
    } else {
        url.to_owned()
    };
    let shown = replace_query_values(&base, |name, raw| {
        let value = decode_query_value(raw).unwrap_or_else(|| raw.to_owned());
        let secret = is_plaintext(&value) && (is_secret_name(name) || looks_like_token(&value));
        secret.then(|| {
            findings.push((
                TargetPlace::Query(name.to_owned()),
                format!("query parameter `{name}`"),
            ));
            URL_REDACTED.to_owned()
        })
    });
    (shown, findings)
}

#[cfg(test)]
#[path = "mcp_doctor_secrets_tests.rs"]
mod tests;
