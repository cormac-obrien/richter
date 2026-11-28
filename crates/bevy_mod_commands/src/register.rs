use beef::Cow;
use bevy_ecs::{
    entity::Entity,
    system::{In, IntoSystem},
    world::{EntityWorldMut, World},
};
use clap::{FromArgMatches, Parser};
use serde_lexpr::Value;

use crate::{
    CName, Cmd, CmdKind, CommandImpl, Cvar, ErasedBuiltinSystemReturn, ExecResult, IntoWithWorld,
    Registry, Trigger,
};

/// Extension trait for registering commands, actions, aliases and cvars on an entity's
/// [`Registry`], inserting the registry if the entity doesn't have one yet.
///
/// ```ignore
/// world
///     .spawn(PendingCommands::new())
///     .command(|In((caller, MyCmd { .. })): In<(Entity, MyCmd)>| { /* ... */ })
///     .cvar("sensitivity", "3", "Mouse sensitivity");
/// ```
///
/// Command systems take `In<(Entity, Args)>`, where the entity is the caller: the entity whose
/// [`PendingCommands`](crate::PendingCommands) queued the command. Cvar change handlers take
/// `In<(Entity, Value)>`, where the entity is the one holding the registry.
pub trait RegisterCmdExt {
    fn command<A, O, S, M>(&mut self, run: S) -> &mut Self
    where
        A: Parser + 'static,
        S: IntoSystem<In<(Entity, A)>, O, M> + 'static,
        O: IntoWithWorld<ErasedBuiltinSystemReturn> + 'static;

    fn action<N>(&mut self, name: N) -> &mut Self
    where
        N: Into<CName>;

    fn cvar_on_set<N, I, S, C, M>(&mut self, name: N, value: C, on_set: S, usage: I) -> &mut Self
    where
        S: IntoSystem<In<(Entity, Value)>, (), M> + 'static,
        N: Into<CName>,
        C: Into<Cvar>,
        I: Into<CName>;

    fn alias<S, C>(&mut self, name: S, command: C) -> &mut Self
    where
        S: Into<CName>,
        C: Into<CName>;

    fn cvar<N, I, C>(&mut self, name: N, value: C, usage: I) -> &mut Self
    where
        N: Into<CName>,
        C: Into<Cvar>,
        I: Into<CName>;

    /// Runs `run` for commands that the registry doesn't know, instead of writing an
    /// [`UnhandledCmd`](crate::UnhandledCmd). It runs in order with the caller's other commands,
    /// so e.g. a command that it passes on elsewhere is passed on before the next one runs.
    fn on_unhandled<S, M>(&mut self, run: S) -> &mut Self
    where
        S: IntoSystem<In<(Entity, Cmd<'static>)>, ExecResult, M> + 'static;
}

#[expect(clippy::type_complexity, reason = "Factoring out `impl Trait` is too messy")]
fn parse_args<A>(
    mut command: clap::Command,
) -> impl FnMut(In<(Entity, Box<[String]>)>) -> (Entity, Result<A, clap::Error>)
where
    A: FromArgMatches,
{
    move |In((caller, args))| {
        let matches = command.try_get_matches_from_mut(args.iter());
        (caller, matches.and_then(|mut m| A::from_arg_matches_mut(&mut m)))
    }
}

fn registry_mut<'a>(entity: &'a mut EntityWorldMut<'_>) -> bevy_ecs::world::Mut<'a, Registry> {
    if !entity.contains::<Registry>() {
        entity.insert(Registry::default());
    }

    entity.get_mut::<Registry>().expect("Inserted above")
}

impl RegisterCmdExt for EntityWorldMut<'_> {
    fn command<A, O, S, M>(&mut self, run: S) -> &mut Self
    where
        A: Parser + 'static,
        S: IntoSystem<In<(Entity, A)>, O, M> + 'static,
        O: IntoWithWorld<ErasedBuiltinSystemReturn> + 'static,
    {
        let mut command = A::command().no_binary_name(true);
        let command_name = Cow::from(command.get_name().to_owned());
        let usage = command.render_usage();
        let short_about = command.render_help();
        let about = command.render_long_help();
        let sys = self.world_scope(|world| {
            let run_sys = world.register_system(run);
            world.register_system(parse_args::<A>(command).pipe(
                move |In((caller, res)): In<(Entity, Result<A, clap::Error>)>,
                      world: &mut World|
                      -> ErasedBuiltinSystemReturn {
                    match res {
                        Ok(val) => {
                            let out_raw = world
                                .run_system_with(run_sys, (caller, val))
                                .expect("Tried to run unregistered command");

                            out_raw.into_with_world(world)
                        }
                        Err(clap_err) => match clap_err.kind() {
                            clap::error::ErrorKind::DisplayHelp
                            | clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
                                format!("{short_about}").into()
                            }
                            other => format!("{other}\n{usage}").into(),
                        },
                    }
                },
            ))
        });
        registry_mut(self).command(command_name, sys, format!("{about}"));

        self
    }

    fn action<N>(&mut self, name: N) -> &mut Self
    where
        N: Into<CName>,
    {
        registry_mut(self).insert(
            name,
            CommandImpl {
                kind: CmdKind::Action { system: None, state: Trigger::Negative },
                help: Default::default(),
            },
        );

        self
    }

    fn alias<S, C>(&mut self, name: S, command: C) -> &mut Self
    where
        S: Into<CName>,
        C: Into<CName>,
    {
        registry_mut(self).alias(name, command);

        self
    }

    fn cvar<N, I, C>(&mut self, name: N, value: C, usage: I) -> &mut Self
    where
        N: Into<CName>,
        C: Into<Cvar>,
        I: Into<CName>,
    {
        registry_mut(self).cvar(name, value, None, usage);

        self
    }

    fn cvar_on_set<N, I, S, C, M>(&mut self, name: N, value: C, on_set: S, usage: I) -> &mut Self
    where
        S: IntoSystem<In<(Entity, Value)>, (), M> + 'static,
        N: Into<CName>,
        C: Into<Cvar>,
        I: Into<CName>,
    {
        let sys = self.world_scope(|world| world.register_system(on_set));
        registry_mut(self).cvar(name, value, Some(sys), usage);

        self
    }

    fn on_unhandled<S, M>(&mut self, run: S) -> &mut Self
    where
        S: IntoSystem<In<(Entity, Cmd<'static>)>, ExecResult, M> + 'static,
    {
        let sys = self.world_scope(|world| world.register_system(run));
        registry_mut(self).on_unhandled = Some(sys);

        self
    }
}
