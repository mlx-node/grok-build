//! Config deserialization whose errors say where and what type, never what value.
//!
//! [`from_value`] runs toml's own `Value` deserializer behind a wrapper that only swaps the error
//! type: every `deserialize_*` call and visitor callback is forwarded as it is. The wrapper's
//! [`Error`] keeps the kind of value and the expected type but drops the value, and records the
//! key path as an error goes up.
//!
//! ```text
//! port = "sk-live"       `server.port`: invalid type: a string, expected u16
//! mode = "sk-live"       `mode`: unknown variant, expected one of `auto`, `manual`
//! key = "sk-live         TOML parse error at line 1, column 15: invalid basic string, expected `"`
//! ```
//!
//! [`parse_value`] and [`parse_document`] do the same for syntax errors: toml's and toml_edit's
//! `Display` print the line the error is on, so [`ParseError`] keeps only its place and message.

use std::cell::RefCell;
use std::fmt;

use serde::de::{self, DeserializeOwned, DeserializeSeed, Expected, Unexpected, Visitor};

/// A config value that does not fit its type. The text names the key path and the expected type;
/// a message a custom deserializer wrote is dropped when it quotes a string of the config.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// Innermost segment first.
    path: Vec<Segment>,
    what: String,
    /// Written by `Error::custom`: by a deserializer of the config's own types, which may quote
    /// the value it was given.
    custom: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Segment {
    Key(String),
    Index(usize),
}

impl Error {
    fn new(what: String, custom: bool) -> Error {
        Error {
            path: Vec::new(),
            what,
            custom,
        }
    }

    fn within(mut self, segment: Segment) -> Error {
        self.path.push(segment);
        self
    }

    fn within_key(self, key: Option<String>) -> Error {
        match key {
            Some(key) => self.within(Segment::Key(key)),
            None => self,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            return f.write_str(&self.what);
        }
        f.write_str("`")?;
        for (n, segment) in self.path.iter().rev().enumerate() {
            match segment {
                Segment::Key(key) if n == 0 => f.write_str(key)?,
                Segment::Key(key) => write!(f, ".{key}")?,
                Segment::Index(index) => write!(f, "[{index}]")?,
            }
        }
        write!(f, "`: {}", self.what)
    }
}

impl std::error::Error for Error {}

impl de::Error for Error {
    fn custom<T: fmt::Display>(msg: T) -> Error {
        Error::new(msg.to_string(), true)
    }

    fn invalid_type(unexp: Unexpected<'_>, exp: &dyn Expected) -> Error {
        Error::new(
            format!("invalid type: {}, expected {exp}", kind(&unexp)),
            false,
        )
    }

    fn invalid_value(unexp: Unexpected<'_>, exp: &dyn Expected) -> Error {
        Error::new(
            format!("invalid value: {}, expected {exp}", kind(&unexp)),
            false,
        )
    }

    fn invalid_length(len: usize, exp: &dyn Expected) -> Error {
        Error::new(format!("invalid length {len}, expected {exp}"), false)
    }

    fn unknown_variant(_variant: &str, expected: &'static [&'static str]) -> Error {
        Error::new(
            format!("unknown variant, {}", OneOf(expected, "variants")),
            false,
        )
    }

    fn unknown_field(field: &str, expected: &'static [&'static str]) -> Error {
        Error::new(
            format!("unknown field `{field}`, {}", OneOf(expected, "fields")),
            false,
        )
    }

    fn missing_field(field: &'static str) -> Error {
        Error::new(format!("missing field `{field}`"), false)
    }

    fn duplicate_field(field: &'static str) -> Error {
        Error::new(format!("duplicate field `{field}`"), false)
    }
}

/// The kind of an unexpected value, without the value.
fn kind(unexp: &Unexpected<'_>) -> &'static str {
    match unexp {
        Unexpected::Bool(_) => "a boolean",
        Unexpected::Unsigned(_) | Unexpected::Signed(_) => "an integer",
        Unexpected::Float(_) => "a float",
        Unexpected::Char(_) => "a character",
        Unexpected::Str(_) => "a string",
        Unexpected::Bytes(_) => "bytes",
        Unexpected::Unit => "unit",
        Unexpected::Option => "an option",
        Unexpected::NewtypeStruct => "a newtype struct",
        Unexpected::Seq => "an array",
        Unexpected::Map => "a table",
        Unexpected::Enum => "an enum",
        Unexpected::UnitVariant => "a unit variant",
        Unexpected::NewtypeVariant => "a newtype variant",
        Unexpected::TupleVariant => "a tuple variant",
        Unexpected::StructVariant => "a struct variant",
        Unexpected::Other(_) => "a value",
    }
}

struct OneOf(&'static [&'static str], &'static str);

impl fmt::Display for OneOf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let OneOf(names, what) = *self;
        if names.is_empty() {
            return write!(f, "there are no {what}");
        }
        f.write_str("expected one of ")?;
        for (n, name) in names.iter().enumerate() {
            if n > 0 {
                f.write_str(", ")?;
            }
            write!(f, "`{name}`")?;
        }
        Ok(())
    }
}

/// A TOML syntax error: where it is and what the parser expected, never the text there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// 1-based line and column.
    at: Option<(usize, usize)>,
    message: String,
}

impl ParseError {
    fn new(src: &str, span: Option<std::ops::Range<usize>>, message: &str) -> ParseError {
        ParseError {
            at: span.map(|span| line_col(src, span.start)),
            message: message.trim_end().to_owned(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.at {
            Some((line, column)) => write!(
                f,
                "TOML parse error at line {line}, column {column}: {}",
                self.message
            ),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ParseError {}

/// 1-based (line, column) of a byte offset within `src`.
fn line_col(src: &str, byte: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for (i, ch) in src.char_indices() {
        if i >= byte {
            break;
        }
        if ch == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// Parse a TOML document.
pub fn parse_value(src: &str) -> Result<toml::Value, ParseError> {
    toml::from_str(src)
        .map_err(|error: toml::de::Error| ParseError::new(src, error.span(), error.message()))
}

/// Parse a TOML document for an edit that keeps its comments and layout.
pub fn parse_document(src: &str) -> Result<toml_edit::DocumentMut, ParseError> {
    src.parse::<toml_edit::DocumentMut>()
        .map_err(|error| ParseError::new(src, error.span(), error.message()))
}

/// Deserialize `T` from a copy of `value`.
pub fn from_value<T: DeserializeOwned>(value: &toml::Value) -> Result<T, Error> {
    let track = Track::default();
    T::deserialize(Wrap::new(value.clone(), &track)).map_err(|error| scrubbed(error, value))
}

/// [`from_value`], also returning the path of each key `T` has no field for.
pub fn from_value_collecting_unknown<T: DeserializeOwned>(
    value: &toml::Value,
) -> Result<(T, Vec<String>), Error> {
    let track = Track::default();
    let mut unknown = Vec::new();
    let parsed = serde_ignored::deserialize(Wrap::new(value.clone(), &track), |path| {
        unknown.push(path.to_string());
    })
    .map_err(|error| scrubbed(error, value))?;
    Ok((parsed, unknown))
}

fn scrubbed(mut error: Error, value: &toml::Value) -> Error {
    if error.custom && quotes_a_string_of(&error.what, value) {
        error.what = "invalid value".to_owned();
    }
    error
}

/// Strings shorter than this are not looked for: words such as `false` are also in the messages
/// that name what was expected. The same floor as the MCP stderr scrubber.
const QUOTED_STRING_MIN_CHARS: usize = 8;

/// Whether `text` holds a string of `value` long enough to be a secret.
fn quotes_a_string_of(text: &str, value: &toml::Value) -> bool {
    match value {
        toml::Value::String(s) => {
            s.chars().count() >= QUOTED_STRING_MIN_CHARS
                && (text.contains(s.as_str()) || text.contains(&s.escape_debug().to_string()))
        }
        toml::Value::Array(items) => items.iter().any(|item| quotes_a_string_of(text, item)),
        toml::Value::Table(table) => table.values().any(|item| quotes_a_string_of(text, item)),
        toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_) => false,
    }
}

/// State shared by every wrapper of one deserialization.
#[derive(Default)]
struct Track {
    /// The error a visitor or seed returned while toml's deserializer was running. toml gets an
    /// error of its own type with the same text, and this one is taken back when toml returns.
    stashed: RefCell<Option<Error>>,
    /// The map key or variant name read last.
    key: RefCell<Option<String>>,
}

impl Track {
    fn stash<E: de::Error>(&self, error: Error) -> E {
        let text = error.to_string();
        *self.stashed.borrow_mut() = Some(error);
        E::custom(text)
    }

    /// The error toml returned: the stashed one when toml only passed it up, else toml's own,
    /// which never holds a value. Its first line is the message; the rest is toml's key path.
    fn unstash<E: fmt::Display>(&self, error: E) -> Error {
        self.stashed.borrow_mut().take().unwrap_or_else(|| {
            let text = error.to_string();
            Error::new(text.lines().next().unwrap_or_default().to_owned(), true)
        })
    }
}

struct Wrap<'t, D> {
    inner: D,
    track: &'t Track,
    /// The value is a map key or variant name: record it.
    key: bool,
}

impl<'t> Wrap<'t, toml::Value> {
    fn new(inner: toml::Value, track: &'t Track) -> Self {
        Wrap {
            inner,
            track,
            key: false,
        }
    }
}

struct WrapVisitor<'t, V> {
    inner: V,
    track: &'t Track,
    key: bool,
}

struct WrapSeed<'t, S> {
    inner: S,
    track: &'t Track,
    key: bool,
}

struct WrapSeq<'t, A> {
    inner: A,
    track: &'t Track,
    index: usize,
}

struct WrapMap<'t, A> {
    inner: A,
    track: &'t Track,
    key: Option<String>,
}

struct WrapEnum<'t, A> {
    inner: A,
    track: &'t Track,
}

struct WrapVariant<'t, A> {
    inner: A,
    track: &'t Track,
    name: Option<String>,
}

macro_rules! forward_deserialize {
    ($($method:ident($($arg:ident: $ty:ty),*))*) => {$(
        fn $method<V: Visitor<'de>>(self, $($arg: $ty,)* visitor: V) -> Result<V::Value, Error> {
            let track = self.track;
            let visitor = WrapVisitor { inner: visitor, track, key: self.key };
            self.inner
                .$method($($arg,)* visitor)
                .map_err(|error| track.unstash(error))
        }
    )*};
}

impl<'de, D: de::Deserializer<'de>> de::Deserializer<'de> for Wrap<'_, D> {
    type Error = Error;

    forward_deserialize! {
        deserialize_any()
        deserialize_bool()
        deserialize_i8()
        deserialize_i16()
        deserialize_i32()
        deserialize_i64()
        deserialize_i128()
        deserialize_u8()
        deserialize_u16()
        deserialize_u32()
        deserialize_u64()
        deserialize_u128()
        deserialize_f32()
        deserialize_f64()
        deserialize_char()
        deserialize_str()
        deserialize_string()
        deserialize_bytes()
        deserialize_byte_buf()
        deserialize_option()
        deserialize_unit()
        deserialize_unit_struct(name: &'static str)
        deserialize_newtype_struct(name: &'static str)
        deserialize_seq()
        deserialize_tuple(len: usize)
        deserialize_tuple_struct(name: &'static str, len: usize)
        deserialize_map()
        deserialize_struct(name: &'static str, fields: &'static [&'static str])
        deserialize_enum(name: &'static str, variants: &'static [&'static str])
        deserialize_identifier()
        deserialize_ignored_any()
    }

    fn is_human_readable(&self) -> bool {
        self.inner.is_human_readable()
    }
}

macro_rules! forward_visit {
    ($($method:ident($ty:ty))*) => {$(
        fn $method<E: de::Error>(self, v: $ty) -> Result<V::Value, E> {
            let track = self.track;
            self.inner.$method::<Error>(v).map_err(|error| track.stash(error))
        }
    )*};
}

macro_rules! forward_visit_key {
    ($($method:ident($ty:ty))*) => {$(
        fn $method<E: de::Error>(self, v: $ty) -> Result<V::Value, E> {
            let track = self.track;
            if self.key {
                *track.key.borrow_mut() = Some(AsRef::<str>::as_ref(&v).to_owned());
            }
            self.inner.$method::<Error>(v).map_err(|error| track.stash(error))
        }
    )*};
}

impl<'de, V: Visitor<'de>> Visitor<'de> for WrapVisitor<'_, V> {
    type Value = V::Value;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner.expecting(f)
    }

    forward_visit! {
        visit_bool(bool)
        visit_i8(i8)
        visit_i16(i16)
        visit_i32(i32)
        visit_i64(i64)
        visit_i128(i128)
        visit_u8(u8)
        visit_u16(u16)
        visit_u32(u32)
        visit_u64(u64)
        visit_u128(u128)
        visit_f32(f32)
        visit_f64(f64)
        visit_char(char)
        visit_bytes(&[u8])
        visit_borrowed_bytes(&'de [u8])
        visit_byte_buf(Vec<u8>)
    }

    forward_visit_key! {
        visit_str(&str)
        visit_borrowed_str(&'de str)
        visit_string(String)
    }

    fn visit_none<E: de::Error>(self) -> Result<V::Value, E> {
        let track = self.track;
        self.inner
            .visit_none::<Error>()
            .map_err(|error| track.stash(error))
    }

    fn visit_unit<E: de::Error>(self) -> Result<V::Value, E> {
        let track = self.track;
        self.inner
            .visit_unit::<Error>()
            .map_err(|error| track.stash(error))
    }

    fn visit_some<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<V::Value, D::Error> {
        let track = self.track;
        let deserializer = Wrap {
            inner: deserializer,
            track,
            key: false,
        };
        self.inner
            .visit_some(deserializer)
            .map_err(|error| track.stash(error))
    }

    fn visit_newtype_struct<D: de::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<V::Value, D::Error> {
        let track = self.track;
        let deserializer = Wrap {
            inner: deserializer,
            track,
            key: false,
        };
        self.inner
            .visit_newtype_struct(deserializer)
            .map_err(|error| track.stash(error))
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        let track = self.track;
        let seq = WrapSeq {
            inner: seq,
            track,
            index: 0,
        };
        self.inner
            .visit_seq(seq)
            .map_err(|error| track.stash(error))
    }

    fn visit_map<A: de::MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        let track = self.track;
        let map = WrapMap {
            inner: map,
            track,
            key: None,
        };
        self.inner
            .visit_map(map)
            .map_err(|error| track.stash(error))
    }

    fn visit_enum<A: de::EnumAccess<'de>>(self, data: A) -> Result<V::Value, A::Error> {
        let track = self.track;
        let data = WrapEnum { inner: data, track };
        self.inner
            .visit_enum(data)
            .map_err(|error| track.stash(error))
    }
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for WrapSeed<'_, S> {
    type Value = S::Value;

    fn deserialize<D: de::Deserializer<'de>>(self, deserializer: D) -> Result<S::Value, D::Error> {
        let track = self.track;
        let deserializer = Wrap {
            inner: deserializer,
            track,
            key: self.key,
        };
        self.inner
            .deserialize(deserializer)
            .map_err(|error| track.stash(error))
    }
}

impl<'de, A: de::SeqAccess<'de>> de::SeqAccess<'de> for WrapSeq<'_, A> {
    type Error = Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Error> {
        let track = self.track;
        let index = self.index;
        self.index += 1;
        let seed = WrapSeed {
            inner: seed,
            track,
            key: false,
        };
        self.inner
            .next_element_seed(seed)
            .map_err(|error| track.unstash(error).within(Segment::Index(index)))
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

impl<'de, A: de::MapAccess<'de>> de::MapAccess<'de> for WrapMap<'_, A> {
    type Error = Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Error> {
        let track = self.track;
        let seed = WrapSeed {
            inner: seed,
            track,
            key: true,
        };
        let key = self.inner.next_key_seed(seed);
        self.key = track.key.borrow_mut().take();
        key.map_err(|error| track.unstash(error))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, Error> {
        let track = self.track;
        let key = self.key.take();
        let seed = WrapSeed {
            inner: seed,
            track,
            key: false,
        };
        self.inner
            .next_value_seed(seed)
            .map_err(|error| track.unstash(error).within_key(key))
    }

    fn size_hint(&self) -> Option<usize> {
        self.inner.size_hint()
    }
}

impl<'t, 'de, A: de::EnumAccess<'de>> de::EnumAccess<'de> for WrapEnum<'t, A> {
    type Error = Error;
    type Variant = WrapVariant<'t, A::Variant>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), Error> {
        let track = self.track;
        let seed = WrapSeed {
            inner: seed,
            track,
            key: true,
        };
        let variant = self.inner.variant_seed(seed);
        let name = track.key.borrow_mut().take();
        let (value, variant) = variant.map_err(|error| track.unstash(error))?;
        Ok((
            value,
            WrapVariant {
                inner: variant,
                track,
                name,
            },
        ))
    }
}

impl<'de, A: de::VariantAccess<'de>> de::VariantAccess<'de> for WrapVariant<'_, A> {
    type Error = Error;

    fn unit_variant(self) -> Result<(), Error> {
        let track = self.track;
        let name = self.name;
        self.inner
            .unit_variant()
            .map_err(|error| track.unstash(error).within_key(name))
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value, Error> {
        let track = self.track;
        let name = self.name;
        let seed = WrapSeed {
            inner: seed,
            track,
            key: false,
        };
        self.inner
            .newtype_variant_seed(seed)
            .map_err(|error| track.unstash(error).within_key(name))
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, Error> {
        let track = self.track;
        let name = self.name;
        let visitor = WrapVisitor {
            inner: visitor,
            track,
            key: false,
        };
        self.inner
            .tuple_variant(len, visitor)
            .map_err(|error| track.unstash(error).within_key(name))
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Error> {
        let track = self.track;
        let name = self.name;
        let visitor = WrapVisitor {
            inner: visitor,
            track,
            key: false,
        };
        self.inner
            .struct_variant(fields, visitor)
            .map_err(|error| track.unstash(error).within_key(name))
    }
}

#[cfg(test)]
#[path = "toml_de_tests.rs"]
mod tests;
