//! The query of an MCP server URL read as written, and URLs made safe to print.
//!
//! ```text
//! https://u:p@h/mcp/sk-0123456789abcdef?key=v&n#t
//!   query_pairs_raw   [("key", Some("v")), ("n", None)]           nothing decoded
//!   redact_url        https://REDACTED@h/mcp/REDACTED?key=REDACTED&n#REDACTED
//! ```

/// What a printed URL shows in place of a part it hides.
const REDACTED: &str = "REDACTED";

/// What a printed URL that cannot be parsed shows instead: nothing in it is known to be safe.
const UNPARSED_URL: &str = "<unparsed URL>";

/// How well-known tokens start; a value with one of these and at least [`MIN_TOKEN_LEN`] bytes
/// looks like a secret whatever it is named.
pub const TOKEN_PREFIXES: &[&str] = &[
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

pub const MIN_TOKEN_LEN: usize = 16;

/// Whether a value starts like a well-known token.
pub fn looks_like_token(value: &str) -> bool {
    value.len() >= MIN_TOKEN_LEN && TOKEN_PREFIXES.iter().any(|p| value.starts_with(p))
}

/// One `name=value` (or bare `name`) of a URL query, as written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryPair<'a> {
    pub name: &'a str,
    /// `None` for a bare `name` with no `=`.
    pub value: Option<&'a str>,
}

/// `url`'s query split at the first `?` and before the first `#`, `&` by `&`, each part at its
/// first `=`. Nothing is decoded; empty parts are left out.
pub fn query_pairs_raw(url: &str) -> Vec<QueryPair<'_>> {
    query_of(url)
        .map(|query| {
            query
                .split('&')
                .filter(|part| !part.is_empty())
                .map(split_pair)
                .collect()
        })
        .unwrap_or_default()
}

/// `url` with the value of each query pair for which `replace(name, raw value)` gives text
/// replaced by that text; every other byte stays as it is. A bare `name` is passed with an empty
/// raw value, and a replaced one becomes `name=text`.
pub fn replace_query_values(
    url: &str,
    replace: impl FnMut(&str, &str) -> Option<String>,
) -> String {
    let Some(range) = query_range(url) else {
        return url.to_owned();
    };
    let (Some(head), Some(query), Some(tail)) = (
        url.get(..range.start),
        url.get(range.clone()),
        url.get(range.end..),
    ) else {
        return url.to_owned();
    };
    format!("{head}{}{tail}", rewrite_query(query, replace))
}

/// A stored query value as it goes into a URL: every byte but `A-Z a-z 0-9 - _ . ~`
/// percent-encoded.
pub fn encode_query_value(value: &str) -> String {
    urlencoding::encode(value).into_owned()
}

/// A raw query value with its percent-escapes decoded; `+` stays `+`. `None` when the bytes are
/// not UTF-8.
pub fn decode_query_value(raw: &str) -> Option<String> {
    urlencoding::decode(raw)
        .ok()
        .map(|value| value.into_owned())
}

/// `url` as it may be printed: userinfo, path segments that look like tokens, every non-empty
/// query value and the fragment replaced by `REDACTED`; query names are kept. A URL that does
/// not parse is printed as `<unparsed URL>`.
pub fn redact_url(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return UNPARSED_URL.to_owned();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        // Both fail only for URLs that cannot have userinfo, and this one has some.
        let _ = parsed.set_password(None);
        let _ = parsed.set_username(REDACTED);
    }
    if parsed
        .path_segments()
        .is_some_and(|mut segments| segments.any(looks_like_token))
    {
        let path: Vec<&str> = parsed
            .path_segments()
            .into_iter()
            .flatten()
            .map(|segment| {
                if looks_like_token(segment) {
                    REDACTED
                } else {
                    segment
                }
            })
            .collect();
        let path = path.join("/");
        parsed.set_path(&path);
    }
    if let Some(query) = parsed.query().map(str::to_owned) {
        let query = rewrite_query(&query, |_, raw| {
            (!raw.is_empty()).then(|| REDACTED.to_owned())
        });
        parsed.set_query(Some(&query));
    }
    if parsed.fragment().is_some() {
        parsed.set_fragment(Some(REDACTED));
    }
    parsed.into()
}

/// `text` with each `http://` or `https://` URL in it passed through [`redact_url`]. A URL ends
/// at whitespace, a quote, `<`, `>`, `)`, `]` or a backtick.
pub fn redact_urls_in_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = next_url_start(rest) {
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let end = from.find(ends_url).unwrap_or(from.len());
        let (url, after) = from.split_at(end);
        out.push_str(&redact_url(url));
        rest = after;
    }
    out.push_str(rest);
    out
}

fn next_url_start(text: &str) -> Option<usize> {
    ["http://", "https://"]
        .into_iter()
        .filter_map(|scheme| text.find(scheme))
        .min()
}

fn ends_url(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '`')
}

/// Where the query of `url` is: after the first `?`, before the first `#`.
fn query_range(url: &str) -> Option<std::ops::Range<usize>> {
    let end = url.find('#').unwrap_or(url.len());
    let start = url.get(..end)?.find('?')? + 1;
    Some(start..end)
}

fn query_of(url: &str) -> Option<&str> {
    url.get(query_range(url)?)
}

fn split_pair(part: &str) -> QueryPair<'_> {
    match part.split_once('=') {
        Some((name, value)) => QueryPair {
            name,
            value: Some(value),
        },
        None => QueryPair {
            name: part,
            value: None,
        },
    }
}

/// `query` with the values `replace` gives text for replaced, every other byte kept. An empty
/// part is never passed.
fn rewrite_query(query: &str, mut replace: impl FnMut(&str, &str) -> Option<String>) -> String {
    query
        .split('&')
        .map(|part| {
            let QueryPair { name, value } = split_pair(part);
            let replaced = (!part.is_empty())
                .then(|| replace(name, value.unwrap_or_default()))
                .flatten();
            match replaced {
                Some(value) => format!("{name}={value}"),
                None => part.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
#[path = "url_parts_tests.rs"]
mod tests;
