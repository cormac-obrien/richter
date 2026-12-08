//! Client-side QuakeC (CSQC): mods' `csprogs.dat`, which draws the HUD or the whole view.
//!
//! See <https://quakewiki.org/wiki/EXT_CSQC>. Like FTEQW, the mode depends on which entry points
//! the `csprogs.dat` defines (see [`CsqcMode`]):
//!
//! - With `CSQC_UpdateView`, CSQC draws everything ("full" CSQC): the engine draws no world,
//!   entities, view model, particles or HUD, so if CSQC doesn't draw anything, nothing is drawn.
//! - Otherwise, with `CSQC_DrawHud` or `CSQC_DrawScores`, the engine draws the 3D view and CSQC
//!   draws the HUD and scoreboard instead of the engine ("simple" CSQC).
//!
//! The console, menus and loading screen are always drawn by the engine.
//!
//! `csprogs.dat` is loaded with each level (when the server info arrives), unless `cl_nocsqc` is
//! set. If CSQC fails at any point (including calling a builtin that hasn't been implemented yet),
//! it is shut down and the engine draws everything as usual.
//!
//! CSQC runs in its own VM, with its own builtin namespace ([`CsqcBuiltins`]) and storage (see
//! [`storage`]). Its entities belong to its worldspawn (see [`QcOwnedBy`]), so they're separate
//! from the server's even on a listen server.
//!
//! [`QcOwnedBy`]: bevy_mod_scripting_qcvm::QcOwnedBy

pub mod builtins;
pub mod draw;
pub mod ext;
pub mod hooks;
pub mod models;
pub mod physics;
pub mod render;
pub mod scene;
pub mod storage;
pub mod stubs;

use bevy::prelude::*;
use bevy_mod_commands::Registry;
use bevy_mod_scripting::{
    asset::ScriptAsset,
    bindings::{NamespaceBuilder, ScriptValue},
};
use bevy_mod_scripting_qcvm::{
    QcEntity, QcVmConfig,
    qcvm::{MissingArguments, VmOptions},
};
use qcvm_defs_csqc::{CSQC_API_VERSION, entry_points};

use self::{
    draw::CsqcDrawList,
    hooks::{ConsumedInput, CsqcCommands, CsqcInputCursors},
    scene::CsqcScene,
};
use crate::{
    client::{
        ClientGameState, ClientRoot, Connection, InputHistory, IntermissionKind,
        hud::HudIntermission, input::InputFocus,
    },
    common::{
        qc::{
            CsqcBuiltins, QcStorage, QcValue, add_core_plugin, core_builtins::core_builtins,
            ext::add_shared_extensions, extension::SeismonExtensionPlugin,
        },
        script::{self, ScriptSchema},
    },
};

/// What CSQC draws, which depends on the entry points that the `csprogs.dat` defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsqcMode {
    /// CSQC draws the HUD and scoreboard (`CSQC_DrawHud` and `CSQC_DrawScores`), after the engine
    /// draws the 3D view.
    Simple,
    /// CSQC draws the whole view (`CSQC_UpdateView`).
    Full,
}

impl CsqcMode {
    /// The mode for a `csprogs.dat` that defines the functions that `defines` returns true for, or
    /// `None` if it doesn't define any of the entry points that draw anything (in which case CSQC
    /// isn't used, as in FTEQW).
    pub fn detect(defines: impl Fn(&str) -> bool) -> Option<Self> {
        if defines(entry_points::UPDATE_VIEW) {
            Some(Self::Full)
        } else if defines(entry_points::DRAW_HUD) || defines(entry_points::DRAW_SCORES) {
            Some(Self::Simple)
        } else {
            None
        }
    }
}

/// The loaded CSQC VM. CSQC is active while this exists.
#[derive(Resource, Clone, Debug)]
pub struct Csqc {
    /// The root of the VM, which `csprogs.dat` is attached to.
    pub worldspawn: Entity,
    pub mode: CsqcMode,
}

/// Loading `csprogs.dat` for the current level.
#[derive(Resource, Debug)]
pub enum CsqcLoad {
    /// Waiting for the asset.
    Pending(Handle<ScriptAsset>),
    /// Waiting for the VM to load.
    Attaching {
        worldspawn: Entity,
        /// The frames that have passed without the VM loading.
        frames_missing: u32,
    },
    /// `CSQC_Init` has run, and the game is waiting for the assets that it precached to load (or
    /// fail to), so that CSQC can use them as soon as the game starts, as in other engines where
    /// precaching loads synchronously.
    Initializing { worldspawn: Entity },
    /// Finished, whether or not CSQC loaded.
    Done,
}

/// How many frames to wait for the VM to load after attaching `csprogs.dat`, before giving up.
/// `bevy_mod_scripting` reports why if it fails to load.
const MAX_ATTACH_FRAMES: u32 = 60;

/// The globals that the engine reads and writes that aren't in the defs (`progdefs.q1`): engine
/// extension globals, which "simple CSQC" mods declare themselves (as FTEQW defines them). These
/// are stored by the engine like the globals in the defs, so builtins that use other extension
/// globals need them to be added here.
pub const HOST_GLOBALS: &[&str] = &[
    "cltime",
    "player_localentnum",
    "player_localnum",
    "maxclients",
    "numclientseats",
    "view_angles",
    "intermission",
    "intermission_time",
    "clientcommandframe",
    "servercommandframe",
    "input_timelength",
    "input_angles",
    "input_movevalues",
    "input_buttons",
    "input_impulse",
];

/// The configuration of the CSQC VM, for the worldspawn that `csprogs.dat` is attached to.
pub fn vm_config() -> QcVmConfig {
    QcVmConfig::new::<CsqcBuiltins>(std::sync::Arc::new(qcvm_defs_csqc::Csqc))
        .with_options(VmOptions {
            // As for the server's VM: QuakeC compilers allow calls with missing arguments.
            missing_arguments: MissingArguments::Stale,
        })
        .with_host_globals(HOST_GLOBALS)
}

/// Whether CSQC is drawing the HUD (in either mode), so the engine shouldn't.
pub fn csqc_draws_hud(csqc: Option<Res<Csqc>>) -> bool {
    csqc.is_some()
}

/// Whether CSQC is drawing the whole view, so the engine shouldn't draw the 3D view either.
pub fn csqc_draws_scene(csqc: Option<Res<Csqc>>) -> bool {
    csqc.is_some_and(|csqc| csqc.mode == CsqcMode::Full)
}

/// Registers the CSQC builtins (the [`core_builtins`] shared with the server, CSQC's own, and stubs
/// for the rest, see [`stubs`]) and adds CSQC's engine extensions.
pub fn register_builtins(app: &mut App) {
    let mut ns = NamespaceBuilder::<CsqcBuiltins>::new_unregistered(app.world_mut());
    core_builtins(&mut ns);
    builtins::register(&mut ns);
    stubs::csqc_only_builtins(&mut ns);

    add_shared_extensions::<CsqcBuiltins>(app);
    app.add_plugins((
        SeismonExtensionPlugin::<_, CsqcBuiltins>::new(ext::CsqcExtension)
            .filter::<crate::client::ClientSide>(),
        SeismonExtensionPlugin::<_, CsqcBuiltins>::new(ext::PolygonExtension).hidden(),
        SeismonExtensionPlugin::<_, CsqcBuiltins>::new(ext::SurfaceQueryExtension).hidden(),
    ));
}

/// Calls the CSQC entry point `name` if CSQC is loaded and defines it, returning what it returned
/// (see [`script::as_f32`] for entry points that return whether they handled something).
///
/// If the call fails, CSQC is shut down (so the engine draws everything again) and this returns
/// `None`.
pub fn call_entry(world: &mut World, name: &str, args: Vec<QcValue>) -> Option<ScriptValue> {
    let root = world.get_resource::<Csqc>()?.worldspawn;
    match script::call_named(world, root, name, args) {
        Ok(ret) => ret,
        Err(e) => {
            error!("CSQC error in {name}, disabling CSQC: {e}");
            shutdown(world, false);
            None
        }
    }
}

/// Unloads CSQC, if it is loaded or loading. If `call_qc`, `CSQC_Shutdown` is called first.
pub fn shutdown(world: &mut World, call_qc: bool) {
    if call_qc {
        call_entry(world, entry_points::SHUTDOWN, vec![]);
    }

    let unload = |world: &mut World, worldspawn: Entity| {
        // This detaches `csprogs.dat`, and despawns every entity that belongs to CSQC.
        if let Ok(entity) = world.get_entity_mut(worldspawn) {
            entity.despawn();
        }
    };

    if let Some(csqc) = world.remove_resource::<Csqc>() {
        info!("Unloading CSQC");
        unload(world, csqc.worldspawn);
    }
    if let Some(CsqcLoad::Attaching { worldspawn, .. }) = world.remove_resource::<CsqcLoad>() {
        unload(world, worldspawn);
    }

    if let Some(mut draw_list) = world.get_resource_mut::<CsqcDrawList>() {
        draw_list.clear();
    }
    if let Some(mut scene) = world.get_resource_mut::<CsqcScene>() {
        scene.reset(default());
    }
    if let Some(mut statics) = world.get_resource_mut::<render::CsqcStatics>() {
        statics.0.clear();
    }
    if let Some(mut commands) = world.get_resource_mut::<CsqcCommands>() {
        commands.0.clear();
    }
}

/// Starts loading `csprogs.dat` for a new level, unloading the previous level's CSQC.
pub struct BeginLoad;

impl Command for BeginLoad {
    type Out = ();

    fn apply(self, world: &mut World) {
        shutdown(world, true);

        let disabled =
            client_registry(world).and_then(|r| r.read_cvar::<f32>("cl_nocsqc").ok()).unwrap_or(0.);
        if disabled != 0. {
            return;
        }

        let handle = world.resource::<AssetServer>().load("csprogs.dat");
        world.insert_resource(CsqcLoad::Pending(handle));
    }
}

/// Unloads CSQC, e.g. when disconnecting.
pub struct Shutdown;

impl Command for Shutdown {
    type Out = ();

    fn apply(self, world: &mut World) {
        shutdown(world, true);
    }
}

/// Whether `wait_for_load` should wait for CSQC to load before continuing.
pub fn csqc_loading(load: Option<&CsqcLoad>) -> bool {
    matches!(
        load,
        Some(CsqcLoad::Pending(_) | CsqcLoad::Attaching { .. } | CsqcLoad::Initializing { .. })
    )
}

/// Advances [`CsqcLoad`]: waits for `csprogs.dat`, attaches it to a new worldspawn, waits for the
/// VM, and then starts CSQC.
pub fn advance_csqc_load(world: &mut World) {
    let Some(load) = world.get_resource::<CsqcLoad>() else {
        return;
    };

    match load {
        CsqcLoad::Done => {}
        CsqcLoad::Pending(handle) => {
            let handle = handle.clone();
            let asset_server = world.resource::<AssetServer>();
            if let Some(bevy::asset::LoadState::Failed(e)) = asset_server.get_load_state(&handle) {
                // Most games don't have a `csprogs.dat`.
                debug!("Not using CSQC: {e}");
                world.insert_resource(CsqcLoad::Done);
                return;
            }

            let Some(asset) = world.resource::<Assets<ScriptAsset>>().get(&handle) else {
                return;
            };

            // Check the CRC here so that the error is clear, as scripts that fail to load are
            // only logged.
            let expected = qcvm_defs_csqc::Csqc::CRC;
            match script::qc::progs_crc(&asset.content) {
                Some(crc) if crc == expected => {}
                crc => {
                    warn!(
                        "Not using CSQC: csprogs.dat has CRC {crc:?}, but only simple CSQC \
                         (CRC {expected}) is supported"
                    );
                    world.insert_resource(CsqcLoad::Done);
                    return;
                }
            }

            let Some(client) = client_root(world) else {
                warn!("Not using CSQC: there is no client");
                world.insert_resource(CsqcLoad::Done);
                return;
            };
            let worldspawn = script::qc::spawn_vm(
                world,
                handle,
                vm_config(),
                (Name::new("CSQC worldspawn"), QcEntity, ChildOf(client)),
            );
            world.insert_resource(CsqcLoad::Attaching { worldspawn, frames_missing: 0 });
        }
        CsqcLoad::Attaching { worldspawn, frames_missing } => {
            let (worldspawn, frames_missing) = (*worldspawn, *frames_missing);

            let Some(schema) = world.get::<ScriptSchema>(worldspawn).cloned() else {
                if frames_missing < MAX_ATTACH_FRAMES {
                    world.insert_resource(CsqcLoad::Attaching {
                        worldspawn,
                        frames_missing: frames_missing + 1,
                    });
                } else {
                    warn!("Not using CSQC: csprogs.dat failed to load");
                    shutdown(world, false);
                    world.insert_resource(CsqcLoad::Done);
                }
                return;
            };

            // CSQC can trace against the map as soon as it starts, so wait for it to load.
            if map_handle(world).is_some_and(|handle| {
                !world.resource::<Assets<seismon_bsp::bsp::Bsp>>().contains(&handle)
            }) {
                return;
            }

            start(world, &schema, worldspawn);
        }
        CsqcLoad::Initializing { worldspawn } => {
            let worldspawn = *worldspawn;
            draw::load_pic_fallbacks(world, worldspawn);
            if !precaches_loading(world, worldspawn) {
                world.insert_resource(CsqcLoad::Done);
            }
        }
    }
}

/// Whether any asset that CSQC has precached (or otherwise used) is still loading. Failed loads
/// count as finished: CSQC treats them as missing.
pub fn precaches_loading(world: &World, worldspawn: Entity) -> bool {
    let models = world.get::<models::CsqcModels>(worldspawn).into_iter().flat_map(|m| m.handles());
    let sounds =
        world.get::<builtins::sound::CsqcSounds>(worldspawn).into_iter().flat_map(|s| s.handles());
    let pics = world.get::<draw::CsqcPics>(worldspawn).into_iter().flat_map(|p| p.handles());

    let asset_server = world.resource::<AssetServer>();
    models.chain(sounds).chain(pics).any(|id| {
        use bevy::asset::{LoadState, RecursiveDependencyLoadState};

        let Some((state, _, recursive)) = asset_server.get_load_states(id) else {
            return false;
        };
        !matches!(state, LoadState::Failed(_))
            && !matches!(
                recursive,
                RecursiveDependencyLoadState::Loaded | RecursiveDependencyLoadState::Failed(_)
            )
    })
}

/// The client's map, if it is connected to a level.
fn map_handle(world: &World) -> Option<Handle<seismon_bsp::bsp::Bsp>> {
    let state = world.get_resource::<Connection>()?.client_state()?;
    Some(world.get::<crate::client::state::Worldspawn>(state.worldspawn)?.bsp.clone())
}

/// Sets up CSQC's collision with the client's map, if it has one.
fn init_collision(world: &mut World, worldspawn: Entity) {
    let Some(handle) = map_handle(world) else {
        return;
    };
    let collision = world
        .resource::<Assets<seismon_bsp::bsp::Bsp>>()
        .get(&handle)
        .map(physics::collision_for_bsp);
    match collision {
        Some(Ok(collision)) => physics::install_collision(world, worldspawn, collision),
        Some(Err(e)) => error!("CSQC can't collide with the map: {e}"),
        None => {}
    }
}

/// Starts CSQC once its VM has loaded.
fn start(world: &mut World, schema: &ScriptSchema, worldspawn: Entity) {
    world.insert_resource(CsqcLoad::Done);

    let Some(mode) = CsqcMode::detect(|name| schema.defines(name)) else {
        warn!(
            "Not using CSQC: csprogs.dat defines none of {}, {} or {}",
            entry_points::UPDATE_VIEW,
            entry_points::DRAW_HUD,
            entry_points::DRAW_SCORES,
        );
        world.despawn(worldspawn);
        return;
    };

    info!("Using {mode:?} CSQC");
    storage::init_storage(world, worldspawn, schema);
    init_collision(world, worldspawn);
    world.insert_resource(Csqc { worldspawn, mode });

    set_frame_globals(world);
    call_entry(
        world,
        entry_points::INIT,
        vec![
            QcValue::Float(CSQC_API_VERSION),
            hooks::qc_string(b"Seismon"),
            QcValue::String(env!("CARGO_PKG_VERSION").into()),
        ],
    );

    // Unless `CSQC_Init` failed (and so shut CSQC down), wait for what it precached.
    if world.contains_resource::<Csqc>() {
        world.insert_resource(CsqcLoad::Initializing { worldspawn });
    }
}

/// Sets a CSQC global if the `csprogs.dat` defines it (most of the globals that the engine sets
/// are extensions that the `csprogs.dat` may not use).
pub fn set_global_if_defined(world: &mut World, storage: &QcStorage, name: &str, value: QcValue) {
    let Some(global) = storage.0.global(world, name) else {
        return;
    };
    if let Err(e) = storage.0.set_global(world, global, value) {
        error!("Failed to set CSQC global {name}: {e}");
    }
}

/// Sets the globals that describe the current frame before calling CSQC: the time, the local
/// player, the intermission and the view angles.
fn set_frame_globals(world: &mut World) {
    let Some(csqc) = world.get_resource::<Csqc>() else {
        return;
    };
    let worldspawn = csqc.worldspawn;
    let Some(storage) = world.get::<QcStorage>(worldspawn).cloned() else {
        return;
    };

    let time = world.resource::<Time<Virtual>>();
    let (elapsed, delta) = (time.elapsed_secs(), time.delta_secs());
    let real_time = world.resource::<Time<Real>>().elapsed_secs();

    macro_rules! set_globals {
        ($(($name:expr, $value:expr$(,)?),)*) => {
            $(
                set_global_if_defined(world, &storage, $name, $value);
            )*
        };
    }

    set_globals![
        ("time", QcValue::Float(elapsed)),
        ("frametime", QcValue::Float(delta)),
        ("cltime", QcValue::Float(real_time)),
    ];

    if let Some(state) = world.get_resource::<Connection>().and_then(Connection::client_state) {
        let view = state.view.map_or(0., |view| view as f32);
        let max_clients = state.max_clients;
        let look_angles = state.look_angles;

        set_globals![
            ("player_localentnum", QcValue::Float(view)),
            // Players are entities 1..=maxclients.
            ("player_localnum", QcValue::Float((view - 1.).max(0.))),
            ("maxclients", QcValue::Float(max_clients as f32)),
            // There is no split-screen.
            ("numclientseats", QcValue::Float(1.)),
            (
                "view_angles",
                QcValue::Vector(Vec3::new(
                    look_angles.pitch_deg,
                    look_angles.yaw_deg,
                    look_angles.roll_deg,
                )),
            ),
        ];
    }

    let intermission = world.resource::<HudIntermission>().0.as_ref().map(|intermission| {
        // FTEQW's values of `intermission`: 1 for the end of a level, 2 for a finale and 3 for a
        // cutscene.
        let kind = match intermission.kind {
            IntermissionKind::Intermission => 1.,
            IntermissionKind::Finale { .. } => 2.,
            IntermissionKind::Cutscene { .. } => 3.,
        };
        (kind, intermission.completed_secs)
    });
    let (intermission, intermission_time) = intermission.unwrap_or_default();
    set_globals![
        ("intermission", QcValue::Float(intermission)),
        ("intermission_time", QcValue::Float(intermission_time)),
    ];

    // Quake servers don't acknowledge move commands, so there are none to predict: the server's
    // frame is always the client's latest.
    let sequence = world.resource::<InputHistory>().last_sequence() as f32;
    set_globals![
        ("clientcommandframe", QcValue::Float(sequence)),
        ("servercommandframe", QcValue::Float(sequence)),
    ];
}

/// Calls CSQC to draw the frame.
pub fn run_csqc_frame(world: &mut World) {
    let Some(mode) = world.get_resource::<Csqc>().map(|csqc| csqc.mode) else {
        return;
    };

    // CSQC draws the frame from scratch, but the previous frame's drawing is kept if this frame
    // turns out to have used an image that hadn't loaded yet.
    let previous = {
        let mut draw_list = world.resource_mut::<CsqcDrawList>();
        let previous = std::mem::take(&mut draw_list.cmds);
        draw_list.clear();
        previous
    };
    let view = scene::default_view(world);
    world.resource_mut::<CsqcScene>().reset(view);
    set_frame_globals(world);

    let size = scene::virtual_screen_size(world);
    let size_vec = QcValue::Vector(Vec3::new(size.x, size.y, 0.));

    match mode {
        CsqcMode::Simple => {
            // `sb_showscores | sb_showteamscores << 1`. There are no team scores yet.
            let show_scores = client_registry(world).is_some_and(|r| r.is_pressed("showscores"));
            let scores_shown = if show_scores { 1. } else { 0. };

            call_entry(
                world,
                entry_points::DRAW_HUD,
                vec![size_vec.clone(), QcValue::Float(scores_shown)],
            );
            if show_scores {
                call_entry(
                    world,
                    entry_points::DRAW_SCORES,
                    vec![size_vec, QcValue::Float(scores_shown)],
                );
            }
        }
        CsqcMode::Full => {
            let not_menu = *world.resource::<State<InputFocus>>().get() == InputFocus::Game;
            call_entry(
                world,
                entry_points::UPDATE_VIEW,
                vec![
                    QcValue::Float(size.x),
                    QcValue::Float(size.y),
                    QcValue::Float(if not_menu { 1. } else { 0. }),
                ],
            );
        }
    }

    // CSQC may have been shut down by an error, which clears the draw list.
    if world.contains_resource::<Csqc>() {
        let mut draw_list = world.resource_mut::<CsqcDrawList>();
        if draw_list.uses_pending_asset {
            draw_list.cmds = previous;
        }
    }
}

/// The registry of the client that CSQC runs for.
pub fn client_registry(world: &World) -> Option<&Registry> {
    world.try_query_filtered::<&Registry, With<ClientRoot>>()?.iter(world).next()
}

/// The client entity that CSQC runs for. CSQC's worldspawn is its child, so that CSQC's commands
/// and cvars use the client's console.
fn client_root(world: &World) -> Option<Entity> {
    world.try_query_filtered::<Entity, With<ClientRoot>>()?.iter(world).next()
}

/// Runs client-side QuakeC.
pub struct CsqcPlugin;

impl Plugin for CsqcPlugin {
    fn build(&self, app: &mut App) {
        add_core_plugin(app);
        register_builtins(app);

        app.init_resource::<CsqcDrawList>()
            .init_resource::<CsqcScene>()
            .init_resource::<render::CsqcStatics>()
            .init_resource::<render::CsqcRenderPool>()
            .init_resource::<CsqcCommands>()
            .init_resource::<ConsumedInput>()
            .init_resource::<CsqcInputCursors>()
            .init_resource::<hooks::CsqcCursor>()
            .init_resource::<hooks::CsqcSensitivity>()
            .add_systems(Startup, draw::init_csqc_hud)
            .add_systems(PreUpdate, advance_csqc_load.run_if(resource_exists::<CsqcLoad>))
            .add_systems(
                Update,
                hooks::csqc_input_events
                    .run_if(in_state(InputFocus::Game))
                    .before(crate::client::input::systems::game_input),
            )
            .add_systems(
                PostUpdate,
                (
                    run_csqc_frame.run_if(
                        resource_exists::<Csqc>.and_then(in_state(ClientGameState::InGame)),
                    ),
                    storage::sync_csqc_transforms,
                    (
                        draw::render_csqc_2d.run_if(resource_changed::<CsqcDrawList>),
                        scene::apply_csqc_scene,
                        render::render_csqc_entities,
                        render::hide_engine_entities,
                        scene::apply_csqc_listener,
                        scene::hide_view_model.run_if(csqc_draws_scene),
                    ),
                )
                    .chain()
                    .after(crate::client::view::apply_view_effects)
                    .before(crate::client::view::apply_refdef)
                    .before(bevy::transform::TransformSystems::Propagate)
                    .before(crate::client::text::systems::update_atlas_text),
            );
    }
}

#[cfg(test)]
mod tests {
    use std::any::TypeId;

    use bevy_mod_scripting::bindings::AppScriptFunctionRegistry;
    use bevy_mod_scripting_qcvm::qcvm::{BuiltinAddress as _, strum::VariantArray as _};

    use super::*;
    use crate::common::qc::{SsqcBuiltins, core_builtins::CORE_BUILTINS};

    /// Systems with conflicting queries panic when they're initialised (Bevy's B0001), which only
    /// happens once the app runs.
    #[test]
    fn scene_systems_have_no_conflicting_queries() {
        fn init<M>(world: &mut World, system: impl IntoSystem<(), (), M>) {
            let mut system = IntoSystem::into_system(system);
            system.initialize(world);
        }
        let mut world = World::new();
        init(&mut world, scene::apply_csqc_scene);
        init(&mut world, scene::hide_view_model);
        init(&mut world, render::render_csqc_entities);
        init(&mut world, render::hide_engine_entities);
        init(&mut world, draw::render_csqc_2d);
        init(&mut world, storage::sync_csqc_transforms);
        init(&mut world, scene::apply_csqc_listener);
        init(&mut world, crate::client::temp_entity::update_beams);
        init(&mut world, crate::client::particles::trails::spawn_one_shot_trails);
    }

    #[test]
    fn mode_is_detected_from_entry_points() {
        let defines = |names: &'static [&'static str]| move |name: &str| names.contains(&name);

        assert_eq!(CsqcMode::detect(defines(&["CSQC_UpdateView"])), Some(CsqcMode::Full));
        // `CSQC_UpdateView` takes precedence, as in FTEQW.
        assert_eq!(
            CsqcMode::detect(defines(&["CSQC_UpdateView", "CSQC_DrawHud"])),
            Some(CsqcMode::Full)
        );
        assert_eq!(CsqcMode::detect(defines(&["CSQC_DrawHud"])), Some(CsqcMode::Simple));
        assert_eq!(CsqcMode::detect(defines(&["CSQC_DrawScores"])), Some(CsqcMode::Simple));
        assert_eq!(CsqcMode::detect(defines(&["CSQC_Init", "CSQC_InputEvent"])), None);
    }

    fn registered(world: &World, namespace: TypeId, name: &str) -> bool {
        world
            .resource::<AppScriptFunctionRegistry>()
            .read()
            .get_function(namespace, name.to_owned())
            .is_ok()
    }

    #[test]
    fn every_core_csqc_builtin_is_registered() {
        let mut app = App::new();
        register_builtins(&mut app);
        let world = app.world();

        let names = qcvm_defs_csqc::BuiltinAddr::VARIANTS
            .iter()
            .map(|addr| addr.name())
            .chain(qcvm_defs_csqc::builtins::NAMED_BUILTINS.iter().copied());
        for name in names {
            assert!(registered(world, TypeId::of::<CsqcBuiltins>(), name), "{name}");
        }
    }

    #[test]
    fn core_builtins_are_shared_and_not_stubbed() {
        let mut app = App::new();
        register_builtins(&mut app);
        crate::server::qc::register_builtins(&mut app);
        let world = app.world();

        let ext = crate::common::qc::ext::ext_builtin_names();
        let shared = CORE_BUILTINS.iter().copied().chain(ext.iter().map(String::as_str));
        // Every builtin is registered once: there are exactly as many as in the core set.
        let csqc_count = world
            .resource::<AppScriptFunctionRegistry>()
            .read()
            .iter_type(TypeId::of::<CsqcBuiltins>())
            .count();
        assert_eq!(csqc_count, 289);

        for name in shared {
            assert!(registered(world, TypeId::of::<SsqcBuiltins>(), name), "{name}");
            assert!(registered(world, TypeId::of::<CsqcBuiltins>(), name), "{name}");
        }
    }

    /// The engine extensions that `checkextension` reports for each VM.
    #[test]
    fn advertised_extensions() {
        const SHARED: &[&str] = &[
            "DP_QC_ASINACOSATANATAN2TAN",
            "DP_QC_COPYENTITY",
            "DP_QC_CRC16",
            "DP_QC_CVAR_DEFSTRING",
            "DP_QC_CVAR_DESCRIPTION",
            "DP_QC_CVAR_STRING",
            "DP_QC_CVAR_TYPE",
            "DP_QC_DIGEST",
            "DP_QC_EDICT_NUM",
            "DP_QC_ENTITYDATA",
            "DP_QC_ENTITYSTRING",
            "DP_QC_ETOS",
            "DP_QC_FINDCHAIN",
            "DP_QC_FINDCHAINFLAGS",
            "DP_QC_FINDCHAINFLOAT",
            "DP_QC_FINDCHAIN_TOFIELD",
            "DP_QC_FINDFLAGS",
            "DP_QC_FINDFLOAT",
            "DP_QC_LOG",
            "DP_QC_MINMAXBOUND",
            "DP_QC_MULTIPLETEMPSTRINGS",
            "DP_QC_NUM_FOR_EDICT",
            "DP_QC_RANDOMVEC",
            "DP_QC_SINCOSSQRTPOW",
            "DP_QC_SPRINTF",
            "DP_QC_STRFTIME",
            "DP_QC_STRINGBUFFERS",
            "DP_QC_STRINGBUFFERS_CVARLIST",
            "DP_QC_STRINGCOLORFUNCTIONS",
            "DP_QC_STRING_CASE_FUNCTIONS",
            "DP_QC_STRREPLACE",
            "DP_QC_TOKENIZEBYSEPARATOR",
            "DP_QC_TOKENIZE_CONSOLE",
            "DP_QC_UNLIMITEDTEMPSTRINGS",
            "DP_QC_URI_ESCAPE",
            "DP_QC_VECTORVECTORS",
            "DP_REGISTERCVAR",
            "DP_SV_PRINT",
            "EXT_BITSHIFT",
            "FTE_QC_CHECKCOMMAND",
            "FTE_QC_CROSSPRODUCT",
            "FTE_QC_PERSISTENTTEMPSTRINGS",
            "FTE_STRINGS",
            "KRIMZON_SV_PARSECLIENTCOMMAND",
            "ZQ_QC_STRINGS",
        ];
        const CSQC_ONLY: &[&str] =
            &["DP_QC_GETLIGHT", "DP_QC_TRACEBOX", "DP_QC_TRACETOSS", "DP_SV_POINTSOUND"];

        let mut app = App::new();
        register_builtins(&mut app);
        crate::server::qc::register_builtins(&mut app);
        let extensions = app.world().resource::<crate::common::qc::extension::SeismonExtensions>();

        let sorted = |namespace| {
            let mut names = extensions.advertised_names(namespace);
            names.sort_unstable();
            names
        };
        let mut csqc = SHARED.iter().chain(CSQC_ONLY).copied().collect::<Vec<_>>();
        csqc.sort_unstable();
        assert_eq!(sorted(TypeId::of::<SsqcBuiltins>()), SHARED);
        assert_eq!(sorted(TypeId::of::<CsqcBuiltins>()), csqc);
    }
}
