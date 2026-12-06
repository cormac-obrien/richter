use std::{borrow::Cow, fmt, ops::Deref, ops::Not, str::FromStr};

use bevy_ecs::{entity::Entity, event::EntityEvent, message::Message};
use internment::ArcIntern;

use crate::parse;

/// An interned string: the name of a command, cvar, alias or action, a cvar value or a command
/// argument.
///
/// Cloning is cheap (a reference count increment), and equality and hashing compare pointers.
/// Ordering compares contents.
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CName(ArcIntern<str>);

impl CName {
    pub fn new(s: &str) -> Self {
        Self(ArcIntern::from(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Deref for CName {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for CName {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for CName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for CName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl PartialEq<str> for CName {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for CName {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl From<&str> for CName {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<&String> for CName {
    fn from(s: &String) -> Self {
        Self::new(s)
    }
}

impl From<String> for CName {
    fn from(s: String) -> Self {
        Self(ArcIntern::from(s))
    }
}

impl From<Box<str>> for CName {
    fn from(s: Box<str>) -> Self {
        Self(ArcIntern::from(s))
    }
}

impl From<Cow<'_, str>> for CName {
    fn from(s: Cow<'_, str>) -> Self {
        Self(ArcIntern::from(s))
    }
}

impl From<&Cow<'_, str>> for CName {
    fn from(s: &Cow<'_, str>) -> Self {
        Self::new(s)
    }
}

impl From<beef::Cow<'_, str>> for CName {
    fn from(s: beef::Cow<'_, str>) -> Self {
        Self::new(&s)
    }
}

impl From<&CName> for CName {
    fn from(s: &CName) -> Self {
        s.clone()
    }
}

impl<'a> From<&'a CName> for Cow<'a, str> {
    fn from(s: &'a CName) -> Self {
        Cow::Borrowed(s.as_str())
    }
}

/// Free text that isn't compared, such as help text and command output.
pub type Text = beef::Cow<'static, str>;

/// Something that can be used to look up a name in a [`Registry`](crate::Registry).
///
/// Names that are already [`CName`]s are used as-is. Other strings are interned first.
pub trait AsCName {
    fn as_cname(&self) -> Cow<'_, CName>;
}

impl AsCName for CName {
    fn as_cname(&self) -> Cow<'_, CName> {
        Cow::Borrowed(self)
    }
}

impl AsCName for str {
    fn as_cname(&self) -> Cow<'_, CName> {
        Cow::Owned(CName::new(self))
    }
}

impl AsCName for String {
    fn as_cname(&self) -> Cow<'_, CName> {
        Cow::Owned(CName::new(self))
    }
}

impl AsCName for Cow<'_, str> {
    fn as_cname(&self) -> Cow<'_, CName> {
        Cow::Owned(CName::new(self))
    }
}

impl<T: AsCName + ?Sized> AsCName for &T {
    fn as_cname(&self) -> Cow<'_, CName> {
        (**self).as_cname()
    }
}

/// Whether to trigger an action on pressing or releasing a key
#[derive(Default, Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Trigger {
    /// Positive edge: trigger on press
    #[default]
    Positive,
    /// Negative edge: trigger on release
    Negative,
}

impl Not for Trigger {
    type Output = Self;

    fn not(self) -> Self::Output {
        match self {
            Self::Positive => Self::Negative,
            Self::Negative => Self::Positive,
        }
    }
}

impl fmt::Display for Trigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trigger::Positive => write!(f, "+"),
            Trigger::Negative => write!(f, "-"),
        }
    }
}

/// A command name, optionally prefixed with `+` or `-` to invoke an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdName {
    pub trigger: Option<Trigger>,
    pub name: CName,
}

impl FromStr for CmdName {
    type Err = nom::Err<nom::error::Error<String>>;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match parse::command_name(s) {
            Ok((rest, val)) if rest.chars().all(|c| c.is_ascii_whitespace()) => Ok(val),
            Ok((rest, _)) => Err(nom::Err::Failure(nom::error::Error::new(
                rest.to_owned(),
                nom::error::ErrorKind::Verify,
            ))),
            Err(e) => Err(e.to_owned()),
        }
    }
}

impl From<&str> for CmdName {
    fn from(s: &str) -> Self {
        Self { trigger: None, name: s.into() }
    }
}

impl From<String> for CmdName {
    fn from(s: String) -> Self {
        Self { trigger: None, name: s.into() }
    }
}

impl From<CName> for CmdName {
    fn from(name: CName) -> Self {
        Self { trigger: None, name }
    }
}

impl fmt::Display for CmdName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(trigger) = &self.trigger {
            write!(f, "{}{}", trigger, self.name)
        } else {
            write!(f, "{}", self.name)
        }
    }
}

/// A command that didn't match anything in the caller's [`Registry`](crate::Registry).
///
/// This message is opt-in: if `Messages<UnhandledCmd>` is registered (with
/// `app.add_message::<UnhandledCmd>()`), unknown commands are forwarded here and no output is
/// produced for them. Otherwise, an "Unrecognized command" [`CommandOutput`](crate::CommandOutput)
/// is emitted instead.
// TODO: Make this an `EntityEvent`.
#[derive(Message, PartialEq, Eq, Clone, Debug)]
pub struct UnhandledCmd {
    /// The entity whose [`PendingCommands`](crate::PendingCommands) the command was queued on.
    pub caller: Entity,
    pub cmd: Cmd,
}

/// Queues a command for execution by the [`PendingCommands`](crate::PendingCommands) on
/// `entity`.
///
/// The command is run using the [`Registry`](crate::Registry) on `entity`, or on its nearest
/// [`ChildOf`](bevy_ecs::hierarchy::ChildOf) ancestor with one. Triggering this on an entity
/// without [`PendingCommands`](crate::PendingCommands) logs a warning.
#[derive(EntityEvent, PartialEq, Eq, Clone, Debug)]
pub struct RunCmd {
    /// The caller, i.e. the entity whose [`PendingCommands`](crate::PendingCommands) will run the
    /// command.
    pub entity: Entity,
    pub cmd: Cmd,
}

impl RunCmd {
    pub fn new(entity: Entity, cmd: impl Into<Cmd>) -> Self {
        Self { entity, cmd: cmd.into() }
    }

    /// Parses `s` as a sequence of commands (separated by `;` or newlines), each targeting
    /// `entity`.
    pub fn parse_many(
        entity: Entity,
        s: &str,
    ) -> Result<Vec<Self>, nom::Err<nom::error::Error<&str>>> {
        Ok(Cmd::parse_many(s)?.into_iter().map(|cmd| Self::new(entity, cmd)).collect())
    }
}

/// A command invocation: a name and its arguments.
///
/// Trigger a [`RunCmd`] to queue one for execution.
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct Cmd(pub CmdName, pub Box<[CName]>);

impl Cmd {
    pub fn parse(s: &str) -> Result<Self, <Cmd as FromStr>::Err> {
        match parse::command(s) {
            Ok((rest, val)) if rest.chars().all(|c| c.is_ascii_whitespace()) => Ok(val),
            Ok((rest, _)) => Err(nom::Err::Failure(nom::error::Error::new(
                rest.to_owned(),
                nom::error::ErrorKind::Verify,
            ))),
            Err(e) => Err(e.to_owned()),
        }
    }

    pub fn parse_many(s: &str) -> Result<Vec<Self>, nom::Err<nom::error::Error<&str>>> {
        parse::commands(s).map(|(_, cmds)| cmds)
    }

    pub fn invert(self) -> Option<Self> {
        self.0.trigger.map(|t| Cmd(CmdName { trigger: Some(!t), name: self.0.name }, self.1))
    }
}

impl fmt::Display for Cmd {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;

        for arg in self.1.iter() {
            // Quoted arguments can't contain quotes, so there's no escaping to do.
            write!(f, " \"{arg}\"")?;
        }

        Ok(())
    }
}

impl FromStr for Cmd {
    type Err = nom::Err<nom::error::Error<String>>;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Cmd::parse(s)
    }
}

impl From<&str> for Cmd {
    fn from(s: &str) -> Self {
        Self(s.into(), Default::default())
    }
}

impl From<CName> for Cmd {
    fn from(s: CName) -> Self {
        Self(s.into(), Default::default())
    }
}

impl From<String> for Cmd {
    fn from(s: String) -> Self {
        Self(s.into(), Default::default())
    }
}
