use std::{fmt, ops::Not, str::FromStr};

use beef::Cow;
use bevy_ecs::{entity::Entity, event::EntityEvent, message::Message};

use crate::parse;

/// The name of a command, cvar, alias or action.
pub type CName = Cow<'static, str>;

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
pub struct CmdName<'a> {
    pub trigger: Option<Trigger>,
    pub name: Cow<'a, str>,
}

impl CmdName<'_> {
    pub fn into_owned(self) -> CmdName<'static> {
        let CmdName { trigger, name } = self;

        CmdName { name: name.into_owned().into(), trigger }
    }
}

impl FromStr for CmdName<'static> {
    type Err = nom::Err<nom::error::Error<String>>;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match parse::command_name(s) {
            Ok((rest, val)) if rest.chars().all(|c| c.is_ascii_whitespace()) => {
                Ok(val.into_owned())
            }
            Ok((rest, _)) => Err(nom::Err::Failure(nom::error::Error::new(
                rest.to_owned(),
                nom::error::ErrorKind::Verify,
            ))),
            Err(e) => Err(e.to_owned()),
        }
    }
}

impl From<&'static str> for CmdName<'static> {
    fn from(s: &'static str) -> Self {
        Self { trigger: None, name: s.into() }
    }
}

impl From<String> for CmdName<'static> {
    fn from(s: String) -> Self {
        Self { trigger: None, name: s.into() }
    }
}

impl fmt::Display for CmdName<'_> {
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
    pub cmd: Cmd<'static>,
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
    pub cmd: Cmd<'static>,
}

impl RunCmd {
    pub fn new(entity: Entity, cmd: impl Into<Cmd<'static>>) -> Self {
        Self { entity, cmd: cmd.into() }
    }

    /// Parses `s` as a sequence of commands (separated by `;` or newlines), each targeting
    /// `entity`.
    pub fn parse_many(
        entity: Entity,
        s: &str,
    ) -> Result<Vec<Self>, nom::Err<nom::error::Error<&str>>> {
        Ok(Cmd::parse_many(s)?.into_iter().map(|cmd| Self::new(entity, cmd.into_owned())).collect())
    }
}

/// A command invocation: a name and its arguments.
///
/// Trigger a [`RunCmd`] to queue one for execution.
#[derive(PartialEq, Eq, Clone, Debug)]
pub struct Cmd<'a>(pub CmdName<'a>, pub Box<[String]>);

impl<'a> Cmd<'a> {
    pub fn into_owned(self) -> Cmd<'static> {
        let Cmd(name, args) = self;
        Cmd(name.into_owned(), args)
    }

    pub fn parse(s: &'a str) -> Result<Self, <Cmd<'static> as FromStr>::Err> {
        match parse::command(s) {
            Ok((rest, val)) if rest.chars().all(|c| c.is_ascii_whitespace()) => Ok(val),
            Ok((rest, _)) => Err(nom::Err::Failure(nom::error::Error::new(
                rest.to_owned(),
                nom::error::ErrorKind::Verify,
            ))),
            Err(e) => Err(e.to_owned()),
        }
    }

    pub fn parse_many(s: &'a str) -> Result<Vec<Self>, nom::Err<nom::error::Error<&'a str>>> {
        parse::commands(s).map(|(_, cmds)| cmds)
    }

    pub fn invert(self) -> Option<Self> {
        self.0.trigger.map(|t| Cmd(CmdName { trigger: Some(!t), name: self.0.name }, self.1))
    }
}

impl fmt::Display for Cmd<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;

        for arg in self.1.iter() {
            // TODO: This doesn't work if the value is a string that requires quotes - use
            // `lexpr::Value`?
            write!(f, " {arg:?}")?;
        }

        Ok(())
    }
}

impl FromStr for Cmd<'static> {
    type Err = nom::Err<nom::error::Error<String>>;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Cmd::parse(s).map(Cmd::into_owned)
    }
}

impl From<&'static str> for Cmd<'static> {
    fn from(s: &'static str) -> Self {
        Self(s.into(), Default::default())
    }
}

impl From<String> for Cmd<'static> {
    fn from(s: String) -> Self {
        Self(s.into(), Default::default())
    }
}
