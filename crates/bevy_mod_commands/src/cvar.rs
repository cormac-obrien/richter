use std::fmt;

use serde::Deserialize;

use crate::{CName, ConsoleError, Registry, de::CvarValueDeserializer};

/// The value of a cvar.
///
/// Like in Quake, cvars are stored as strings and parsed when they're read, e.g. with
/// [`CvarValue::read`] or [`Registry::read_cvar`](crate::Registry::read_cvar).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CvarValue(CName);

impl CvarValue {
    pub fn new(value: impl Into<CName>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The interned value.
    pub fn as_cname(&self) -> &CName {
        &self.0
    }

    /// Deserializes this value. See [`CvarValueDeserializer`] for the supported types.
    pub fn read<'a, T: Deserialize<'a>>(&'a self) -> Result<T, ConsoleError> {
        T::deserialize(CvarValueDeserializer::new(self.as_str()))
    }
}

impl fmt::Display for CvarValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl AsRef<str> for CvarValue {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl PartialEq<str> for CvarValue {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for CvarValue {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl From<&str> for CvarValue {
    fn from(value: &str) -> Self {
        Self(value.into())
    }
}

impl From<&std::borrow::Cow<'_, str>> for CvarValue {
    fn from(value: &std::borrow::Cow<'_, str>) -> Self {
        Self(value.into())
    }
}

impl From<std::borrow::Cow<'_, str>> for CvarValue {
    fn from(value: std::borrow::Cow<'_, str>) -> Self {
        Self(value.into())
    }
}

impl From<&String> for CvarValue {
    fn from(value: &String) -> Self {
        Self(value.into())
    }
}

impl From<String> for CvarValue {
    fn from(value: String) -> Self {
        Self(value.into())
    }
}

impl From<CName> for CvarValue {
    fn from(value: CName) -> Self {
        Self(value)
    }
}

impl From<&CName> for CvarValue {
    fn from(value: &CName) -> Self {
        Self(value.clone())
    }
}

impl From<CvarValue> for CName {
    fn from(value: CvarValue) -> Self {
        value.0
    }
}

/// Booleans are stored as `0`/`1`, like in Quake, so that they can also be read as numbers.
impl From<bool> for CvarValue {
    fn from(value: bool) -> Self {
        Self::from(if value { "1" } else { "0" })
    }
}

macro_rules! from_number {
    ($($ty:ty),*) => {
        $(
            impl From<$ty> for CvarValue {
                fn from(value: $ty) -> Self {
                    Self(value.to_string().into())
                }
            }
        )*
    };
}

from_number!(f32, f64, i8, i16, i32, i64, u8, u16, u32, u64);

/// A configuration variable.
#[derive(Debug, Clone, Default)]
pub struct Cvar {
    /// The current value of this variable, or `None` if it has never been set (in which case
    /// [`Cvar::default`](#structfield.default) is used).
    pub value: Option<CvarValue>,

    /// Marks this variable as one that should be persisted.
    ///
    /// This crate doesn't act on the flag itself; consumers can read it to decide which cvars to
    /// save and restore.
    pub archive: bool,

    /// Marks this variable as one whose changes should be propagated.
    ///
    /// This crate doesn't act on the flag itself; consumers can read it to decide which cvar
    /// changes to announce or send elsewhere.
    pub notify: bool,

    /// The default value of this variable
    pub default: CvarValue,

    /// If set, this variable doesn't store a value: it is computed when it's read, and setting it
    /// is handled by [`CvarAccessors::set`] (see [`Cvar::computed`]).
    pub accessors: Option<CvarAccessors>,
}

/// How a computed cvar (see [`Cvar::computed`]) is read and set, e.g. for a cvar that is another
/// cvar in different units.
#[derive(Debug, Clone, Copy)]
pub struct CvarAccessors {
    /// Computes the value, e.g. from other cvars.
    pub get: fn(&Registry) -> Result<CvarValue, ConsoleError>,
    /// Sets the value, e.g. by setting other cvars (with [`Registry::set_cvar_raw`], which runs
    /// their change handlers).
    pub set: fn(&mut Registry, CvarValue) -> Result<(), ConsoleError>,
}

impl From<&str> for Cvar {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl Cvar {
    pub fn new<D: Into<CvarValue>>(default: D) -> Self {
        Self { default: default.into(), ..Default::default() }
    }

    /// A cvar whose value is computed by `accessors` when it's read (with
    /// [`Registry::cvar_value`] and the other ways of reading cvars), and which `accessors` sets.
    /// It has no value or default of its own, and resetting it does nothing: reset the cvars that
    /// it is computed from instead.
    pub fn computed(accessors: CvarAccessors) -> Self {
        Self { accessors: Some(accessors), ..Default::default() }
    }

    /// Set the [`archive`](#structfield.archive) flag.
    pub fn archive(mut self) -> Self {
        self.archive = true;

        self
    }

    /// Set the [`notify`](#structfield.notify) flag.
    pub fn notify(mut self) -> Self {
        self.notify = true;

        self
    }

    /// The stored value of this variable, or its default if it has never been set. Computed cvars
    /// (see [`Cvar::computed`]) don't use this: read them with [`Registry::cvar_value`].
    pub fn value(&self) -> &CvarValue {
        self.value.as_ref().unwrap_or(&self.default)
    }
}
