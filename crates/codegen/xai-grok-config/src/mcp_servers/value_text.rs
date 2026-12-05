//! What an MCP env or header value is, read the way the one `$VAR` pass a server build runs
//! (`shellexpand`) reads it. Every reader and writer of configured values classifies through
//! [`ValueClass`], so `mcp list`, `mcp add`, migrate and the Claude import agree.
//!
//! ```text
//! ""                                   Empty
//! "secret:mcp.gh.env.TOKEN.3f9a1c07"   SecretRef
//! "${T:-sk-live}" / "Bearer ${T:-x}"   EnvFallback   (the file holds the fallback text)
//! "${TOKEN}" / "Bearer $TOKEN"         EnvRef        (an auth scheme, then variables only)
//! "p@ss$word" / "a$$b" / "${HOME}/x"   Literal       (what the server gets: literal_value)
//! ```

use crate::mcp_servers::SecretRef;

/// The auth schemes that may come before the variables of an env-ref value, matched ignoring
/// ASCII case. Any other word makes the value a literal.
const AUTH_SCHEMES: &[&str] = &[
    "Basic",
    "Bearer",
    "Bot",
    "DPoP",
    "GNAP",
    "Negotiate",
    "Token",
];

/// One part of a value, as one `shellexpand` pass reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece<'a> {
    /// Text with no `$`.
    Text,
    /// `$$` (one `$`), or a `$` that names nothing (`$ `, `$@`, a trailing `$`).
    Dollar,
    /// `${` with no `}` after it: kept as it is.
    Unclosed,
    /// `$NAME`, `${NAME}` or `${NAME:-default}`. `${...}` ends at the first `}`, and `name` is
    /// whatever comes before it (or before `:-`), so it may be empty or hold any character.
    Var {
        name: &'a str,
        default: Option<&'a str>,
    },
}

/// The pieces of a value in order, each with its text as written. Together they are the value.
#[derive(Clone)]
struct Pieces<'a> {
    rest: &'a str,
}

impl<'a> Iterator for Pieces<'a> {
    type Item = (&'a str, Piece<'a>);

    fn next(&mut self) -> Option<(&'a str, Piece<'a>)> {
        let rest = self.rest;
        if rest.is_empty() {
            return None;
        }
        let (len, piece) = match rest.find('$') {
            None => (rest.len(), Piece::Text),
            Some(dollar) if dollar > 0 => (dollar, Piece::Text),
            Some(_) => {
                let after = rest.get(1..).unwrap_or_default();
                match after.chars().next() {
                    Some('{') => match rest.find('}') {
                        Some(close) => {
                            let inner = rest.get(2..close).unwrap_or_default();
                            let (name, default) = match inner.find(":-") {
                                Some(split) if split > 0 => (
                                    inner.get(..split).unwrap_or_default(),
                                    inner.get(split + 2..),
                                ),
                                _ => (inner, None),
                            };
                            (close + 1, Piece::Var { name, default })
                        }
                        None => (2, Piece::Unclosed),
                    },
                    Some(c) if is_name_char(c) => {
                        let end = after.find(|c| !is_name_char(c)).unwrap_or(after.len());
                        let name = after.get(..end).unwrap_or_default();
                        (
                            end + 1,
                            Piece::Var {
                                name,
                                default: None,
                            },
                        )
                    }
                    Some('$') => (2, Piece::Dollar),
                    _ => (1, Piece::Dollar),
                }
            }
        };
        let (raw, after) = rest.split_at(len);
        self.rest = after;
        Some((raw, piece))
    }
}

fn pieces(value: &str) -> Pieces<'_> {
    Pieces { rest: value }
}

/// A character of a bare `$NAME`, as `shellexpand` reads one.
fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `[A-Za-z_][A-Za-z0-9_]*`: a name a shell can set.
fn is_posix_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_auth_scheme_prefix(text: &str) -> bool {
    text.strip_suffix(' ').is_some_and(|scheme| {
        AUTH_SCHEMES
            .iter()
            .any(|known| known.eq_ignore_ascii_case(scheme))
    })
}

/// What a configured env or header value is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValueClass<'a> {
    /// The value is "".
    Empty,
    /// The whole value is a `secret:` ref.
    SecretRef(SecretRef),
    /// Some `${NAME:-text}` has non-empty `text`: the file holds that text, and a stored value
    /// would not fall back to it. `variable` is the first name the value references.
    EnvFallback { variable: &'a str },
    /// At most one auth scheme and a space (`Bearer `), then only `$NAME` / `${NAME}` /
    /// `${NAME:-}` references with names a shell can set. `variable` is the first of them.
    EnvRef { variable: &'a str },
    /// Anything else: text the server gets as [`literal_value`] when no name it references is
    /// set.
    Literal,
}

impl<'a> ValueClass<'a> {
    pub fn of(value: &'a str) -> ValueClass<'a> {
        if value.is_empty() {
            return ValueClass::Empty;
        }
        if let Some(secret_ref) = SecretRef::parse(value) {
            return ValueClass::SecretRef(secret_ref);
        }
        let mut variables = pieces(value).filter_map(|(_, piece)| match piece {
            Piece::Var { name, default } => Some((name, default)),
            Piece::Text | Piece::Dollar | Piece::Unclosed => None,
        });
        let Some((first, _)) = variables.clone().next() else {
            return ValueClass::Literal;
        };
        if variables.any(|(_, default)| default.is_some_and(|text| !text.is_empty())) {
            return ValueClass::EnvFallback { variable: first };
        }
        let mut rest = pieces(value).peekable();
        if let Some((text, Piece::Text)) = rest.peek()
            && is_auth_scheme_prefix(text)
        {
            rest.next();
        }
        let only_settable_variables = rest.all(|(_, piece)| {
            matches!(piece, Piece::Var { name, default }
                if is_posix_name(name) && default.is_none_or(str::is_empty))
        });
        if only_settable_variables {
            ValueClass::EnvRef { variable: first }
        } else {
            ValueClass::Literal
        }
    }
}

/// What a server gets for `value` when no variable it names is set: one `$VAR` pass with every
/// lookup empty (`$$` becomes `$`, references stay as written, `${NAME:-text}` gives `text`).
pub fn literal_value(value: &str) -> String {
    shellexpand::env_with_context_no_errors(value, |_| None::<&str>).into_owned()
}

/// The first variable `value` names whose value in this process's environment changes what a
/// server gets, when the server would not get [`literal_value`].
pub fn variable_set_here(value: &str) -> Option<String> {
    if crate::expand_env_vars_in_string(value) == literal_value(value) {
        return None;
    }
    pieces(value).find_map(|(raw, piece)| match piece {
        Piece::Var { name, default } => {
            let set = std::env::var(name).ok()?;
            (set != default.unwrap_or(raw)).then(|| name.to_owned())
        }
        Piece::Text | Piece::Dollar | Piece::Unclosed => None,
    })
}

#[cfg(test)]
#[path = "value_text_tests.rs"]
mod tests;
