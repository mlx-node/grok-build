//! Doctor warnings for secrets written into an MCP server's args or URL. Those are plain text in
//! the config, in process lists and in logs, and they are not moved to the credential store; the
//! doctor names where they are and never prints them.

use xai_acp_lib::acp;

/// What the doctor shows for a server's target, and its warnings.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TargetScan {
    /// The command and args, or the URL, with every secret-looking part replaced.
    pub target: String,
    pub warnings: Vec<String>,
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

/// How well-known tokens start; a value with one of these and at least [`MIN_TOKEN_LEN`] bytes
/// looks like a secret whatever it is named.
const TOKEN_PREFIXES: &[&str] = &[
    "sk-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "pk_live_",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xapp-",
    "AKIA",
    "ASIA",
    "AIza",
    "ya29.",
    "lin_api_",
    "ntn_",
];

const MIN_TOKEN_LEN: usize = 16;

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

/// Whether a value starts like a well-known token.
pub(crate) fn looks_like_token(value: &str) -> bool {
    value.len() >= MIN_TOKEN_LEN && TOKEN_PREFIXES.iter().any(|p| value.starts_with(p))
}

/// Scan `server`'s args (stdio) or URL (HTTP, SSE).
pub(crate) fn scan_target(server: &acp::McpServer) -> TargetScan {
    match server {
        acp::McpServer::Stdio(acp::McpServerStdio { command, args, .. }) => {
            scan_command(&command.to_string_lossy(), args)
        }
        acp::McpServer::Http(acp::McpServerHttp { url, .. })
        | acp::McpServer::Sse(acp::McpServerSse { url, .. }) => {
            let (target, findings) = scan_url(url);
            TargetScan {
                target,
                warnings: findings
                    .into_iter()
                    .map(|what| {
                        format!(
                            "the URL {what} looks like a secret; URLs are plain text in the \
                             config and in logs, so send it in a header (`mcp add --header`)"
                        )
                    })
                    .collect(),
            }
        }
        // `McpServer` is #[non_exhaustive]; an unknown transport has no target to show.
        _ => TargetScan {
            target: String::new(),
            warnings: Vec::new(),
        },
    }
}

fn scan_command(command: &str, args: &[String]) -> TargetScan {
    let mut shown = Vec::with_capacity(args.len());
    let mut warnings = Vec::new();
    let mut warn = |position: usize, why: String| {
        warnings.push(format!(
            "argument {position} ({why}) looks like a secret; args are plain text in the config \
             and visible to other programs, so pass it as an env value (`mcp add -e`)"
        ));
    };
    let mut value_of: Option<String> = None;
    for (index, arg) in args.iter().enumerate() {
        let position = index + 1;
        if let Some(flag) = value_of.take()
            && !arg.starts_with('-')
            && !arg.is_empty()
        {
            warn(position, format!("the value of {flag}"));
            shown.push(REDACTED.to_owned());
            continue;
        }
        if arg.starts_with('-') {
            if let Some((flag, value)) = arg.split_once('=') {
                if !value.is_empty() && (is_secret_name(flag) || looks_like_token(value)) {
                    warn(position, format!("{flag}=…"));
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
            let (target, findings) = scan_url(arg);
            for what in findings {
                warn(position, format!("URL {what}"));
            }
            shown.push(target);
            continue;
        }
        if let Some((name, value)) = arg.split_once(':')
            && !value.trim().is_empty()
            && is_secret_name(name.trim())
        {
            warn(position, format!("header `{}`", name.trim()));
            shown.push(format!("{name}: {REDACTED}"));
            continue;
        }
        if looks_like_token(arg) {
            warn(position, "starts like an access token".to_owned());
            shown.push(REDACTED.to_owned());
            continue;
        }
        shown.push(arg.clone());
    }
    let target = std::iter::once(command.to_owned())
        .chain(shown)
        .collect::<Vec<_>>()
        .join(" ");
    TargetScan { target, warnings }
}

/// `url` with secret-looking parts replaced, and what each finding is ("password", "path",
/// "query parameter `key`"). A URL that does not parse is shown whole only when nothing in it
/// starts like a token ("text").
pub(super) fn scan_url(url: &str) -> (String, Vec<String>) {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return if url.split(['/', '?', '&', '=', '#']).any(looks_like_token) {
            (REDACTED.to_owned(), vec!["text".to_owned()])
        } else {
            (url.to_owned(), Vec::new())
        };
    };
    let mut findings = Vec::new();
    if parsed.password().is_some() {
        findings.push("password".to_owned());
        // `set_password` fails only for URLs that cannot have one, and this one has one.
        let _ = parsed.set_password(Some(URL_REDACTED));
    }
    if parsed
        .path_segments()
        .is_some_and(|mut segments| segments.any(looks_like_token))
    {
        findings.push("path".to_owned());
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
    }
    let pairs: Vec<(String, String)> = parsed.query_pairs().into_owned().collect();
    let secret_pair = |(name, value): &(String, String)| {
        !value.is_empty() && (is_secret_name(name) || looks_like_token(value))
    };
    if pairs.iter().any(secret_pair) {
        let mut query = parsed.query_pairs_mut();
        query.clear();
        for pair in &pairs {
            if secret_pair(pair) {
                findings.push(format!("query parameter `{}`", pair.0));
                query.append_pair(&pair.0, URL_REDACTED);
            } else {
                query.append_pair(&pair.0, &pair.1);
            }
        }
        drop(query);
    }
    let shown = if findings.is_empty() {
        url.to_owned()
    } else {
        parsed.to_string()
    };
    (shown, findings)
}

#[cfg(test)]
#[path = "mcp_doctor_secrets_tests.rs"]
mod tests;
