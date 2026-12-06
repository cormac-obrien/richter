//! Parsing a map's entity lump, as Quake's `ED_LoadFromFile`/`ED_ParseEdict` do.
//!
//! The lump is bytes in Quake's character set, not UTF-8: map messages can use the alternate
//! (high-bit) characters, so values are kept as bytes.

use std::fmt;

use bevy::math::Vec3;

use crate::common::qc::text::com_parse;

/// The keys and values of one entity in the entity lump, in order.
pub type EntityKeys = Vec<(Vec<u8>, Vec<u8>)>;

/// A syntax error in the entity lump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityLumpError {
    /// Something other than `{` where an entity should start.
    ExpectedBrace { found: Vec<u8> },
    /// The lump ended inside an entity.
    UnexpectedEof,
    /// An entity's closing brace where a value should be.
    MissingValue,
}

impl fmt::Display for EntityLumpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExpectedBrace { found } => {
                write!(f, "found {:?} when expecting {{", String::from_utf8_lossy(found))
            }
            Self::UnexpectedEof => write!(f, "EOF without closing brace"),
            Self::MissingValue => write!(f, "closing brace without data"),
        }
    }
}

impl std::error::Error for EntityLumpError {}

/// Parses every entity in the entity lump `input` with `COM_Parse`'s tokenizing. Keys and values
/// are returned as they are in the lump (without the quotes, and without unescaping `\n`).
///
/// A syntax error fails the whole parse, instead of silently dropping the rest of the map.
pub fn entities(input: &[u8]) -> Result<Vec<EntityKeys>, EntityLumpError> {
    let input = input.strip_suffix(b"\0").unwrap_or(input);

    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(open) = com_parse(input, pos, false) {
        if open.text != b"{" {
            return Err(EntityLumpError::ExpectedBrace { found: open.text });
        }
        pos = open.end;

        let mut keys = EntityKeys::new();
        loop {
            let key = com_parse(input, pos, false).ok_or(EntityLumpError::UnexpectedEof)?;
            if key.text == b"}" {
                pos = key.end;
                break;
            }
            let value = com_parse(input, key.end, false).ok_or(EntityLumpError::UnexpectedEof)?;
            if value.text == b"}" {
                return Err(EntityLumpError::MissingValue);
            }
            pos = value.end;
            keys.push((key.text, value.text));
        }
        out.push(keys);
    }

    Ok(out)
}

pub fn vec3<S>(src: S) -> Vec3
where
    S: AsRef<str>,
{
    let src = src.as_ref();

    let mut components = src.split(" ");

    let x: f32 = components.next().and_then(|c| c.parse().ok()).unwrap_or_default();
    let y: f32 = components.next().and_then(|c| c.parse().ok()).unwrap_or_default();
    let z: f32 = components.next().and_then(|c| c.parse().ok()).unwrap_or_default();

    Vec3::new(x, y, z)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &[u8]) -> Vec<EntityKeys> {
        entities(input).unwrap()
    }

    fn kv(k: &[u8], v: &[u8]) -> (Vec<u8>, Vec<u8>) {
        (k.to_vec(), v.to_vec())
    }

    #[test]
    fn backslashes_and_newlines_in_values() {
        // From `start.bsp`: backslashes must not end the parse (and drop the rest of the map).
        let map = b"{\n\"classname\" \"trigger_onlyregistered\"\n\"message\" \"For registered users only!\\nPlay episode 1\"\n}\n{\n\"classname\" \"trigger_changelevel\"\n}\n\0";
        assert_eq!(
            parse(map),
            [
                vec![
                    kv(b"classname", b"trigger_onlyregistered"),
                    kv(b"message", br"For registered users only!\nPlay episode 1"),
                ],
                vec![kv(b"classname", b"trigger_changelevel")],
            ]
        );

        // Quoted strings can be multiline.
        assert_eq!(parse(b"{ \"a\" \"b\nc\" }"), [vec![kv(b"a", b"b\nc")]]);
    }

    #[test]
    fn high_bit_bytes_are_kept() {
        // Alternate-charset text, as in QBJ3's `start.bsp`. This isn't valid UTF-8.
        assert_eq!(
            parse(b"{ \"message\" \"\xa0\xd0\xe5\\nby\xa0\xd1\" }"),
            [vec![kv(b"message", b"\xa0\xd0\xe5\\nby\xa0\xd1")]]
        );
    }

    #[test]
    fn empty_lump_has_no_entities() {
        assert!(parse(b"").is_empty());
        assert!(parse(b"\0").is_empty());
    }

    #[test]
    fn syntax_error_fails() {
        assert_eq!(
            entities(b"{ \"a\" \"b\" } { \"unterminated"),
            Err(EntityLumpError::UnexpectedEof)
        );
        assert_eq!(entities(b"{ \"a\" }"), Err(EntityLumpError::MissingValue));
        assert_eq!(
            entities(b"\"a\" \"b\""),
            Err(EntityLumpError::ExpectedBrace { found: b"a".to_vec() })
        );
    }
}
