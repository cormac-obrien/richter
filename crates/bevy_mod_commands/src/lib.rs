//! Command-line support for commands and actions, modeled after the console in engines such as
//! Goldsrc, Source and the idtech lineage.
//!
//! This crate provides a [`Registry`] of named commands, cvars (configuration variables), aliases
//! and "actions", which are toggleable input states denoted with `+`/`-`.
//!
//! Commands are implemented using systems taking a [`clap::Parser`] type as input. See
//! [`RegisterCmdExt`] for more information about registering commands.
//!
//! Add [`CommandsPlugin`] to your app to get started. Registries are components: spawn an entity,
//! register commands on it with [`RegisterCmdExt`], give it (or a child of it) [`PendingCommands`]
//! and trigger [`RunCmd`] on that entity to run commands.

mod buffer;
mod cache;
mod cmd;
mod cvar;
pub mod de;
mod error;
mod exec;
pub mod parse;
mod register;
mod registry;

use bevy_app::{App, Plugin, PreUpdate};
use bevy_ecs::schedule::{IntoScheduleConfigs as _, SystemSet};

pub use clap;

pub use self::{
    buffer::CmdTextBuffer,
    cache::{CvarCache, CvarCacheExt},
    cmd::{CName, Cmd, CmdName, RunCmd, Trigger, UnhandledCmd},
    cvar::{Cvar, CvarAccessors, CvarValue},
    error::ConsoleError,
    exec::{
        CmdExt, CmdRegistry, CommandIncomplete, CommandOutput, ErasedBuiltinSystemReturn,
        ExecResult, FromWithWorld, IntoWithWorld, OutputType, PendingCommands, SetCvar,
        registry_entity,
    },
    register::RegisterCmdExt,
    registry::{AliasInfo, CmdKind, CommandImpl, Registry},
};

/// Systems that execute pending commands and run cvar change handlers, in `PreUpdate`.
///
/// They run early in the frame so that the rest of the frame sees the effects of input. Order
/// `PreUpdate` systems that queue commands `.before(CommandsSystems)` to have them run in the same
/// frame. Commands queued after this set run in the next frame.
#[derive(SystemSet, Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandsSystems;

/// Adds the systems that execute [`PendingCommands`] and run cvar change handlers.
///
/// This doesn't create any [`Registry`]: registries are components, see [`RegisterCmdExt`].
#[derive(Default)]
pub struct CommandsPlugin {
    /// If true, registers the [`CommandOutput`] message and sends command output using
    /// it. Otherwise, command output is logged using `info!`/`warn!`.
    ///
    /// Defaults to false.
    pub capture_out: bool,
    /// If true, registers the [`UnhandledCmd`] message. Attempting to execute an unknown
    /// command will result in that command invocation being sent using that message.
    ///
    /// Defaults to false.
    pub capture_unhandled: bool,
}

impl CommandsPlugin {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Plugin for CommandsPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(exec::queue_run_cmd).add_observer(exec::set_cvar).add_systems(
            // TODO: Should this be configurable?
            PreUpdate,
            (exec::execute_console, exec::update_cvars).chain().in_set(CommandsSystems),
        );

        if self.capture_out {
            app.add_message::<CommandOutput>();
        }

        if self.capture_unhandled {
            app.add_message::<UnhandledCmd>();
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy_ecs::{
        entity::Entity,
        hierarchy::ChildOf,
        message::Messages,
        resource::Resource,
        system::{In, ResMut},
    };
    use clap::Parser;

    use super::*;

    fn app() -> App {
        let mut app = App::new();
        app.add_plugins(CommandsPlugin::new());
        app
    }

    fn run(app: &mut App, caller: Entity, cmd: &str) {
        for cmd in RunCmd::parse_many(caller, cmd).unwrap() {
            app.world_mut().trigger(cmd);
        }
        app.update();
    }

    fn outputs(app: &mut App) -> Vec<(Entity, String)> {
        app.world_mut()
            .resource_mut::<Messages<CommandOutput>>()
            .drain()
            .map(|o| (o.caller, o.output.to_string()))
            .collect()
    }

    fn registry(app: &App, entity: Entity) -> &Registry {
        app.world().get::<Registry>(entity).unwrap()
    }

    #[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq)]
    struct TestVars {
        a: f32,
        b: f32,
    }

    #[derive(bevy_ecs::component::Component, Default)]
    struct Owner;

    #[test]
    fn cvar_cache_is_never_stale() {
        let mut app = app();
        app.cache_cvars::<Owner, TestVars>();
        let owner = app
            .world_mut()
            .spawn((Owner, PendingCommands::new()))
            .cvar("a", "1", "")
            .cvar("b", "2", "")
            .id();
        app.update();

        let read = |app: &App| {
            let cache = app.world().get::<CvarCache<TestVars>>(owner).unwrap();
            (cache.is_stale(registry(app, owner)), cache.read(registry(app, owner)).unwrap())
        };
        assert_eq!(read(&app), (false, TestVars { a: 1., b: 2. }));

        // Set and read back before the cache is refreshed, as QuakeC can with `cvar_set`.
        app.world_mut().get_mut::<Registry>(owner).unwrap().set_cvar("a", "3").unwrap();
        assert_eq!(read(&app), (true, TestVars { a: 3., b: 2. }));
        app.update();
        assert_eq!(read(&app), (false, TestVars { a: 3., b: 2. }));

        // Setting the same value doesn't invalidate it.
        app.world_mut().get_mut::<Registry>(owner).unwrap().set_cvar("a", "3").unwrap();
        assert!(!read(&app).0);

        app.world_mut().get_mut::<Registry>(owner).unwrap().reset_cvar("a").unwrap();
        assert_eq!(read(&app), (true, TestVars { a: 1., b: 2. }));

        // Set from the console.
        run(&mut app, owner, "b 5");
        assert_eq!(read(&app), (false, TestVars { a: 1., b: 5. }));
    }

    /// `b` is `a` doubled.
    const DOUBLE_A: CvarAccessors = CvarAccessors {
        get: |registry| Ok(CvarValue::from(registry.read_cvar::<f32>("a")? * 2.)),
        set: |registry, value| {
            let b: f32 = value.read().map_err(|_| ConsoleError::CvarParseFailed {
                name: "b".into(),
                value: value.clone(),
            })?;
            registry.set_cvar_raw("a", CvarValue::from(b / 2.))?;
            Ok(())
        },
    };

    #[test]
    fn computed_cvars() {
        let mut app = app();
        app.add_message::<CommandOutput>();
        app.cache_cvars::<Owner, TestVars>();
        let owner = app
            .world_mut()
            .spawn((Owner, PendingCommands::new()))
            .cvar("a", "1", "")
            .cvar("b", Cvar::computed(DOUBLE_A), "")
            .id();
        app.update();

        let read = |app: &App| {
            let cache = app.world().get::<CvarCache<TestVars>>(owner).unwrap();
            cache.read(registry(app, owner)).unwrap()
        };
        assert_eq!(registry(&app, owner).cvar_value("b").unwrap(), "2");
        assert_eq!(registry(&app, owner).read_cvar::<f32>("b").unwrap(), 2.);
        assert_eq!(read(&app), TestVars { a: 1., b: 2. });

        // Setting it sets what it's computed from, which invalidates caches.
        let generation = registry(&app, owner).cvar_generation();
        let mut registry_mut = app.world_mut().get_mut::<Registry>(owner).unwrap();
        assert_eq!(registry_mut.set_cvar("b", "6").unwrap(), "2");
        assert!(registry(&app, owner).cvar_generation() > generation);
        assert_eq!(read(&app), TestVars { a: 3., b: 6. });

        // It has no value of its own to reset.
        app.world_mut().get_mut::<Registry>(owner).unwrap().reset_cvar("b").unwrap();
        assert_eq!(read(&app), TestVars { a: 3., b: 6. });

        // The console reads and sets it through its accessors, and reports errors.
        run(&mut app, owner, "b 10");
        assert_eq!(read(&app), TestVars { a: 5., b: 10. });
        run(&mut app, owner, "b");
        run(&mut app, owner, "b x");
        assert_eq!(
            outputs(&mut app),
            [
                (owner, "\"b\" is \"10\"".to_owned()),
                (
                    owner,
                    ConsoleError::CvarParseFailed { name: "b".into(), value: "x".into() }
                        .to_string()
                ),
            ]
        );
        assert_eq!(read(&app), TestVars { a: 5., b: 10. });
    }

    #[derive(Parser)]
    #[command(name = "who")]
    struct Who;

    #[derive(Resource, Default)]
    struct Seen(Vec<(Entity, CvarValue)>);

    #[test]
    fn output_is_routed_to_message() {
        let mut app = app();
        app.add_message::<CommandOutput>();
        let console = app
            .world_mut()
            .spawn(PendingCommands::new())
            .cvar("sensitivity", "3", "Mouse sensitivity")
            .id();

        run(&mut app, console, "sensitivity");
        assert_eq!(outputs(&mut app), [(console, "\"sensitivity\" is \"3\"".to_owned())]);
    }

    #[derive(Resource, Default)]
    struct Order(Vec<String>);

    #[derive(Parser)]
    #[command(name = "mark")]
    struct Mark;

    #[test]
    fn on_unhandled_runs_in_order_instead_of_message() {
        let mut app = app();
        app.add_message::<CommandOutput>().add_message::<UnhandledCmd>().init_resource::<Order>();
        let console = app
            .world_mut()
            .spawn(PendingCommands::new())
            .command(|In((_, Mark)): In<(Entity, Mark)>, mut order: ResMut<Order>| {
                order.0.push("mark".into());
            })
            .on_unhandled(
                |In((caller, cmd)): In<(Entity, Cmd<'static>)>, mut order: ResMut<Order>| {
                    order.0.push(format!("{caller}: {cmd}"));
                    ExecResult::from("passed on")
                },
            )
            .id();

        run(&mut app, console, "first 1; mark; second");
        assert_eq!(
            app.world().resource::<Order>().0,
            [format!("{console}: first \"1\""), "mark".into(), format!("{console}: second")]
        );
        assert_eq!(
            outputs(&mut app),
            [(console, "passed on".to_owned()), (console, "passed on".to_owned())]
        );
        assert!(app.world().resource::<Messages<UnhandledCmd>>().is_empty());
    }

    #[test]
    fn unknown_command_without_unhandled_message() {
        let mut app = app();
        app.add_message::<CommandOutput>();
        let console = app.world_mut().spawn((Registry::default(), PendingCommands::new())).id();

        run(&mut app, console, "some_unknown_cmd 1");
        assert_eq!(
            outputs(&mut app),
            [(console, "Unrecognized command \"some_unknown_cmd\"".to_owned())]
        );
    }

    #[test]
    fn unknown_command_with_unhandled_message() {
        let mut app = app();
        app.add_message::<CommandOutput>().add_message::<UnhandledCmd>();
        let console = app.world_mut().spawn((Registry::default(), PendingCommands::new())).id();

        run(&mut app, console, "some_unknown_cmd 1");
        assert!(outputs(&mut app).is_empty());

        let unhandled =
            app.world_mut().resource_mut::<Messages<UnhandledCmd>>().drain().collect::<Vec<_>>();
        assert_eq!(
            unhandled,
            [UnhandledCmd {
                caller: console,
                cmd: Cmd("some_unknown_cmd".into(), ["1".to_owned()].into())
            }]
        );
    }

    #[test]
    fn set_and_reset_cvars() {
        let mut app = app();
        let console = app
            .world_mut()
            .spawn(PendingCommands::new())
            .cvar("a", "1", "")
            .cvar("b", "2", "")
            .id();

        run(&mut app, console, "a 10");
        run(&mut app, console, "b 20");
        assert_eq!(registry(&app, console).read_cvar::<i32>("a").unwrap(), 10);
        assert_eq!(registry(&app, console).read_cvar::<i32>("b").unwrap(), 20);

        let mut reg = app.world_mut().get_mut::<Registry>(console).unwrap();
        reg.reset_cvar("a").unwrap();
        assert_eq!(reg.read_cvar::<i32>("a").unwrap(), 1);
        assert_eq!(reg.read_cvar::<i32>("b").unwrap(), 20);

        reg.reset_all();
        assert_eq!(reg.read_cvar::<i32>("b").unwrap(), 2);
    }

    #[test]
    fn actions() {
        let mut app = app();
        let console = app.world_mut().spawn(PendingCommands::new()).action("forward").id();

        assert!(!registry(&app, console).is_pressed("forward"));
        run(&mut app, console, "+forward");
        assert!(registry(&app, console).is_pressed("forward"));
        run(&mut app, console, "-forward");
        assert!(!registry(&app, console).is_pressed("forward"));
    }

    #[test]
    fn plain_cvar_set_does_not_hold_up_the_queue() {
        let mut app = app();
        let console = app
            .world_mut()
            .spawn(PendingCommands::new())
            .cvar("mousedelta", "0", "")
            .action("forward")
            .id();

        run(&mut app, console, "mousedelta 1; mousedelta 2; +forward");
        assert_eq!(registry(&app, console).read_cvar::<i32>("mousedelta").unwrap(), 2);
        assert!(registry(&app, console).is_pressed("forward"));
    }

    #[test]
    fn changed_cvar_handler_runs_before_the_next_command() {
        let mut app = app();
        app.init_resource::<Order>();
        let console = app
            .world_mut()
            .spawn(PendingCommands::new())
            .cvar_on_set(
                "x",
                "1",
                |In((_, value)): In<(Entity, CvarValue)>, mut order: ResMut<Order>| {
                    order.0.push(format!("x={value}"));
                },
                "",
            )
            .command(|In((_, Mark)): In<(Entity, Mark)>, mut order: ResMut<Order>| {
                order.0.push("mark".into());
            })
            .id();
        // The handler runs once for the default value.
        app.update();
        app.world_mut().resource_mut::<Order>().0.clear();

        run(&mut app, console, "x 2; mark");
        app.update();
        assert_eq!(app.world().resource::<Order>().0, ["x=2", "mark"]);
    }

    #[test]
    fn registries_are_independent() {
        let mut app = app();
        app.add_message::<CommandOutput>().add_message::<UnhandledCmd>();
        let a = app.world_mut().spawn(PendingCommands::new()).cvar("x", "1", "").id();
        let b = app
            .world_mut()
            .spawn(PendingCommands::new())
            .cvar("x", "1", "")
            .cvar("y", "1", "")
            .id();

        run(&mut app, a, "x 5");
        assert_eq!(registry(&app, a).read_cvar::<i32>("x").unwrap(), 5);
        assert_eq!(registry(&app, b).read_cvar::<i32>("x").unwrap(), 1);

        run(&mut app, a, "y 5");
        let unhandled =
            app.world_mut().resource_mut::<Messages<UnhandledCmd>>().drain().collect::<Vec<_>>();
        assert_eq!(unhandled.len(), 1);
        assert_eq!(unhandled[0].caller, a);
        assert_eq!(registry(&app, b).read_cvar::<i32>("y").unwrap(), 1);
    }

    #[test]
    fn child_queue_uses_parent_registry_and_reports_caller() {
        let mut app = app();
        app.add_message::<CommandOutput>();
        let parent = app
            .world_mut()
            .spawn(PendingCommands::new())
            .command(|In((caller, Who)): In<(Entity, Who)>| -> ExecResult {
                format!("{caller}").into()
            })
            .id();
        let child = app.world_mut().spawn((PendingCommands::new(), ChildOf(parent))).id();

        run(&mut app, child, "who");
        assert_eq!(outputs(&mut app), [(child, format!("{child}"))]);

        run(&mut app, parent, "who");
        assert_eq!(outputs(&mut app), [(parent, format!("{parent}"))]);
    }

    #[test]
    fn set_cvar_uses_nearest_registry() {
        let mut app = app();
        let root = app.world_mut().spawn_empty().cvar("x", "1", "").id();
        let parent = app.world_mut().spawn(ChildOf(root)).cvar("x", "1", "").id();
        let child = app.world_mut().spawn(ChildOf(parent)).id();
        let other = app.world_mut().spawn_empty().cvar("x", "1", "").id();

        app.world_mut().trigger(SetCvar::new(child, "x", CvarValue::from(2)));
        assert_eq!(registry(&app, parent).read_cvar::<i32>("x").unwrap(), 2);
        assert_eq!(registry(&app, root).read_cvar::<i32>("x").unwrap(), 1);
        assert_eq!(registry(&app, other).read_cvar::<i32>("x").unwrap(), 1);
    }

    #[test]
    fn run_cmd_only_queues_on_target() {
        let mut app = app();
        let a = app.world_mut().spawn(PendingCommands::new()).cvar("x", "1", "").id();
        let b = app.world_mut().spawn((PendingCommands::new(), ChildOf(a))).id();

        app.world_mut().trigger(RunCmd::new(b, "x 2".parse::<Cmd>().unwrap()));
        assert!(app.world().get::<PendingCommands>(a).unwrap().is_empty());
        assert!(!app.world().get::<PendingCommands>(b).unwrap().is_empty());
    }

    #[test]
    fn removing_queue_stops_queueing() {
        let mut app = app();
        let a = app.world_mut().spawn(PendingCommands::new()).cvar("x", "1", "").id();
        app.world_mut().entity_mut(a).remove::<PendingCommands>();
        app.world_mut().flush();
        app.world_mut().trigger(RunCmd::new(a, "x 2".parse::<Cmd>().unwrap()));

        // Re-adding the queue queues each command once.
        app.world_mut().entity_mut(a).insert(PendingCommands::new());
        app.world_mut().flush();
        app.world_mut().trigger(RunCmd::new(a, "x 3".parse::<Cmd>().unwrap()));

        let mut pending = app.world_mut().get_mut::<PendingCommands>(a).unwrap();
        assert_eq!(pending.pop_front(), Some("x 3".parse::<Cmd>().unwrap()));
        assert_eq!(pending.pop_front(), None);
    }

    #[test]
    fn on_set_receives_registry_entity() {
        let mut app = app();
        app.init_resource::<Seen>();
        let registry = app
            .world_mut()
            .spawn_empty()
            .cvar_on_set(
                "x",
                "1",
                |In(seen): In<(Entity, CvarValue)>, mut out: ResMut<Seen>| out.0.push(seen),
                "",
            )
            .id();
        let caller = app.world_mut().spawn((PendingCommands::new(), ChildOf(registry))).id();
        // The handler runs once for the default value.
        app.update();
        app.world_mut().resource_mut::<Seen>().0.clear();

        run(&mut app, caller, "x 2");
        // Cvar changes are applied after the console runs.
        app.update();
        assert_eq!(app.world().resource::<Seen>().0, [(registry, CvarValue::from(2))]);
    }
}
