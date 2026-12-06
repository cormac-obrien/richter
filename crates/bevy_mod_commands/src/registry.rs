use std::{borrow::Cow, collections::BTreeSet};

use bevy_ecs::{
    component::Component,
    entity::Entity,
    system::{In, SystemId},
};
use hashbrown::{HashMap, hash_map::Entry};
use serde::{
    Deserializer,
    de::{
        Error, Unexpected, Visitor,
        value::{MapDeserializer, StrDeserializer},
    },
    forward_to_deserialize_any,
};

use crate::{
    AsCName, CName, Cmd, ConsoleError, Cvar, CvarValue, ErasedBuiltinSystemReturn, ExecResult,
    Text, Trigger, de::CvarValueDeserializer,
};

// TODO: Use `On` so this acts like a regular observer, with the only difference being that
// it can optionally hold up execution of further commands. This is useful for commands like `wait`.
// This would also make the
/// A registered command. The entity is the caller (the entity whose
/// [`PendingCommands`](crate::PendingCommands) queued the command).
pub(crate) type BuiltinSystem = SystemId<In<(Entity, Box<[CName]>)>, ErasedBuiltinSystemReturn>;
/// A registered action handler. The entity is the caller.
pub(crate) type ActionSystem = SystemId<In<(Entity, (Trigger, Box<[CName]>))>, ()>;
/// A cvar change handler. The entity is the one holding the [`Registry`] whose cvar changed.
pub(crate) type OnSetCvarSystem = SystemId<In<(Entity, CvarValue)>>;
/// Runs commands that the registry doesn't know. The entity is the caller.
pub(crate) type UnhandledSystem = SystemId<In<(Entity, Cmd)>, ExecResult>;

// TODO: Add more-complex scripting language
#[derive(Clone, Debug)]
pub enum CmdKind {
    Builtin(BuiltinSystem),
    Action {
        system: Option<ActionSystem>,
        state: Trigger,
        // TODO: Mark when the last state update was, so we know how long a key has been pressed
    },
    // TODO: Allow `Alias` to invoke an arbitrary sequence of commands
    Alias(CName),
    Cvar {
        cvar: Cvar,
        on_set: Option<OnSetCvarSystem>,
    },
}

#[derive(Clone, Debug)]
pub struct CommandImpl {
    pub kind: CmdKind,
    pub help: Text,
}

pub struct AliasInfo<'a> {
    pub name: &'a CName,
    pub target: &'a CName,
    pub help: &'a str,
}

/// `SystemId` doesn't implement `Eq` for non-`Eq` types even though it should
#[derive(Copy, Clone, PartialEq, Hash)]
pub(crate) struct EqHack<T>(pub(crate) T);

impl<T> Eq for EqHack<T> where T: PartialEq {}

/// Stores registered commands, cvars, aliases and actions.
///
/// This is a component: commands queued with [`RunCmd`](crate::RunCmd) run against the registry on
/// the caller, or on the caller's nearest [`ChildOf`](bevy_ecs::hierarchy::ChildOf) ancestor
/// with one. Register commands on it using [`RegisterCmdExt`](crate::RegisterCmdExt).
#[derive(Component, Default, Clone)]
pub struct Registry {
    // We store a history so that we can remove functions and see the previously-defined ones
    // TODO: Implement a compression pass (e.g. after a removal)
    commands: HashMap<CName, (CommandImpl, Vec<CommandImpl>)>,
    pub(crate) changed_cvars: HashMap<EqHack<OnSetCvarSystem>, CvarValue>,
    /// See [`Registry::cvar_generation`].
    cvar_generation: u64,
    names: BTreeSet<CName>,
    /// See [`RegisterCmdExt::on_unhandled`](crate::RegisterCmdExt::on_unhandled).
    pub(crate) on_unhandled: Option<UnhandledSystem>,
}

impl Registry {
    pub fn new() -> Registry {
        Self::default()
    }

    /// A number that changes whenever the value of any cvar might have, e.g. to tell whether a
    /// value read from the cvars is still current (see [`CvarCache`](crate::CvarCache)).
    pub fn cvar_generation(&self) -> u64 {
        self.cvar_generation
    }

    pub(crate) fn mark_cvars_changed(&mut self) {
        self.cvar_generation += 1;
    }

    pub fn alias<S, C>(&mut self, name: S, command: C)
    where
        S: Into<CName>,
        C: Into<CName>,
    {
        self.insert(
            name.into(),
            CommandImpl {
                kind: CmdKind::Alias(command.into()),
                // TODO: Implement help text for aliases?
                help: "".into(),
            },
        );
    }

    pub fn aliases(&self) -> impl Iterator<Item = AliasInfo<'_>> + '_ {
        self.all_names().filter_map(move |name| {
            let cmd = self.get(name).expect("Name in `names` but not in map");

            match &cmd.kind {
                CmdKind::Alias(target) => Some(AliasInfo { name, target, help: &cmd.help }),
                _ => None,
            }
        })
    }

    pub(crate) fn cvar<S, C, H>(
        &mut self,
        name: S,
        cvar: C,
        on_set: Option<OnSetCvarSystem>,
        help: H,
    ) where
        S: Into<CName>,
        C: Into<Cvar>,
        H: Into<Text>,
    {
        let cvar = cvar.into();
        if let Some(sys) = on_set {
            self.changed_cvars.insert(EqHack(sys), cvar.default.clone());
        }
        self.insert(
            name.into(),
            CommandImpl { kind: CmdKind::Cvar { cvar, on_set }, help: help.into() },
        );
    }

    pub(crate) fn insert<N: Into<CName>>(&mut self, name: N, value: CommandImpl) {
        let name = name.into();
        // A new entry can add, replace or hide a cvar.
        self.mark_cvars_changed();

        match self.commands.entry(name.clone()) {
            Entry::Occupied(mut commands) => commands.get_mut().1.push(value),
            Entry::Vacant(entry) => {
                entry.insert((value, vec![]));
            }
        }

        self.names.insert(name);
    }

    /// Registers a new command with the given name.
    ///
    /// Returns an error if a command with the specified name already exists.
    pub(crate) fn command<N, H>(&mut self, name: N, cmd: BuiltinSystem, help: H)
    where
        N: Into<CName>,
        H: Into<Text>,
    {
        self.insert(name.into(), CommandImpl { kind: CmdKind::Builtin(cmd), help: help.into() });
    }

    /// Removes the command with the given name.
    ///
    /// Returns an error if there was no command with that name.
    // TODO: If we remove a builtin we should also remove the corresponding system from the world
    pub fn remove<S>(&mut self, name: S) -> Result<(), ConsoleError>
    where
        S: AsCName,
    {
        let name = name.as_cname();
        self.mark_cvars_changed();
        // TODO: Use `HashMap::extract_if` when stabilised
        match self.commands.get_mut(&*name) {
            Some((_, overlays)) => {
                if overlays.pop().is_none() {
                    self.commands.remove(&*name);
                }

                Ok(())
            }
            None => Err(ConsoleError::NoSuchCommand { cmd: name.into_owned() }),
        }
    }

    /// Inserts a cvar with the default value `value` and the description `help`, like
    /// [`Registry::insert_cvar`]. Should only be used if the cvar does not already exist,
    /// otherwise it'll overwrite the previous cvar.
    // TODO: We can probably have a `set_or_insert_cvar` to avoid the invariant.
    pub fn insert_cvar<N, V, H>(&mut self, name: N, value: V, help: H)
    where
        N: Into<CName>,
        V: Into<CvarValue>,
        H: Into<Text>,
    {
        self.cvar(name, Cvar::new(value), None, help);
    }

    /// Removes the alias with the given name.
    ///
    /// Returns an error if there was no command with that name.
    pub fn remove_alias<S>(&mut self, name: S) -> Result<(), ConsoleError>
    where
        S: AsCName,
    {
        let name = name.as_cname();
        // TODO: Use `HashMap::extract_if` when stabilised
        match self.commands.get_mut(&*name) {
            Some((cmd, overlays)) => {
                let CommandImpl { kind: CmdKind::Alias(_), .. } = overlays.last().unwrap_or(cmd)
                else {
                    return Err(ConsoleError::NoSuchAlias { name: name.into_owned() });
                };
                if overlays.pop().is_none() {
                    self.commands.remove(&*name);
                }

                Ok(())
            }
            None => Err(ConsoleError::NoSuchAlias { name: name.into_owned() }),
        }
    }

    /// Get a command.
    ///
    /// Returns an error if no command with the specified name exists.
    pub fn get<S>(&self, name: S) -> Option<&CommandImpl>
    where
        S: AsCName,
    {
        self.commands.get(&*name.as_cname()).map(|(first, rest)| rest.last().unwrap_or(first))
    }

    /// Get a command.
    ///
    /// Returns an error if no command with the specified name exists.
    pub fn get_mut<S>(&mut self, name: S) -> Option<&mut CommandImpl>
    where
        S: AsCName,
    {
        // The caller can change a cvar through this.
        self.mark_cvars_changed();
        self.get_mut_untracked(name)
    }

    /// [`Registry::get_mut`] for callers which call [`Registry::mark_cvars_changed`] themselves if
    /// they change a cvar.
    pub(crate) fn get_mut_untracked<S>(&mut self, name: S) -> Option<&mut CommandImpl>
    where
        S: AsCName,
    {
        self.commands
            .get_mut(&*name.as_cname())
            .map(|(first, rest)| rest.last_mut().unwrap_or(first))
    }

    pub fn contains<S>(&self, name: S) -> bool
    where
        S: AsCName,
    {
        self.commands.contains_key(&*name.as_cname())
    }

    pub fn get_cvar<S: AsCName>(&self, name: S) -> Option<&Cvar> {
        self.get(name).and_then(|info| match &info.kind {
            CmdKind::Cvar { cvar, .. } => Some(cvar),
            _ => None,
        })
    }

    pub(crate) fn get_cvar_mut<S: AsCName>(
        &mut self,
        name: S,
    ) -> Option<(&mut Cvar, Option<OnSetCvarSystem>)> {
        self.get_mut_untracked(name).and_then(|info| match &mut info.kind {
            CmdKind::Cvar { cvar, on_set } => Some((cvar, *on_set)),
            _ => None,
        })
    }

    pub fn is_pressed<S: AsCName>(&self, name: S) -> bool {
        self.get(name).and_then(|info| match &info.kind {
            CmdKind::Action { state, .. } => Some(*state),
            _ => None,
        }) == Some(Trigger::Positive)
    }

    pub fn reset_cvar<N>(&mut self, name: N) -> Result<CvarValue, ConsoleError>
    where
        N: AsCName,
    {
        let name = name.as_cname();
        let (cvar, on_set) = self
            .get_cvar_mut(&*name)
            .ok_or_else(|| ConsoleError::NoSuchCvar { name: name.clone().into_owned() })?;

        // Computed cvars have no value of their own to reset.
        if let Some(accessors) = cvar.accessors {
            return (accessors.get)(self);
        }

        let to_insert = if let Some(sys) = on_set {
            if cvar.value.is_some() { Some((EqHack(sys), cvar.default.clone())) } else { None }
        } else {
            None
        };

        let changed = cvar.value.as_ref().is_some_and(|value| *value != cvar.default);
        let out = Ok(cvar.value.take().unwrap_or(cvar.default.clone()));

        if changed {
            self.mark_cvars_changed();
        }

        if let Some((sys, val)) = to_insert {
            self.changed_cvars.insert(sys, val);
        }

        out
    }

    /// Resets every cvar to its default value.
    pub fn reset_all(&mut self) {
        let all_cvars = self.cvar_names().cloned().collect::<Vec<_>>();
        for name in all_cvars {
            self.reset_cvar(name).expect("Name came from `cvar_names`");
        }
    }

    /// The help text for `name`, formatted as `name: help`, or `None` if there is no such
    /// command, cvar, alias or action.
    pub fn help_text(&self, name: impl AsCName) -> Option<String> {
        let name = name.as_cname();
        self.get(&*name).map(|CommandImpl { help, .. }| format!("{name}: {help}"))
    }

    pub fn set_cvar_raw<N>(&mut self, name: N, value: CvarValue) -> Result<CvarValue, ConsoleError>
    where
        N: AsCName,
    {
        let name = name.as_cname();
        let (cvar, on_set) = self
            .get_cvar_mut(&*name)
            .ok_or_else(|| ConsoleError::NoSuchCvar { name: name.clone().into_owned() })?;

        if let Some(accessors) = cvar.accessors {
            let old = (accessors.get)(self)?;
            (accessors.set)(self, value)?;
            return Ok(old);
        }

        let changed = cvar.value() != &value;
        let to_insert = on_set.filter(|_| changed).map(|sys| (EqHack(sys), value.clone()));

        let out = Ok(cvar.value.replace(value).unwrap_or(cvar.default.clone()));

        if changed {
            self.mark_cvars_changed();
        }

        if let Some((sys, val)) = to_insert {
            self.changed_cvars.insert(sys, val);
        }

        out
    }

    pub fn set_cvar<N, V>(&mut self, name: N, value: V) -> Result<CvarValue, ConsoleError>
    where
        N: AsCName,
        V: Into<CvarValue>,
    {
        self.set_cvar_raw(name, value.into())
    }

    /// Deserialize a single value from cvars
    pub fn read_cvar<'a, V: serde::Deserialize<'a>>(
        &'a self,
        name: impl AsCName,
    ) -> Result<V, ConsoleError> {
        let name = name.as_cname();
        let value = self.cvar_value_cow(&name)?;
        let failed = |value: CvarValue| ConsoleError::CvarParseFailed {
            name: name.clone().into_owned(),
            value,
        };
        match value {
            Cow::Borrowed(value) => V::deserialize(CvarValueDeserializer::new(value.as_str()))
                .map_err(|_| failed(value.clone())),
            // Computed values are temporaries, so they can't be borrowed from.
            Cow::Owned(value) => {
                V::deserialize(CvarValueDeserializer::new(value.as_str().to_owned()))
                    .map_err(|_| failed(value))
            }
        }
    }

    /// The value of the cvar `name`, computing it if it is a computed cvar (see
    /// [`Cvar::computed`]).
    pub fn cvar_value(&self, name: impl AsCName) -> Result<CvarValue, ConsoleError> {
        self.cvar_value_cow(&name.as_cname()).map(Cow::into_owned)
    }

    /// The value of the cvar `name`, borrowed unless it is computed.
    fn cvar_value_cow(&self, name: &CName) -> Result<Cow<'_, CvarValue>, ConsoleError> {
        let cvar =
            self.get_cvar(name).ok_or_else(|| ConsoleError::NoSuchCvar { name: name.clone() })?;
        match cvar.accessors {
            Some(accessors) => (accessors.get)(self).map(Cow::Owned),
            None => Ok(Cow::Borrowed(cvar.value())),
        }
    }

    /// Deserialize a struct or similar from cvars, where each field is read from the cvar with
    /// the same name.
    pub fn read_cvars<'a, V: serde::Deserialize<'a>>(&'a self) -> Result<V, ConsoleError> {
        struct CvarDeserializer<'a> {
            inner: &'a Registry,
        }

        impl<'de> Deserializer<'de> for CvarDeserializer<'de> {
            type Error = ConsoleError;

            fn deserialize_struct<V>(
                self,
                _name: &'static str,
                fields: &'static [&'static str],
                visitor: V,
            ) -> Result<V::Value, Self::Error>
            where
                V: Visitor<'de>,
            {
                // Missing cvars are left out, so that they are reported as missing fields.
                let mut cvars = Vec::with_capacity(fields.len());
                for &name in fields {
                    let value = match self.inner.cvar_value_cow(&CName::new(name)) {
                        Ok(Cow::Borrowed(value)) => Cow::Borrowed(value.as_str()),
                        Ok(Cow::Owned(value)) => Cow::Owned(value.as_str().to_owned()),
                        Err(ConsoleError::NoSuchCvar { .. }) => continue,
                        Err(e) => return Err(e),
                    };
                    cvars.push((
                        StrDeserializer::<ConsoleError>::new(name),
                        CvarValueDeserializer::named(name, value),
                    ));
                }

                visitor.visit_map(MapDeserializer::new(cvars.into_iter()))
            }

            fn deserialize_any<V>(self, _: V) -> Result<V::Value, Self::Error>
            where
                V: Visitor<'de>,
            {
                Err(ConsoleError::invalid_type(Unexpected::Other("cvars"), &"struct"))
            }

            forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes
                byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct map enum
                identifier ignored_any
            }
        }

        V::deserialize(CvarDeserializer { inner: self })
    }

    pub fn cmd_names(&self) -> impl Iterator<Item = &CName> + Clone + '_ {
        self.all_names().filter_map(move |name| {
            self.get(name).and_then(|CommandImpl { kind, .. }| match kind {
                CmdKind::Builtin(_) => Some(name),
                _ => None,
            })
        })
    }

    pub fn alias_names(&self) -> impl Iterator<Item = &CName> + Clone + '_ {
        self.all_names().filter_map(move |name| {
            self.get(name).and_then(|CommandImpl { kind, .. }| match kind {
                CmdKind::Alias(_) => Some(name),
                _ => None,
            })
        })
    }

    pub fn cvar_names(&self) -> impl Iterator<Item = &CName> + Clone + '_ {
        self.all_names().filter_map(move |name| {
            self.get(name).and_then(|CommandImpl { kind, .. }| match kind {
                CmdKind::Cvar { .. } => Some(name),
                _ => None,
            })
        })
    }

    pub fn all_names(&self) -> impl Iterator<Item = &CName> + Clone + '_ {
        self.names.iter()
    }
}
