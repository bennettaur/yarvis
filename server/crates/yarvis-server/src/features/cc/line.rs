//! One transcript or history line, read without building a `serde_json::Value`
//! tree: strings borrow from the line when they have no escapes, and the
//! fields nobody reads (tool results, tool inputs, usage, ...) are skipped
//! without being materialized.
//!
//! Claude Code's files are not ours, so every field is read leniently: a
//! field of an unexpected type is treated as absent rather than failing the
//! line, and so is a line that isn't an object. A key that repeats takes its
//! last value, as `JSON.parse` does, even when that value has the wrong type.
//! (Only text that isn't JSON at all fails a line.)

use std::borrow::Cow;
use std::fmt;

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Number;

/// Implements the `Visitor` methods a lenient field ignores: every scalar,
/// `null`, and (consuming it) any array. The map is the caller's.
macro_rules! ignore_scalars {
    () => {
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(Default::default())
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(Default::default())
        }
    };
}

/// A string if the field is one, else nothing. Empty strings are kept: what
/// an empty one means is the caller's rule.
#[derive(Default)]
pub(super) struct Str<'a>(pub Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for Str<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Str<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Str<'a>, E> {
                Ok(Str(Some(Cow::Borrowed(s))))
            }
            fn visit_string<E: de::Error>(self, s: String) -> Result<Str<'a>, E> {
                Ok(Str(Some(Cow::Owned(s))))
            }
            // An escaped string arrives here, from the parser's scratch space.
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Str<'a>, E> {
                Ok(Str(Some(Cow::Owned(s.to_owned()))))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Str<'a>, E> {
                Ok(Str(None))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Str<'a>, E> {
                Ok(Str(None))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Str<'a>, E> {
                Ok(Str(None))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Str<'a>, E> {
                Ok(Str(None))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Str<'a>, E> {
                Ok(Str(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Str<'a>, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Str(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Str<'a>, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Str(None))
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// JavaScript truthiness: `false`, `0`, `""` and `null` are not.
#[derive(Default)]
struct Truthy(bool);

impl<'de> Deserialize<'de> for Truthy {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Truthy;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            fn visit_bool<E: de::Error>(self, b: bool) -> Result<Truthy, E> {
                Ok(Truthy(b))
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Truthy, E> {
                Ok(Truthy(n != 0))
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Truthy, E> {
                Ok(Truthy(n != 0))
            }
            fn visit_f64<E: de::Error>(self, n: f64) -> Result<Truthy, E> {
                Ok(Truthy(n != 0.0 && !n.is_nan()))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Truthy, E> {
                Ok(Truthy(!s.is_empty()))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Truthy, E> {
                Ok(Truthy(false))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Truthy, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Truthy(true))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Truthy, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Truthy(true))
            }
        }
        d.deserialize_any(V)
    }
}

/// `timestamp` is a string in transcripts and a number in the history file.
#[derive(Default)]
struct StrOrNumber<'a> {
    text: Option<Cow<'a, str>>,
    number: Option<Number>,
}

impl<'de: 'a, 'a> Deserialize<'de> for StrOrNumber<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = StrOrNumber<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Self::Value, E> {
                Ok(StrOrNumber {
                    text: Some(Cow::Borrowed(s)),
                    number: None,
                })
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                Ok(StrOrNumber {
                    text: Some(Cow::Owned(s.to_owned())),
                    number: None,
                })
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Self::Value, E> {
                Ok(StrOrNumber {
                    text: None,
                    number: Some(n.into()),
                })
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Self::Value, E> {
                Ok(StrOrNumber {
                    text: None,
                    number: Some(n.into()),
                })
            }
            fn visit_f64<E: de::Error>(self, n: f64) -> Result<Self::Value, E> {
                Ok(StrOrNumber {
                    text: None,
                    number: Number::from_f64(n),
                })
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(StrOrNumber::default())
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(StrOrNumber::default())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(StrOrNumber::default())
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(StrOrNumber::default())
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// A tool name, which JavaScript's template string prints for a number or a
/// boolean as well.
#[derive(Default)]
struct Name<'a>(Option<Cow<'a, str>>);

impl<'de: 'a, 'a> Deserialize<'de> for Name<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Name<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Name<'a>, E> {
                Ok(Name(Some(Cow::Borrowed(s))))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Name<'a>, E> {
                Ok(Name(Some(Cow::Owned(s.to_owned()))))
            }
            fn visit_bool<E: de::Error>(self, b: bool) -> Result<Name<'a>, E> {
                Ok(Name(Some(Cow::Owned(b.to_string()))))
            }
            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Name<'a>, E> {
                Ok(Name(Some(Cow::Owned(n.to_string()))))
            }
            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Name<'a>, E> {
                Ok(Name(Some(Cow::Owned(n.to_string()))))
            }
            fn visit_f64<E: de::Error>(self, n: f64) -> Result<Name<'a>, E> {
                Ok(Name(Number::from_f64(n).map(|n| Cow::Owned(n.to_string()))))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Name<'a>, E> {
                Ok(Name(None))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Name<'a>, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Name(None))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Name<'a>, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Name(None))
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// One entry of a message's `content` array.
#[derive(Default)]
pub(super) struct Block<'a> {
    pub kind: Option<Cow<'a, str>>,
    pub text: Option<Cow<'a, str>>,
    pub name: Option<Cow<'a, str>>,
}

#[derive(Deserialize)]
#[serde(field_identifier)]
enum BlockKey {
    #[serde(rename = "type")]
    Kind,
    #[serde(rename = "text")]
    Text,
    #[serde(rename = "name")]
    Name,
    #[serde(other)]
    Other,
}

impl<'de: 'a, 'a> Deserialize<'de> for Block<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Block<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            ignore_scalars!();
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Block<'a>, A::Error> {
                let mut block = Block::default();
                while let Some(key) = map.next_key::<BlockKey>()? {
                    match key {
                        BlockKey::Kind => block.kind = map.next_value::<Str>()?.0,
                        BlockKey::Text => block.text = map.next_value::<Str>()?.0,
                        BlockKey::Name => block.name = map.next_value::<Name>()?.0,
                        BlockKey::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(block)
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// A message's `content`: a string, or an array of blocks.
#[derive(Default)]
pub(super) enum Content<'a> {
    #[default]
    None,
    Text(Cow<'a, str>),
    Blocks(Vec<Block<'a>>),
}

impl<'de: 'a, 'a> Deserialize<'de> for Content<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Content<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            fn visit_borrowed_str<E: de::Error>(self, s: &'de str) -> Result<Content<'a>, E> {
                Ok(Content::Text(Cow::Borrowed(s)))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<Content<'a>, E> {
                Ok(Content::Text(Cow::Owned(s.to_owned())))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Content<'a>, A::Error> {
                let mut blocks = Vec::new();
                while let Some(block) = seq.next_element::<Block>()? {
                    blocks.push(block);
                }
                Ok(Content::Blocks(blocks))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Content<'a>, E> {
                Ok(Content::None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Content<'a>, E> {
                Ok(Content::None)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Content<'a>, E> {
                Ok(Content::None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Content<'a>, E> {
                Ok(Content::None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Content<'a>, E> {
                Ok(Content::None)
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Content<'a>, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Content::None)
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// The `message` of a user or assistant line.
#[derive(Default)]
pub(super) struct Message<'a> {
    pub role: Option<Cow<'a, str>>,
    pub content: Content<'a>,
}

#[derive(Deserialize)]
#[serde(field_identifier)]
enum MessageKey {
    #[serde(rename = "role")]
    Role,
    #[serde(rename = "content")]
    Content,
    #[serde(other)]
    Other,
}

impl<'de: 'a, 'a> Deserialize<'de> for Message<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Message<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            ignore_scalars!();
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Message<'a>, A::Error> {
                let mut message = Message::default();
                while let Some(key) = map.next_key::<MessageKey>()? {
                    match key {
                        MessageKey::Role => message.role = map.next_value::<Str>()?.0,
                        MessageKey::Content => message.content = map.next_value()?,
                        MessageKey::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(message)
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}

/// The fields of a line any parser reads.
#[derive(Default)]
pub(super) struct Line<'a> {
    pub kind: Option<Cow<'a, str>>,
    pub session_id: Option<Cow<'a, str>>,
    /// A string `timestamp` (transcripts).
    pub timestamp: Option<Cow<'a, str>>,
    /// A numeric `timestamp` (history).
    pub timestamp_number: Option<Number>,
    pub custom_title: Option<Cow<'a, str>>,
    pub last_prompt: Option<Cow<'a, str>>,
    pub cwd: Option<Cow<'a, str>>,
    pub git_branch: Option<Cow<'a, str>>,
    pub display: Option<Cow<'a, str>>,
    pub project: Option<Cow<'a, str>>,
    pub is_sidechain: bool,
    pub is_meta: bool,
    pub is_compact_summary: bool,
    pub message: Message<'a>,
}

#[derive(Deserialize)]
#[serde(field_identifier)]
enum LineKey {
    #[serde(rename = "type")]
    Kind,
    #[serde(rename = "sessionId")]
    SessionId,
    #[serde(rename = "timestamp")]
    Timestamp,
    #[serde(rename = "customTitle")]
    CustomTitle,
    #[serde(rename = "lastPrompt")]
    LastPrompt,
    #[serde(rename = "cwd")]
    Cwd,
    #[serde(rename = "gitBranch")]
    GitBranch,
    #[serde(rename = "display")]
    Display,
    #[serde(rename = "project")]
    Project,
    #[serde(rename = "isSidechain")]
    IsSidechain,
    #[serde(rename = "isMeta")]
    IsMeta,
    #[serde(rename = "isCompactSummary")]
    IsCompactSummary,
    #[serde(rename = "message")]
    Message,
    #[serde(other)]
    Other,
}

impl<'de: 'a, 'a> Deserialize<'de> for Line<'a> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for V<'a> {
            type Value = Line<'a>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("anything")
            }
            ignore_scalars!();
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Line<'a>, A::Error> {
                let mut line = Line::default();
                while let Some(key) = map.next_key::<LineKey>()? {
                    match key {
                        LineKey::Kind => line.kind = map.next_value::<Str>()?.0,
                        LineKey::SessionId => line.session_id = map.next_value::<Str>()?.0,
                        LineKey::Timestamp => {
                            let value = map.next_value::<StrOrNumber>()?;
                            line.timestamp = value.text;
                            line.timestamp_number = value.number;
                        }
                        LineKey::CustomTitle => line.custom_title = map.next_value::<Str>()?.0,
                        LineKey::LastPrompt => line.last_prompt = map.next_value::<Str>()?.0,
                        LineKey::Cwd => line.cwd = map.next_value::<Str>()?.0,
                        LineKey::GitBranch => line.git_branch = map.next_value::<Str>()?.0,
                        LineKey::Display => line.display = map.next_value::<Str>()?.0,
                        LineKey::Project => line.project = map.next_value::<Str>()?.0,
                        LineKey::IsSidechain => line.is_sidechain = map.next_value::<Truthy>()?.0,
                        LineKey::IsMeta => line.is_meta = map.next_value::<Truthy>()?.0,
                        LineKey::IsCompactSummary => {
                            line.is_compact_summary = map.next_value::<Truthy>()?.0;
                        }
                        LineKey::Message => line.message = map.next_value()?,
                        LineKey::Other => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(line)
            }
        }
        d.deserialize_any(V(std::marker::PhantomData))
    }
}
