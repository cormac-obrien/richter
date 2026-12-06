use std::{any::Any, collections::VecDeque, marker::PhantomData, ops::ControlFlow};

use beef::Cow;
use bevy_ecs::{
    component::Component,
    entity::{Entity, EntityHashMap},
    event::EntityEvent,
    hierarchy::ChildOf,
    message::{Message, Messages},
    observer::On,
    query::{Has, QueryState, With},
    system::{Commands, In, IntoSystem, Local, Query, SystemId, SystemParam},
    world::World,
};
use bevy_log::{error, info, warn};

use crate::{
    CName, Cmd, CmdKind, CmdName, CommandImpl, CvarValue, Registry, RunCmd, UnhandledCmd,
    registry::EqHack,
};

pub trait FromWithWorld<Other> {
    fn from_with_world(other: Other, world: &mut World) -> Self;
}

pub trait IntoWithWorld<Other> {
    fn into_with_world(self, world: &mut World) -> Other;
}

impl<T, U> FromWithWorld<T> for U
where
    U: From<T>,
{
    fn from_with_world(other: T, _: &mut World) -> Self {
        Self::from(other)
    }
}

impl<T, U> IntoWithWorld<T> for U
where
    T: FromWithWorld<U>,
{
    fn into_with_world(self, world: &mut World) -> T {
        T::from_with_world(self, world)
    }
}

/// A command that hasn't finished yet. `system` is run with `In<(caller, context)>` on the next
/// frame, and so on until it finishes.
pub struct CommandIncomplete<T, S, O, M>
where
    T: ?Sized,
{
    pub context: Box<T>,
    pub system: S,
    pub marker: PhantomData<(O, M)>,
}

type ErasedCommandIncomplete = CommandIncomplete<
    dyn Any + Send,
    SystemId<In<(Entity, Box<dyn Any + Send>)>, ErasedBuiltinSystemReturn>,
    ErasedBuiltinSystemReturn,
    (),
>;

impl<T, S, O, M> FromWithWorld<CommandIncomplete<T, S, O, M>> for ErasedBuiltinSystemReturn
where
    T: Any + Send,
    S: IntoSystem<In<(Entity, Box<T>)>, O, M> + 'static,
    O: IntoWithWorld<Self> + 'static,
{
    fn from_with_world(other: CommandIncomplete<T, S, O, M>, world: &mut World) -> Self {
        let erased_system = |In((caller, any)): In<(Entity, Box<dyn Any + Send>)>| {
            (caller, any.downcast().expect("Invalid context passed to command continuation"))
        };
        let erased_system_id = world.register_system_cached(
            erased_system
                .pipe(other.system)
                .pipe(|In(out): In<O>, world: &mut World| out.into_with_world(world)),
        );

        Self::ContinueWith(CommandIncomplete {
            context: other.context,
            system: erased_system_id,
            marker: PhantomData,
        })
    }
}

impl<Context, Out> From<ControlFlow<Out, Box<Context>>> for ErasedBuiltinSystemReturn
where
    Context: Any + Send,
    Out: Into<ExecResult> + Send,
{
    fn from(other: ControlFlow<Out, Box<Context>>) -> Self {
        match other {
            ControlFlow::Continue(context) => Self::Continue(context),
            ControlFlow::Break(exec_result) => Self::Done(exec_result.into()),
        }
    }
}

pub enum ErasedBuiltinSystemReturn {
    Continue(Box<dyn Any + Send>),
    ContinueWith(ErasedCommandIncomplete),
    Done(ExecResult),
}

impl<T> From<T> for ErasedBuiltinSystemReturn
where
    T: Into<ExecResult>,
{
    fn from(value: T) -> Self {
        Self::Done(value.into())
    }
}

pub trait CmdExt {
    fn println<T: Into<CName>>(&self, text: T);
    fn println_alert<T: Into<CName>>(&self, text: T);
}

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub enum OutputType {
    #[default]
    Console,
    Alert,
}

/// Output produced by executing a command.
///
/// Only emitted if the `capture_out` field of [`crate::CommandsPlugin`] is set,
/// otherwise command output is logged using `info!`/`warn!`.
#[derive(Message, Clone, Debug)]
pub struct CommandOutput {
    /// The entity whose [`PendingCommands`] ran the command that produced this output.
    pub caller: Entity,
    pub output: CName,
    pub output_ty: OutputType,
}

/// Sets a cvar in the [`Registry`] used by `entity`, i.e. the one on `entity` or on its nearest
/// [`ChildOf`] ancestor with one. Triggering this on an entity without a registry logs a warning.
///
/// The event propagates up the [`ChildOf`] hierarchy until it reaches a registry, so observers
/// see `entity` as the entity it has reached, and the caller as
/// [`On::original_event_target`].
#[derive(EntityEvent, Clone, Debug)]
#[entity_event(propagate, auto_propagate)]
pub struct SetCvar {
    /// The caller, whose registry holds the cvar.
    pub entity: Entity,
    pub name: CName,
    pub value: CvarValue,
}

impl SetCvar {
    pub fn new(entity: Entity, name: impl Into<CName>, value: impl Into<CvarValue>) -> Self {
        Self { entity, name: name.into(), value: value.into() }
    }
}

/// Sets the cvar of each [`SetCvar`] in the first registry that it reaches.
pub(crate) fn set_cvar(
    mut set: On<SetCvar>,
    mut entities: Query<(Option<&mut Registry>, Has<ChildOf>)>,
) {
    let Ok((registry, has_parent)) = entities.get_mut(set.entity) else {
        return;
    };
    match registry {
        Some(mut registry) => {
            set.propagate(false);
            if let Err(e) = registry.set_cvar_raw(set.name.clone(), set.value.clone()) {
                warn!("{e}");
            }
        }
        None if !has_parent => {
            warn!("Can't set {}: {} has no registry", set.name, set.original_event_target());
        }
        None => {}
    }
}

#[derive(Default)]
pub struct ExecResult {
    pub output: CName,
    pub output_ty: OutputType,
}

impl From<String> for ExecResult {
    fn from(value: String) -> Self {
        Self { output: value.into(), ..Default::default() }
    }
}

impl From<&'static str> for ExecResult {
    fn from(value: &'static str) -> Self {
        Self { output: value.into(), ..Default::default() }
    }
}

impl From<CName> for ExecResult {
    fn from(value: CName) -> Self {
        Self { output: value, ..Default::default() }
    }
}

impl From<()> for ExecResult {
    fn from(_: ()) -> Self {
        Default::default()
    }
}

/// Commands queued for execution, in order.
///
/// The entity holding this is the *caller* of the commands queued on it. Commands are queued by
/// triggering [`RunCmd`] on the entity, and run against the [`Registry`] on the entity or on its
/// nearest [`ChildOf`] ancestor with one (see [`CmdRegistry`]).
#[derive(Component, Default)]
pub struct PendingCommands {
    queue: VecDeque<Cmd<'static>>,
}

impl PendingCommands {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queues `cmd` to run after the commands that are already queued.
    pub fn push_back(&mut self, cmd: Cmd<'static>) {
        self.queue.push_back(cmd);
    }

    /// Queues `cmd` to run before the commands that are already queued.
    pub fn push_front(&mut self, cmd: Cmd<'static>) {
        self.queue.push_front(cmd);
    }

    pub fn pop_front(&mut self) -> Option<Cmd<'static>> {
        self.queue.pop_front()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

/// Queues each [`RunCmd`] on its target's [`PendingCommands`].
pub(crate) fn queue_run_cmd(run: On<RunCmd>, mut pending: Query<&mut PendingCommands>) {
    match pending.get_mut(run.entity) {
        Ok(mut pending) => pending.push_back(run.cmd.clone()),
        Err(_) => warn!("Command {} sent to {} with no command queue", run.cmd, run.entity),
    }
}

/// Finds the entity holding the [`Registry`] used by `caller`: `caller` itself, or its nearest
/// [`ChildOf`] ancestor with a registry.
pub fn registry_entity(world: &World, caller: Entity) -> Option<Entity> {
    let mut cur = caller;
    loop {
        if world.get::<Registry>(cur).is_some() {
            return Some(cur);
        }
        cur = world.get::<ChildOf>(cur)?.parent();
    }
}

/// Finds the [`Registry`] used by a caller (an entity with [`PendingCommands`]), i.e. the one on
/// the caller itself or on its nearest [`ChildOf`] ancestor with one.
#[derive(SystemParam)]
pub struct CmdRegistry<'w, 's> {
    registries: Query<'w, 's, &'static mut Registry>,
    parents: Query<'w, 's, &'static ChildOf>,
}

impl CmdRegistry<'_, '_> {
    /// The entity holding the registry used by `caller`.
    pub fn entity(&self, caller: Entity) -> Option<Entity> {
        let mut cur = caller;
        loop {
            if self.registries.contains(cur) {
                return Some(cur);
            }
            cur = self.parents.get(cur).ok()?.parent();
        }
    }

    pub fn get(&self, caller: Entity) -> Option<&Registry> {
        self.registries.get(self.entity(caller)?).ok()
    }

    pub fn get_mut(&mut self, caller: Entity) -> Option<bevy_ecs::world::Mut<'_, Registry>> {
        let entity = self.entity(caller)?;
        self.registries.get_mut(entity).ok()
    }
}

pub(crate) fn execute_console(
    world: &mut World,
    caller_query: &mut QueryState<Entity, With<PendingCommands>>,
    mut running: Local<EntityHashMap<ErasedCommandIncomplete>>,
    // Only kept to reuse the allocation.
    mut callers: Local<Vec<Entity>>,
) {
    let mut outputs = Vec::<CommandOutput>::new();
    let mut unhandled =
        world.contains_resource::<Messages<UnhandledCmd>>().then_some(Vec::<UnhandledCmd>::new());

    callers.clear();
    callers.extend(caller_query.iter(world));
    running.retain(|caller, _| callers.contains(caller));

    for &caller in callers.iter() {
        // Checked here, as an earlier caller's commands can queue commands for later callers.
        let idle = !running.contains_key(&caller)
            && world.get::<PendingCommands>(caller).is_none_or(|pending| pending.is_empty());
        if idle {
            continue;
        }

        let Some(registry) = registry_entity(world, caller) else {
            let mut pending = world.get_mut::<PendingCommands>(caller).expect("Queried above");
            while let Some(cmd) = pending.pop_front() {
                warn!("Can't run {cmd}: {caller} has no registry");
            }
            continue;
        };

        let mut changed_cvars = Vec::new();
        execute_queue(
            world,
            caller,
            registry,
            &mut running,
            &mut changed_cvars,
            &mut outputs,
            unhandled.as_mut(),
        );

        // Don't mark the registry as changed if there's nothing to add.
        if !changed_cvars.is_empty()
            && let Some(mut registry) = world.get_mut::<Registry>(registry)
        {
            registry.changed_cvars.extend(changed_cvars);
        }
    }

    if !outputs.is_empty() {
        if let Some(mut messages) = world.get_resource_mut::<Messages<CommandOutput>>() {
            messages.write_batch(outputs);
        } else {
            for CommandOutput { output, output_ty, .. } in outputs {
                match output_ty {
                    OutputType::Console => info!("{output}"),
                    OutputType::Alert => warn!("{output}"),
                }
            }
        }
    }

    if let Some(unhandled) = unhandled {
        world.resource_mut::<Messages<UnhandledCmd>>().write_batch(unhandled);
    }
}

/// Runs the commands queued on `caller` against the [`Registry`] on `registry`, until the queue is
/// empty or a command needs to wait for the next frame.
fn execute_queue(
    world: &mut World,
    caller: Entity,
    registry: Entity,
    running: &mut EntityHashMap<ErasedCommandIncomplete>,
    changed_cvars: &mut Vec<(EqHack<crate::registry::OnSetCvarSystem>, CvarValue)>,
    outputs: &mut Vec<CommandOutput>,
    mut unhandled: Option<&mut Vec<UnhandledCmd>>,
) {
    'execute: loop {
        let ExecResult { output, output_ty } = if let Some(cmd) = running.remove(&caller) {
            let Ok(result) = world.run_system_with(cmd.system, (caller, cmd.context)) else {
                error!("Failure while running command continuation");
                continue;
            };

            match result {
                ErasedBuiltinSystemReturn::Continue(context) => {
                    running.insert(
                        caller,
                        CommandIncomplete { context, system: cmd.system, marker: PhantomData },
                    );
                    break;
                }
                ErasedBuiltinSystemReturn::ContinueWith(command_incomplete) => {
                    running.insert(caller, command_incomplete);
                    break;
                }
                ErasedBuiltinSystemReturn::Done(result) => result,
            }
        } else {
            // The caller may have been despawned by a previous command.
            let Some(Cmd(CmdName { mut name, trigger }, args)) =
                world.get_mut::<PendingCommands>(caller).and_then(|mut p| p.pop_front())
            else {
                break;
            };

            loop {
                let Some(mut registry) = world.get_mut::<Registry>(registry) else {
                    warn!("Registry for {caller} was removed while running commands");
                    break 'execute;
                };

                break match registry.get_mut_untracked(&*name) {
                    Some(CommandImpl { kind, .. }) => {
                        match (trigger, kind) {
                            // Computed cvars are read and set through their accessors.
                            (
                                None,
                                CmdKind::Cvar {
                                    cvar: crate::Cvar { accessors: Some(_), .. }, ..
                                },
                            ) => match args.split_first() {
                                None => match registry.cvar_value(&*name) {
                                    Ok(value) => {
                                        Cow::from(format!("\"{name}\" is \"{value}\"")).into()
                                    }
                                    Err(e) => Cow::from(e.to_string()).into(),
                                },
                                Some((new_value, [])) => {
                                    let new_value = CvarValue::from(new_value.clone());
                                    match registry.set_cvar_raw(&*name, new_value) {
                                        Ok(_) => continue 'execute,
                                        Err(e) => Cow::from(e.to_string()).into(),
                                    }
                                }
                                Some(_) => Cow::from("Too many arguments, expected 1").into(),
                            },
                            (None, CmdKind::Cvar { cvar, on_set }) => match args.split_first() {
                                None => Cow::from(format!("\"{}\" is \"{}\"", name, cvar.value()))
                                    .into(),
                                Some((new_value, [])) => {
                                    let new_value = CvarValue::from(new_value.clone());

                                    if cvar.value() != &new_value {
                                        cvar.value = Some(new_value.clone());
                                        let on_set = *on_set;
                                        registry.mark_cvars_changed();

                                        if let Some(on_set) = on_set {
                                            changed_cvars.push((EqHack(on_set), new_value));
                                            // Let the handler run before the next command.
                                            break 'execute;
                                        }
                                    }

                                    continue 'execute;
                                }
                                Some(_) => Cow::from("Too many arguments, expected 1").into(),
                            },
                            (Some(_), CmdKind::Cvar { .. }) => {
                                Cow::from(format!("{name} is a cvar")).into()
                            }
                            // Currently this allows action aliases - do we want that?
                            (_, CmdKind::Alias(alias)) => {
                                name = alias.clone();
                                continue;
                            }
                            (None, CmdKind::Builtin(cmd)) => {
                                let args = args.clone();
                                let cmd = *cmd;

                                let Ok(result) = world.run_system_with(cmd, (caller, args)) else {
                                    error!("Failure while running command \"{name}\"");
                                    continue 'execute;
                                };

                                match result {
                                    ErasedBuiltinSystemReturn::Continue(_) => panic!(
                                        "Misconfigured command: returned `Continue` without a first continuation"
                                    ),
                                    ErasedBuiltinSystemReturn::ContinueWith(command_incomplete) => {
                                        running.insert(caller, command_incomplete);
                                        break 'execute;
                                    }
                                    ErasedBuiltinSystemReturn::Done(result) => result,
                                }
                            }
                            (Some(_), CmdKind::Builtin(_)) => {
                                format!("{name} is a command, and cannot be invoked with +/-")
                                    .into()
                            }
                            (Some(trigger), CmdKind::Action { system, state }) => {
                                if *state == trigger {
                                    continue 'execute;
                                }

                                let args = args.clone();
                                *state = trigger;

                                let Some(cmd) = system else {
                                    // No invocation handler, just mark the pressed/released state
                                    continue 'execute;
                                };

                                let cmd = *cmd;

                                match world.run_system_with(cmd, (caller, (trigger, args))) {
                                    Err(_) => {
                                        error!(
                                            "Command handler was registered in the registry but not in the world"
                                        );
                                        continue 'execute;
                                    }

                                    Ok(()) => continue 'execute,
                                }
                            }
                            (None, CmdKind::Action { .. }) => {
                                format!("{name} is an action, and must be invoked with +/-").into()
                            }
                        }
                    }
                    None => {
                        let cmd = Cmd(CmdName { name, trigger }, args);
                        if let Some(on_unhandled) = registry.on_unhandled {
                            match world.run_system_with(on_unhandled, (caller, cmd)) {
                                Ok(result) => result,
                                Err(_) => {
                                    error!(
                                        "Unhandled command handler was not registered in the world"
                                    );
                                    continue 'execute;
                                }
                            }
                        } else if let Some(unhandled) = &mut unhandled {
                            unhandled.push(UnhandledCmd { caller, cmd });
                            ExecResult::default()
                        } else {
                            format!("Unrecognized command \"{}\"", cmd.0.name).into()
                        }
                    }
                };
            }
        };

        if !output.is_empty() {
            outputs.push(CommandOutput { caller, output, output_ty });
        }
    }
}

pub(crate) fn update_cvars(mut commands: Commands, mut registries: Query<(Entity, &mut Registry)>) {
    for (entity, mut registry) in &mut registries {
        if registry.changed_cvars.is_empty() {
            continue;
        }

        for (sys, val) in registry.changed_cvars.drain() {
            commands.run_system_with(sys.0, (entity, val));
        }
    }
}
