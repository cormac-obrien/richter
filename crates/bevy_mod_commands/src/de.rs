//! Deserializing cvar values, which are stored as plain strings like in Quake.

use std::{borrow::Cow, str::FromStr};

use serde::de::{self, Error as _, IntoDeserializer, Unexpected, Visitor};

use crate::ConsoleError;

/// Deserializes a single cvar value from its string.
///
/// Numbers, `bool`s (`0`/`1` or `true`/`false`), strings, unit enum variants and options (where
/// the empty string is `None`) are supported. Compound types like sequences and structs are not.
///
/// The value is usually borrowed, but computed cvars (see [`Cvar::computed`](crate::Cvar::computed))
/// have owned values, which can't be deserialized as borrowed strings.
#[derive(Clone, Debug)]
pub struct CvarValueDeserializer<'a> {
    value: Cow<'a, str>,
    /// The name of the cvar, if known, for error messages.
    name: Option<&'a str>,
}

impl<'a> CvarValueDeserializer<'a> {
    pub fn new(value: impl Into<Cow<'a, str>>) -> Self {
        Self { value: value.into(), name: None }
    }

    /// A deserializer whose errors name the cvar `name`.
    pub fn named(name: &'a str, value: impl Into<Cow<'a, str>>) -> Self {
        Self { value: value.into(), name: Some(name) }
    }

    fn visit_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, ConsoleError> {
        match self.value {
            Cow::Borrowed(value) => visitor.visit_borrowed_str(value),
            Cow::Owned(value) => visitor.visit_string(value),
        }
    }

    fn visit_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, ConsoleError> {
        match self.value {
            Cow::Borrowed(value) => visitor.visit_borrowed_bytes(value.as_bytes()),
            Cow::Owned(value) => visitor.visit_byte_buf(value.into_bytes()),
        }
    }

    fn invalid(&self, expected: &'static str) -> ConsoleError {
        match self.name {
            Some(name) => ConsoleError::CvarParseFailed {
                name: name.to_owned().into(),
                value: self.value.clone().into_owned().into(),
            },
            None => ConsoleError::invalid_value(Unexpected::Str(&self.value), &expected),
        }
    }

    fn parse<T: FromStr>(&self, expected: &'static str) -> Result<T, ConsoleError> {
        self.value.trim().parse().map_err(|_| self.invalid(expected))
    }
}

macro_rules! deserialize_int {
    ($($method:ident => $visit:ident: $ty:ty),* $(,)?) => {
        $(
            fn $method<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                if let Ok(value) = self.value.trim().parse::<$ty>() {
                    return visitor.$visit(value);
                }

                // Quake stores every cvar as a float, so accept whole floats such as `1.0`.
                let float: f64 = self.parse(stringify!($ty))?;
                let int = float as $ty;
                if int as f64 == float {
                    visitor.$visit(int)
                } else {
                    Err(self.invalid(stringify!($ty)))
                }
            }
        )*
    };
}

impl<'a> de::Deserializer<'a> for CvarValueDeserializer<'a> {
    type Error = ConsoleError;

    deserialize_int! {
        deserialize_i8 => visit_i8: i8,
        deserialize_i16 => visit_i16: i16,
        deserialize_i32 => visit_i32: i32,
        deserialize_i64 => visit_i64: i64,
        deserialize_i128 => visit_i128: i128,
        deserialize_u8 => visit_u8: u8,
        deserialize_u16 => visit_u16: u16,
        deserialize_u32 => visit_u32: u32,
        deserialize_u64 => visit_u64: u64,
        deserialize_u128 => visit_u128: u128,
    }

    fn deserialize_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let trimmed = self.value.trim();
        if let Ok(int) = trimmed.parse::<i64>() {
            visitor.visit_i64(int)
        } else if let Ok(float) = trimmed.parse::<f64>() {
            visitor.visit_f64(float)
        } else {
            self.visit_str(visitor)
        }
    }

    fn deserialize_bool<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        match self.value.trim() {
            "true" => visitor.visit_bool(true),
            "false" => visitor.visit_bool(false),
            _ => visitor.visit_bool(self.parse::<f64>("bool")? != 0.),
        }
    }

    fn deserialize_f32<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_f32(self.parse("f32")?)
    }

    fn deserialize_f64<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_f64(self.parse("f64")?)
    }

    fn deserialize_char<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        let mut chars = self.value.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => visitor.visit_char(c),
            _ => Err(self.invalid("char")),
        }
    }

    fn deserialize_str<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.visit_str(visitor)
    }

    fn deserialize_string<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.visit_str(visitor)
    }

    fn deserialize_identifier<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.visit_str(visitor)
    }

    fn deserialize_bytes<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.visit_bytes(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.visit_bytes(visitor)
    }

    fn deserialize_option<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.value.is_empty() { visitor.visit_none() } else { visitor.visit_some(self) }
    }

    fn deserialize_unit<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        if self.value.is_empty() { visitor.visit_unit() } else { Err(self.invalid("unit")) }
    }

    fn deserialize_unit_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'a>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        match self.value {
            Cow::Borrowed(value) => {
                visitor.visit_enum(de::value::BorrowedStrDeserializer::new(value))
            }
            Cow::Owned(value) => visitor.visit_enum(de::value::StringDeserializer::new(value)),
        }
    }

    fn deserialize_seq<V: Visitor<'a>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(self.invalid("sequence"))
    }

    fn deserialize_tuple<V: Visitor<'a>>(
        self,
        _len: usize,
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        Err(self.invalid("tuple"))
    }

    fn deserialize_tuple_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        _len: usize,
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        Err(self.invalid("tuple struct"))
    }

    fn deserialize_map<V: Visitor<'a>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(self.invalid("map"))
    }

    fn deserialize_struct<V: Visitor<'a>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        Err(self.invalid("struct"))
    }

    fn deserialize_ignored_any<V: Visitor<'a>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_unit()
    }
}

impl<'a> IntoDeserializer<'a, ConsoleError> for CvarValueDeserializer<'a> {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::CvarValueDeserializer;
    use crate::ConsoleError;

    fn read<'a, T: Deserialize<'a>>(value: &'a str) -> Result<T, ConsoleError> {
        T::deserialize(CvarValueDeserializer::new(value))
    }

    #[test]
    fn numbers() {
        assert_eq!(read::<f32>("1.5").unwrap(), 1.5);
        assert_eq!(read::<f32>(" 2 ").unwrap(), 2.);
        assert_eq!(read::<f32>(".5").unwrap(), 0.5);
        assert_eq!(read::<i32>("-3").unwrap(), -3);
        assert_eq!(read::<u8>("1.0").unwrap(), 1);
        assert!(read::<u8>("1.5").is_err());
        assert!(read::<u8>("300").is_err());
        assert!(read::<u8>("-1").is_err());
        assert!(read::<f32>("abc").is_err());
        assert!(read::<f32>("").is_err());
    }

    #[test]
    fn bools() {
        assert!(read::<bool>("1").unwrap());
        assert!(read::<bool>("0.5").unwrap());
        assert!(!read::<bool>("0").unwrap());
        assert!(read::<bool>("true").unwrap());
        assert!(!read::<bool>("false").unwrap());
        assert!(read::<bool>("yes").is_err());
    }

    #[test]
    fn strings() {
        assert_eq!(read::<&str>("a b").unwrap(), "a b");
        assert_eq!(read::<String>("1").unwrap(), "1");
        assert_eq!(read::<char>("x").unwrap(), 'x');
        assert!(read::<char>("xy").is_err());
    }

    #[test]
    fn options() {
        assert_eq!(read::<Option<f32>>("").unwrap(), None);
        assert_eq!(read::<Option<f32>>("2").unwrap(), Some(2.));
    }

    #[test]
    fn enums() {
        #[derive(Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "lowercase")]
        enum Mode {
            Fast,
            Slow,
        }

        assert_eq!(read::<Mode>("fast").unwrap(), Mode::Fast);
        assert_eq!(read::<Mode>("slow").unwrap(), Mode::Slow);
        assert!(read::<Mode>("medium").is_err());
    }

    #[test]
    fn untyped() {
        #[derive(Deserialize, Debug, PartialEq)]
        #[serde(untagged)]
        enum Any {
            Int(i64),
            Float(f64),
            Str(String),
        }

        assert_eq!(read::<Any>("1").unwrap(), Any::Int(1));
        assert_eq!(read::<Any>("1.5").unwrap(), Any::Float(1.5));
        assert_eq!(read::<Any>("player").unwrap(), Any::Str("player".into()));
    }

    #[test]
    fn compound_types_are_rejected() {
        assert!(read::<Vec<f32>>("1 2").is_err());
        assert!(read::<(f32, f32)>("1 2").is_err());
    }

    #[test]
    fn named_errors() {
        let err = f32::deserialize(CvarValueDeserializer::named("gamma", "bright")).unwrap_err();
        assert!(matches!(
            err,
            ConsoleError::CvarParseFailed { ref name, ref value }
                if name == "gamma" && value.as_str() == "bright"
        ));
    }
}
