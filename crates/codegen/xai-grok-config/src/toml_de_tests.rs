use std::collections::BTreeMap;

use serde::Deserialize;

use super::*;

const SENTINEL: &str = "SENTINEL-sk-live-4f1d";

#[derive(Debug, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Auto,
    Manual,
    Limit { max: u32 },
}

#[derive(Debug, Deserialize, PartialEq)]
#[serde(untagged)]
enum Either {
    Number(u32),
    Words(Vec<String>),
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Server {
    port: u16,
    enabled: bool,
    mode: Option<Mode>,
    tags: Vec<String>,
    env: BTreeMap<String, String>,
}

#[derive(Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
struct Root {
    name: String,
    server: Server,
    servers: Vec<Server>,
    either: Option<Either>,
    #[serde(deserialize_with = "echoes_its_input")]
    echoed: String,
    #[serde(flatten)]
    rest: BTreeMap<String, toml::Value>,
}

fn echoes_its_input<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    Err(de::Error::custom(format!("cannot use {text:?} here")))
}

fn root(text: &str) -> toml::Value {
    toml::from_str(text).expect("valid TOML")
}

fn error_text<T: DeserializeOwned + fmt::Debug>(text: &str) -> String {
    from_value::<T>(&root(text))
        .expect_err("a type error")
        .to_string()
}

#[test]
fn a_type_error_keeps_the_path_and_the_expected_type_but_not_the_value() {
    for (text, expected) in [
        (
            format!("[server]\nport = \"{SENTINEL}\""),
            "`server.port`: invalid type: a string, expected u16",
        ),
        (
            format!("[server]\nenabled = \"{SENTINEL}\""),
            "`server.enabled`: invalid type: a string, expected a boolean",
        ),
        (
            format!("[server]\nmode = \"{SENTINEL}\""),
            "`server.mode`: unknown variant, expected one of `auto`, `manual`, `limit`",
        ),
        (
            format!("[server.mode.limit]\nmax = \"{SENTINEL}\""),
            "`server.mode.limit.max`: invalid type: a string, expected u32",
        ),
        (
            format!("[[servers]]\n[[servers]]\ntags = [\"a\", {{ x = \"{SENTINEL}\" }}]"),
            "`servers[1].tags[1]`: invalid type: a table, expected a string",
        ),
        (
            format!("[server.env]\nTOKEN = [\"{SENTINEL}\"]"),
            "`server.env.TOKEN`: invalid type: an array, expected a string",
        ),
        (
            "[server]\nport = 70000".to_owned(),
            "`server.port`: invalid value: an integer, expected u16",
        ),
        (
            format!("echoed = \"{SENTINEL}\""),
            "`echoed`: invalid value",
        ),
        (
            format!("echoed = '{SENTINEL}\"'"),
            "`echoed`: invalid value",
        ),
    ] {
        let message = error_text::<Root>(&text);
        assert_eq!(expected, message, "{text}");
        assert!(!message.contains(SENTINEL), "{message}");
    }
}

#[test]
fn a_flattened_or_untagged_error_holds_no_value() {
    let message = error_text::<Root>(&format!("either = \"{SENTINEL}\""));
    assert!(message.contains("either"), "{message}");
    assert!(!message.contains(SENTINEL), "{message}");
}

#[test]
fn a_custom_message_without_the_value_is_kept() {
    #[derive(Debug, Deserialize)]
    struct Checked {
        #[serde(deserialize_with = "names_no_value")]
        _value: String,
    }
    fn names_no_value<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<String, D::Error> {
        String::deserialize(deserializer)?;
        Err(de::Error::custom("must be a URL"))
    }
    assert_eq!(
        "`_value`: must be a URL",
        error_text::<Checked>(&format!("_value = \"{SENTINEL}\""))
    );
}

/// A short word of the config is also in messages that name what was expected (`true or false`),
/// so only a string long enough to be a secret blanks a message.
#[test]
fn a_custom_message_that_quotes_a_short_word_is_kept() {
    #[derive(Debug, Deserialize)]
    struct Flag {
        #[serde(deserialize_with = "names_a_boolean_word")]
        _flag: bool,
    }
    fn names_a_boolean_word<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<bool, D::Error> {
        let text = String::deserialize(deserializer)?;
        Err(de::Error::custom(format!(
            "expected true or false, found the quoted \"{text}\""
        )))
    }
    assert_eq!(
        "`_flag`: expected true or false, found the quoted \"false\"",
        error_text::<Flag>("_flag = \"false\"")
    );
}

#[test]
fn valid_config_reads_as_toml_reads_it() {
    let text = format!(
        "name = \"n\"\nother = 1\n[server]\nport = 8080\nenabled = true\nmode = \"manual\"\n\
         tags = [\"a\", \"b\"]\nenv = {{ A = \"{SENTINEL}\" }}\n[[servers]]\nmode = {{ limit = {{ max = 3 }} }}\n\
         [[servers]]\nport = 1\n"
    );
    for text in [
        text.as_str(),
        "either = 5",
        "either = [\"x\", \"y\"]",
        "when = 1979-05-27T07:32:00Z",
        "",
    ] {
        let value = root(text);
        let expected: Root = value.clone().try_into().expect("toml reads it");
        assert_eq!(
            expected,
            from_value::<Root>(&value).expect("reads it"),
            "{text}"
        );
    }
}

#[test]
fn unknown_keys_are_collected_with_their_path() {
    let value = root("[server]\nport = 1\nprot = 2\n[[servers]]\nnope = true\n");
    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    struct Strict {
        server: Server,
        servers: Vec<Server>,
    }
    let (strict, unknown) = from_value_collecting_unknown::<Strict>(&value).expect("reads it");
    assert_eq!(1, strict.server.port);
    assert_eq!(vec!["server.prot", "servers.0.nope"], unknown);
}

#[test]
fn a_syntax_error_names_its_place_but_not_the_line() {
    let src = format!("[server]\nname = \"ok\"\napi_key = \"é{SENTINEL}\n");
    let toml_s_own = toml::from_str::<toml::Value>(&src)
        .expect_err("unterminated")
        .to_string();
    let place = toml_s_own.lines().next().expect("a first line");
    assert!(
        place.starts_with("TOML parse error at line 3, column "),
        "{place}"
    );
    for message in [
        parse_value(&src).expect_err("unterminated").to_string(),
        parse_document(&src).expect_err("unterminated").to_string(),
    ] {
        assert!(message.starts_with(&format!("{place}: ")), "{message}");
        assert!(!message.contains(SENTINEL), "{message}");
        assert!(!message.contains('\n'), "{message}");
    }
    assert!(parse_value("").expect("empty").as_table().is_some());
    assert!(parse_document("").expect("empty").is_empty());
}

#[test]
fn a_toml_error_is_kept_without_toml_s_own_path() {
    #[derive(Debug, Deserialize)]
    struct Pair {
        _pair: (u8, u8),
    }
    #[derive(Debug, Deserialize)]
    struct Needs {
        _needed: u8,
    }
    assert_eq!(
        "`_pair`: invalid length 1, expected a tuple of size 2",
        error_text::<Pair>("_pair = [1]")
    );
    assert_eq!("missing field `_needed`", error_text::<Needs>("other = 1"));
    assert_eq!(
        "`server.mode`: invalid type: unit variant, expected string only",
        error_text::<Root>("[server]\nmode = 5")
    );
}
