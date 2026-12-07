//! Saving and loading games (the `sv_save` and `sv_load` commands).
//!
//! These are the server's halves of the client's `save` and `load` commands, which also handle
//! quick saves, screenshots and the save and load screens.
//!
//! Saves use our own format, which isn't compatible with Quake's `.sav` files: a RON-serialized
//! [`DynamicWorld`] made with `moonshine-save`, written to `saves/<name>.sav` in the uppermost game
//! directory (through the writer of the default asset source, see `bevy_mod_pakfile`).
//!
//! Like the parity snapshots, saves only use QuakeC-level concepts: fields and globals are stored
//! by name, entities by edict number and functions by name. This keeps saves valid across changes
//! to how the server stores entities, and as far as possible across changes to the `progs.dat`.
//!
//! Saving:
//! 1. `sv_save` snapshots the level into a temporary [`SavedEdict`] on every edict, and the
//!    [`SavedGlobals`] and [`SavedLevel`] resources.
//! 2. `moonshine-save` extracts only those into a [`DynamicWorld`], which [`on_saved`] takes.
//! 3. The temporary state is removed, and the [`DynamicWorld`] is serialized and written in the
//!    background.
//!
//! `sv_save` without a name only does the first two steps, keeping the snapshot as the
//! [`PendingSave`], so that the client can show the save screen without the game changing in the
//! meantime. `sv_save --pending <name>` then writes it.
//!
//! Loading:
//! 1. `sv_load` loads the file as a [`SaveGame`] asset.
//! 2. Once it's loaded, the map is loaded as for `map`, with the save in `PendingLevel::restore`.
//! 3. Instead of spawning the map's entities, `moonshine-save` writes the saved world, and
//!    [`restore`] turns it back into edicts and script state.
//! 4. When the client signs on, it takes over the saved player entity rather than running
//!    `ClientConnect` and `PutClientInServer` (see `ServerCtx::clientcmd_begin`).
//!
//! Only single-player games can be saved, as in Quake.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use bevy::{
    asset::{
        AssetLoader, LoadContext,
        io::{AssetSourceId, AssetWriterError, Reader},
    },
    ecs::entity::EntityHashMap,
    prelude::*,
    tasks::{IoTaskPool, Task, futures::check_ready},
    world_serialization::{DynamicWorld, WorldFilter, serde::WorldDeserializer},
};
use bevy_mod_commands::{ExecResult, RegisterCmdExt, registry_entity};
use bevy_mod_scripting_qcvm::{
    QcString, QcVmContext,
    qcvm::{self, Function, FunctionIndex, GlobalDef, VmScalarType, VmType},
};
use clap::Parser;
use moonshine_save::{
    load::{LoadInput, LoadWorld, TriggerLoad as _, load_on},
    save::{SaveOutput, SaveWorld, Saved, TriggerSave as _, save_on},
};
use seismon_utils::QString;
use serde::{Deserialize, Serialize, de::DeserializeSeed as _};
use snafu::Snafu;

use crate::common::{
    console::ConsolePrint,
    net::{NETQUAKE, NetProtocol, NetProtocols, ServerCmdDecoder, ServerMessageBuf},
    qc::ext::buffers::QcStringBuffers,
    script::{ScriptFn, ScriptSchema},
};

use super::{
    Client, ClientSlotState, LevelState, NUM_SPAWN_PARAMS, Server, Session, SessionPersistent,
    commands::start_level,
    precache::Precache,
    qc::{
        edict::{Edict, EdictTable},
        fields::{QcTables, QcValue},
        level_vm,
    },
};

/// The version of the save format. Saves with a different version are refused.
pub const SAVE_VERSION: u32 = 1;

/// The directory (in the uppermost game directory) that saves are written to.
pub const SAVE_DIR: &str = "saves";

pub const SAVE_EXTENSION: &str = "sav";

/// The filter for the entities that are saved: only the snapshots made by [`snapshot`].
type SaveFilter = With<SavedEdict>;

pub(super) fn build(app: &mut App) {
    app.register_type::<SavedEdict>()
        .register_type::<SavedGlobals>()
        .register_type::<SavedLevel>()
        .init_asset::<SaveGame>()
        .init_asset_loader::<SaveGameLoader>()
        .init_resource::<SaveWrites>()
        .add_observer(save_on::<SaveWorld<SaveFilter>>)
        .add_observer(load_on::<LoadWorld<SaveFilter>>)
        .add_observer(on_saved)
        .add_systems(Update, (finish_save_writes, advance_pending_load));
}

/// Registers `sv_save` and `sv_load` on a server's registry.
pub(super) fn register_commands(server: &mut EntityWorldMut) {
    server.command(cmd_save).command(cmd_load);
}

/// A QuakeC string. Strings are bytes, but are stored as text when they're UTF-8 so that saves
/// are readable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SavedString {
    /// The null string, which is distinct from the empty string.
    Null,
    Text(String),
    Bytes(Vec<u8>),
}

impl SavedString {
    fn from_bytes(bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Self::Text(text.to_owned()),
            Err(_) => Self::Bytes(bytes.to_vec()),
        }
    }

    fn new(s: QcString) -> Self {
        match s.as_bytes() {
            Some(bytes) => Self::from_bytes(bytes),
            None => Self::Null,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Null => &[],
            Self::Text(text) => text.as_bytes(),
            Self::Bytes(bytes) => bytes,
        }
    }

    fn to_qc(&self) -> QcString {
        match self {
            Self::Null => QcString::NULL,
            other => QcString::from_bytes(other.as_bytes()),
        }
    }
}

/// The value of a field or global.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SavedValue {
    Float(f32),
    Vector(Vec3),
    String(SavedString),
    /// An entity, by edict number (0 is `world`). `None` is an entity that had been removed.
    Entity(Option<u16>),
    /// A function, by name. `None` is the null function.
    Function(Option<String>),
}

/// The fields of one edict, by name.
///
/// This is only on edicts while they're being saved or loaded: the rest of the time, the fields are
/// stored in the components in [`super::qc::fields`].
#[derive(Component, Reflect, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[reflect(opaque)]
#[reflect(Component, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedEdict {
    pub edict: u16,
    /// The fields that aren't zero.
    pub fields: Vec<(String, SavedValue)>,
}

/// The globals that the script marks as saved, by name. This includes both the globals stored by
/// the engine and those stored by the script itself.
#[derive(Resource, Reflect, Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[reflect(opaque)]
#[reflect(Resource, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedGlobals(pub Vec<(String, SavedValue)>);

/// The single-player client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedClient {
    pub name: SavedString,
    pub color: u8,
    pub spawn_params: [f32; NUM_SPAWN_PARAMS],
}

/// Everything in the save other than the edicts and globals.
#[derive(Resource, Reflect, Debug, Clone, PartialEq, Serialize, Deserialize)]
#[reflect(opaque)]
#[reflect(Resource, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedLevel {
    /// See [`SAVE_VERSION`].
    pub version: u32,
    /// The path of the map, e.g. `maps/e1m1.bsp`.
    pub map_path: String,
    pub time: Duration,
    pub skill: f32,
    pub serverflags: f32,
    pub client: SavedClient,
    pub lightstyles: Vec<SavedString>,
    pub model_precache: Vec<String>,
    pub sound_precache: Vec<String>,
    /// The messages sent to clients on sign-on, encoded with `protocol`. Static entities
    /// (`makestatic`) and ambient sounds only exist as these messages.
    pub init: Vec<u8>,
    /// The id of the protocol that `init` is encoded with. Saves from before protocols were
    /// selectable don't have one, and use NetQuake.
    #[serde(default)]
    pub protocol: Option<String>,
    pub string_buffers: Option<QcStringBuffers>,
}

/// A loaded save.
#[derive(Asset, TypePath)]
pub struct SaveGame {
    pub level: SavedLevel,
    pub world: DynamicWorld,
}

#[derive(Snafu, Debug)]
pub enum SaveError {
    #[snafu(display("Not playing a local game"))]
    NotRunning,
    #[snafu(display("Can't save multiplayer games"))]
    Multiplayer,
    #[snafu(display("Can't save while dead"))]
    Dead,
    #[snafu(display("Invalid save name {name:?}"))]
    InvalidName { name: String },
    #[snafu(display("Can't save {what}: {reason}"))]
    Unsaveable { what: String, reason: String },
    #[snafu(display("Failed to save: {message}"))]
    Moonshine { message: String },
    #[snafu(display("{} is still being saved", path.display()))]
    StillSaving { path: PathBuf },
    #[snafu(display("Failed to serialize the save: {source}"))]
    Serialize { source: ron::Error },
    #[snafu(display("The uppermost game directory can't be written to: {message}"))]
    NoWriter { message: String },
    #[snafu(display("Failed to write {}: {source}", path.display()))]
    Write { path: PathBuf, source: AssetWriterError },
    #[snafu(display("No game state has been captured to save (run `sv_save` without a name)"))]
    NoPendingSave,
}

#[derive(Snafu, Debug)]
pub enum SaveLoadError {
    #[snafu(display("Failed to read the save: {source}"))]
    Read { source: std::io::Error },
    #[snafu(display("Failed to parse the save: {source}"))]
    Parse { source: ron::error::SpannedError },
    #[snafu(display("The save has no level state"))]
    MissingLevel,
    #[snafu(display("The save has version {found}, but only version {SAVE_VERSION} is supported"))]
    Version { found: u32 },
}

/// The asset path of the save called `name`.
pub fn save_path(name: &str) -> Result<PathBuf, SaveError> {
    let invalid = name.is_empty()
        || name.contains(['/', '\\', ':'])
        || name.starts_with('.')
        || Path::new(name).components().count() != 1;
    if invalid {
        return InvalidNameSnafu { name }.fail();
    }

    let mut path = Path::new(SAVE_DIR).join(name);
    if path.extension().is_none() {
        path.set_extension(SAVE_EXTENSION);
    }
    Ok(path)
}

// Saving

#[derive(Parser, Debug)]
#[command(
    name = "sv_save",
    about = "Save the current game, or capture it to be saved later with --pending"
)]
struct SaveCmd {
    /// The name of the save. Without a name, the game is captured but not written.
    name: Option<String>,
    /// Write the game captured by an earlier `sv_save` without a name, rather than the current
    /// game.
    #[arg(long, requires = "name")]
    pending: bool,
}

fn cmd_save(
    In((caller, SaveCmd { name, pending })): In<(Entity, SaveCmd)>,
    world: &mut World,
) -> ExecResult {
    let result = match (name, pending) {
        (None, _) => {
            return match capture(world) {
                Ok(saved) => {
                    world.insert_resource(PendingSave(saved));
                    Default::default()
                }
                Err(e) => {
                    error!("{e}");
                    e.to_string().into()
                }
            };
        }
        (Some(name), false) => save(world, caller, &name),
        (Some(name), true) => save_pending(world, caller, &name),
    };

    match result {
        Ok(_) => default(),
        Err(e) => {
            error!("{e}");
            e.to_string().into()
        }
    }
}

/// A snapshot of the game from `sv_save` without a name, to be written by `sv_save --pending`.
#[derive(Resource)]
pub struct PendingSave(DynamicWorld);

/// The snapshot of the level, from [`on_saved`].
#[derive(Resource)]
struct SavedWorld(DynamicWorld);

/// A save which is being written.
struct SaveWrite {
    /// The caller of the `save` command.
    caller: Entity,
    path: PathBuf,
    task: Task<Result<(), SaveError>>,
}

/// The saves that are being written.
#[derive(Resource, Default)]
struct SaveWrites(Vec<SaveWrite>);

/// Takes a snapshot of the level, and starts serializing and writing it in the background.
fn save(world: &mut World, caller: Entity, name: &str) -> Result<PathBuf, SaveError> {
    let path = writable_save_path(world, name)?;
    let saved = capture(world)?;
    write(world, caller, path, saved)
}

/// Starts writing the [`PendingSave`] in the background.
fn save_pending(world: &mut World, caller: Entity, name: &str) -> Result<PathBuf, SaveError> {
    let path = writable_save_path(world, name)?;
    let PendingSave(saved) =
        world.remove_resource::<PendingSave>().ok_or(SaveError::NoPendingSave)?;
    write(world, caller, path, saved)
}

/// The path of the save called `name`, if it isn't already being written.
fn writable_save_path(world: &World, name: &str) -> Result<PathBuf, SaveError> {
    let path = save_path(name)?;

    // Writing the same file twice at once could leave the older (or a mangled) save behind.
    if world.resource::<SaveWrites>().0.iter().any(|write| write.path == path) {
        return StillSavingSnafu { path }.fail();
    }

    Ok(path)
}

/// Takes a snapshot of the level.
fn capture(world: &mut World) -> Result<DynamicWorld, SaveError> {
    let result = snapshot(world).and_then(|()| {
        let mut event = SaveWorld::<SaveFilter>::new(SaveOutput::Drop)
            .include_resource::<SavedGlobals>()
            .include_resource::<SavedLevel>();
        event.components = WorldFilter::deny_all().allow::<SavedEdict>();
        world.trigger_save(event);
        // `moonshine-save` saves in a command, which runs `on_saved`.
        world.flush();

        world.remove_resource::<SavedWorld>().ok_or_else(|| SaveError::Moonshine {
            message: "nothing was saved (see the log)".into(),
        })
    });

    // Remove the snapshot whether or not saving worked.
    let snapshots =
        world.query_filtered::<Entity, With<SavedEdict>>().iter(world).collect::<Vec<_>>();
    for entity in snapshots {
        world.entity_mut(entity).remove::<SavedEdict>();
    }
    world.remove_resource::<SavedGlobals>();
    world.remove_resource::<SavedLevel>();

    result.map(|SavedWorld(saved)| saved)
}

/// Serializes and writes a snapshot in the background.
fn write(
    world: &mut World,
    caller: Entity,
    path: PathBuf,
    saved: DynamicWorld,
) -> Result<PathBuf, SaveError> {
    let registry = world.resource::<AppTypeRegistry>().clone();
    let asset_server = world.resource::<AssetServer>().clone();
    let task_path = path.clone();
    let task = IoTaskPool::get().spawn(async move {
        let serialized =
            saved.serialize(&registry.read()).map_err(|source| SaveError::Serialize { source })?;

        let source = asset_server
            .get_source(AssetSourceId::Default)
            .map_err(|e| SaveError::NoWriter { message: e.to_string() })?;
        let writer = source.writer().map_err(|e| SaveError::NoWriter { message: e.to_string() })?;
        writer
            .write_bytes(&task_path, serialized.as_bytes())
            .await
            .map_err(|source| SaveError::Write { path: task_path, source })
    });
    world.resource_mut::<SaveWrites>().0.push(SaveWrite { caller, path: path.clone(), task });

    Ok(path)
}

/// Takes the snapshot that `moonshine-save` made, to be serialized in the background.
fn on_saved(mut saved: On<Saved>, mut commands: Commands) {
    commands.insert_resource(SavedWorld(std::mem::take(&mut saved.world)));
}

/// Reports the saves that have finished writing.
fn finish_save_writes(mut writes: ResMut<SaveWrites>, mut prints: MessageWriter<ConsolePrint>) {
    writes.0.retain_mut(|SaveWrite { caller, path, task }| {
        let Some(result) = check_ready(task) else {
            return true;
        };

        let message = match result {
            Ok(()) => {
                info!("Saved game to {}", path.display());
                format!("Saved game to {}", path.display())
            }
            Err(e) => {
                error!("{e}");
                e.to_string()
            }
        };
        prints.write(ConsolePrint::line(*caller, message));

        false
    });
}

/// Converts a value to its saved form.
fn save_value(world: &World, schema: &ScriptSchema, value: &QcValue) -> Result<SavedValue, String> {
    Ok(match value {
        QcValue::Float(f) => SavedValue::Float(*f),
        QcValue::Vector(v) => SavedValue::Vector(*v),
        QcValue::String(s) => SavedValue::String(SavedString::new(s.clone())),
        QcValue::Entity(entity) => SavedValue::Entity(world.get::<Edict>(*entity).map(|e| e.0)),
        QcValue::Function(function) => SavedValue::Function(save_function(schema, function)?),
    })
}

/// Whether `value` is exactly the zero value of its type (so `-0.0` isn't zero).
fn is_zero(value: &QcValue, worldspawn: Entity) -> bool {
    match value {
        QcValue::Float(f) => f.to_bits() == 0,
        QcValue::Vector(v) => v.to_array().iter().all(|f| f.to_bits() == 0),
        QcValue::String(s) => s.is_null(),
        QcValue::Entity(entity) => *entity == worldspawn,
        QcValue::Function(function) => function.is_null(),
    }
}

fn save_function(schema: &ScriptSchema, function: &ScriptFn) -> Result<Option<String>, String> {
    if function.is_null() {
        return Ok(None);
    }

    // Functions are restored by name, so only functions that the script defines can be saved.
    let name = function.name();
    if schema.function(name) != Some(function) {
        return Err(format!("function {name} isn't defined by the script"));
    }

    Ok(Some(name.to_owned()))
}

/// Inserts the snapshot of the level that is saved: a [`SavedEdict`] on every edict, and the
/// [`SavedGlobals`] and [`SavedLevel`] resources.
fn snapshot(world: &mut World) -> Result<(), SaveError> {
    let session = world.get_resource::<Session>().ok_or(SaveError::NotRunning)?;
    if session.loading() || !world.contains_resource::<LevelState>() {
        return NotRunningSnafu.fail();
    }

    let registry = super::server_registry(world, session.server());
    let coop = registry.read_cvar::<f32>("coop").unwrap_or_default();
    let deathmatch = registry.read_cvar::<f32>("deathmatch").unwrap_or_default();
    let skill = registry.read_cvar::<f32>("skill").unwrap_or(1.);
    if session.persist.client_slots.connected_clients().count() > 1
        || coop != 0.
        || deathmatch != 0.
    {
        return MultiplayerSnafu.fail();
    }

    let Some(client) =
        session.persist.client_slots.get(0).and_then(|client| world.get::<Client>(client))
    else {
        return NotRunningSnafu.fail();
    };
    let Some(player) = client.entity() else {
        return NotRunningSnafu.fail();
    };
    let client = SavedClient {
        name: SavedString::from_bytes(client.name.as_ref()),
        color: client.color,
        spawn_params: client.spawn_params,
    };
    let serverflags = session.persist.serverflags;

    let tables = world.resource::<QcTables>().clone();
    let worldspawn = tables.worldspawn;
    let schema = world.get::<ScriptSchema>(worldspawn).cloned().ok_or(SaveError::NotRunning)?;

    let health = tables.fields.get(world, player, "health");
    if matches!(health, Ok(QcValue::Float(health)) if health <= 0.) {
        return DeadSnafu.fail();
    }

    let edicts = world.resource::<EdictTable>().iter().collect::<Vec<_>>();
    let mut snapshots = Vec::with_capacity(edicts.len());
    for (edict, entity) in edicts {
        let mut fields = Vec::with_capacity(tables.fields.fields().len());
        for field in tables.fields.fields() {
            let unsaveable = |reason: String| SaveError::Unsaveable {
                what: format!("field {} of edict {edict}", field.name),
                reason,
            };
            let value = tables
                .fields
                .get(world, entity, &field.name)
                .map_err(|e| unsaveable(e.to_string()))?;
            // Like Quake, only save the fields that aren't zero: edicts are zeroed when they're
            // restored.
            if is_zero(&value, worldspawn) {
                continue;
            }
            let value = save_value(world, &schema, &value).map_err(unsaveable)?;
            fields.push((field.name.clone(), value));
        }
        snapshots.push((entity, SavedEdict { edict, fields }));
    }

    let globals = save_globals(world, &tables, &schema)?;

    let level = world.resource::<LevelState>();
    let saved_level = SavedLevel {
        version: SAVE_VERSION,
        map_path: level.map_path.clone(),
        time: level.time,
        skill,
        serverflags,
        client,
        lightstyles: level.lightstyles.iter().cloned().map(SavedString::new).collect(),
        model_precache: level
            .model_precache
            .iter()
            .map(|s| s.to_string_lossy().unwrap_or_default().into_owned())
            .collect(),
        sound_precache: level
            .sound_precache
            .iter()
            .map(|s| s.to_string_lossy().unwrap_or_default().into_owned())
            .collect(),
        init: level.init.to_bytes(level.protocol()),
        protocol: Some(level.protocol().id().to_owned()),
        string_buffers: world.get::<QcStringBuffers>(worldspawn).cloned(),
    };

    for (entity, snapshot) in snapshots {
        world.entity_mut(entity).insert(snapshot);
    }
    world.insert_resource(SavedGlobals(globals));
    world.insert_resource(saved_level);

    Ok(())
}

/// The globals that the script marks as saved.
///
/// The globals that the `progs.dat` defines for itself are stored in the VM, so this needs to know
/// that the script is QuakeC.
fn save_globals(
    world: &World,
    tables: &QcTables,
    schema: &ScriptSchema,
) -> Result<Vec<(String, SavedValue)>, SaveError> {
    let context = level_vm(world, tables)
        .ok_or_else(|| SaveError::Moonshine { message: "the level's VM isn't loaded".into() })?;

    let mut out = Vec::new();
    for def in context.global_defs() {
        if !def.save {
            continue;
        }

        let name = def.name.to_string_lossy().unwrap_or_default().into_owned();
        let unsaveable =
            |reason: String| SaveError::Unsaveable { what: format!("global {name}"), reason };

        let value = if tables.globals.kind(&name).is_some() {
            let value = tables
                .globals
                .get(world, tables.worldspawn, &name)
                .map_err(|e| unsaveable(e.to_string()))?;
            save_value(world, schema, &value).map_err(unsaveable)?
        } else if is_vm_global(&context, &def) {
            match save_vm_global(world, &context, &def).map_err(unsaveable)? {
                Some(value) => value,
                None => continue,
            }
        } else {
            // A component of a vector stored by the engine, which is saved with the vector.
            continue;
        };

        out.push((name, value));
    }

    Ok(out)
}

/// Whether `def` is stored in the VM rather than by the engine.
fn is_vm_global(context: &QcVmContext, def: &GlobalDef) -> bool {
    context
        .vm_global_def(&def.name.to_string_lossy().unwrap_or_default())
        .is_some_and(|vm_def| vm_def.offset == def.offset)
}

/// The value of a global stored in the VM, or `None` if it has a type that isn't saved.
fn save_vm_global(
    world: &World,
    context: &QcVmContext,
    def: &GlobalDef,
) -> Result<Option<SavedValue>, String> {
    let vm = context.vm();
    let edict = |entity: Entity| world.get::<Edict>(entity).map(|e| e.0);

    let scalar = match def.type_ {
        VmType::Vector => {
            return vm
                .global_vector(def.offset)
                .map(|v| Some(SavedValue::Vector(v)))
                .map_err(|e| e.to_string());
        }
        VmType::Scalar(
            scalar @ (VmScalarType::Float
            | VmScalarType::String
            | VmScalarType::Entity
            | VmScalarType::Function),
        ) => scalar,
        // FTEQW allows pointers for some reason, but it doesn't load or save them and I
        // have no idea how it uses them. The QBJ3 source calls FTE's pointer support
        // "madness", and I'm inclined to agree. It only seems to be used for preventing
        // the CD track from restarting between levels?
        VmType::Scalar(_) => return Ok(None),
    };

    let value = vm.global(def.offset).map_err(|e| e.to_string())?;
    Ok(Some(match (scalar, value) {
        (VmScalarType::Float, qcvm::Value::Float(f)) => SavedValue::Float(f),
        (VmScalarType::Float, qcvm::Value::Void) => SavedValue::Float(0.),
        (VmScalarType::String, qcvm::Value::String(s)) => SavedValue::String(SavedString::new(s)),
        (VmScalarType::String, qcvm::Value::Void) => SavedValue::String(SavedString::Null),
        (VmScalarType::Entity, qcvm::Value::Entity(e)) => {
            SavedValue::Entity(edict(context.value_entity(e)))
        }
        (VmScalarType::Entity, qcvm::Value::Void) => SavedValue::Entity(Some(0)),
        (VmScalarType::Function, qcvm::Value::Function(Function::Index(FunctionIndex(0))))
        | (VmScalarType::Function, qcvm::Value::Void) => SavedValue::Function(None),
        (VmScalarType::Function, qcvm::Value::Function(Function::Index(FunctionIndex(i)))) => {
            let def = vm.functions().get_by_index(i).map_err(|e| e.to_string())?;
            SavedValue::Function(def.name.to_string_lossy().map(|s| s.into_owned()))
        }
        (VmScalarType::Function, qcvm::Value::Function(Function::Host(_))) => {
            return Err("host functions can't be saved".into());
        }
        (VmScalarType::Float | VmScalarType::String | VmScalarType::Entity, other)
        | (VmScalarType::Function, other) => {
            return Err(format!("unexpected value {other:?}"));
        }
        _ => return Ok(None),
    }))
}

// Loading

#[derive(Parser)]
#[command(name = "sv_load", about = "Load a saved game")]
struct LoadCmd {
    name: String,
}

/// A save that is being loaded, before its level starts loading.
#[derive(Resource)]
struct PendingLoad {
    save: Handle<SaveGame>,
    /// The server to load the save on.
    server: Entity,
    /// The caller of the `sv_load` command, which is told if loading fails.
    caller: Entity,
}

fn cmd_load(
    In((caller, LoadCmd { name })): In<(Entity, LoadCmd)>,
    world: &mut World,
) -> ExecResult {
    let Some(server) = registry_entity(world, caller).filter(|&e| world.get::<Server>(e).is_some())
    else {
        return "`sv_load` must be run on a server".into();
    };

    let path = match save_path(&name) {
        Ok(path) => path,
        Err(e) => return e.to_string().into(),
    };

    let asset_server = world.resource::<AssetServer>();
    let handle = asset_server.load::<SaveGame>(path.clone());
    // If the save is still loaded from earlier, it may have been overwritten since.
    if asset_server.is_loaded(&handle) {
        asset_server.reload(path.clone());
    }
    world.insert_resource(PendingLoad { save: handle, server, caller });

    format!("Loading game from {}...", path.display()).into()
}

/// Starts loading the level of the pending save once the save has loaded.
fn advance_pending_load(world: &mut World) {
    let Some((id, server, caller)) =
        world.get_resource::<PendingLoad>().map(|load| (load.save.id(), load.server, load.caller))
    else {
        return;
    };

    if let Some(bevy::asset::LoadState::Failed(e)) =
        world.resource::<AssetServer>().get_load_state(id)
    {
        let message = format!("Failed to load game: {e}");
        error!("{message}");
        world.write_message(ConsolePrint::line(caller, message));
        world.remove_resource::<PendingLoad>();
        return;
    }

    let Some(save) = world.resource_mut::<Assets<SaveGame>>().remove(id) else {
        return;
    };
    world.remove_resource::<PendingLoad>();

    let SavedLevel { map_path, client, serverflags, skill, .. } = save.level.clone();

    if let Err(e) = super::server_registry_mut(world, server).set_cvar("skill", skill.to_string()) {
        warn!("Failed to restore skill: {e}");
    }

    // A loaded game is a fresh session.
    super::end_session(world);

    let mut persist = SessionPersistent::new(super::MAX_CLIENTS);
    persist.serverflags = serverflags;
    if let Some(slot) = persist.client_slots.occupy(world, server, 0)
        && let Some(mut slot) = world.get_mut::<Client>(slot)
    {
        slot.name = QString::from(client.name.as_bytes().to_vec());
        slot.color = client.color;
        slot.state = ClientSlotState::Connecting;
        slot.spawn_params = client.spawn_params;
    }

    start_level(world, server, map_path, Some(persist));
    world.resource_mut::<super::PendingLevel>().restore = Some(save);
}

/// Loads saves as [`SaveGame`]s.
#[derive(TypePath)]
pub struct SaveGameLoader {
    type_registry: AppTypeRegistry,
}

impl FromWorld for SaveGameLoader {
    fn from_world(world: &mut World) -> Self {
        Self { type_registry: world.resource::<AppTypeRegistry>().clone() }
    }
}

impl AssetLoader for SaveGameLoader {
    type Asset = SaveGame;
    type Settings = ();
    type Error = SaveLoadError;

    async fn load(
        &self,
        reader: &mut dyn Reader,
        _settings: &(),
        load_context: &mut LoadContext<'_>,
    ) -> Result<SaveGame, SaveLoadError> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.map_err(|source| SaveLoadError::Read { source })?;

        let mut deserializer = ron::de::Deserializer::from_bytes(&bytes)
            .map_err(|source| SaveLoadError::Parse { source })?;
        let world = WorldDeserializer {
            type_registry: &self.type_registry.read(),
            load_from_path: load_context,
        }
        .deserialize(&mut deserializer)
        .map_err(|e| SaveLoadError::Parse { source: deserializer.span_error(e) })?;

        let level = world
            .resources
            .iter()
            .find_map(|resource| resource.try_downcast_ref::<SavedLevel>())
            .cloned()
            .ok_or(SaveLoadError::MissingLevel)?;
        if level.version != SAVE_VERSION {
            return VersionSnafu { found: level.version }.fail();
        }

        Ok(SaveGame { level, world })
    }

    fn extensions(&self) -> &[&str] {
        &[SAVE_EXTENSION]
    }
}

/// Restores a save into the level that has just been created for it, instead of spawning the
/// map's entities.
///
/// The level's VM, worldspawn, [`QcTables`], [`EdictTable`], [`LevelState`] and collision have to
/// exist already.
pub(super) fn restore(world: &mut World, save: SaveGame) -> anyhow::Result<()> {
    let SaveGame { level: saved_level, world: saved_world } = save;

    world.trigger_load(LoadWorld::<SaveFilter>::new(
        LoadInput::World(saved_world),
        Default::default(),
    ));
    // `moonshine-save` loads in a command.
    world.flush();

    let tables = world.resource::<QcTables>().clone();
    let worldspawn = tables.worldspawn;
    let schema = world
        .get::<ScriptSchema>(worldspawn)
        .cloned()
        .ok_or_else(|| anyhow::format_err!("The level's script isn't loaded"))?;

    // First allocate every edict, so that entity references can be resolved.
    let loaded = world
        .query::<(Entity, &SavedEdict)>()
        .iter(world)
        .map(|(entity, saved)| (entity, saved.edict))
        .collect::<Vec<_>>();
    if loaded.is_empty() {
        anyhow::bail!("Failed to load the save's entities (see the log)");
    }

    let max_edicts = world.resource::<LevelState>().protocol().limits().max_edicts;
    if let Some(&(_, edict)) = loaded.iter().find(|(_, edict)| *edict as usize >= max_edicts) {
        anyhow::bail!(
            "Edict {edict} is in the save, but the protocol only allows {max_edicts} edicts"
        );
    }

    let mut edicts = EntityHashMap::default();
    for &(entity, edict) in &loaded {
        if edict == 0 {
            edicts.insert(entity, worldspawn);
            continue;
        }

        if world.resource::<EdictTable>().get(edict).is_some() {
            anyhow::bail!("Edict {edict} is in the save twice");
        }
        world.entity_mut(entity).insert((
            super::qc::fields::qc_entity_bundle(worldspawn, edict),
            bevy_mod_scripting_qcvm::QcOwnedBy(worldspawn),
        ));
        world.resource_mut::<EdictTable>().occupy(edict, entity);
        edicts.insert(entity, entity);
    }

    for (entity, _) in &loaded {
        let saved = world.entity_mut(*entity).take::<SavedEdict>().expect("Queried above");
        let target = edicts[entity];
        for (name, value) in &saved.fields {
            let Some(value) = restore_value(world, &schema, worldspawn, value) else {
                warn!("Can't restore field {name} of edict {}", saved.edict);
                continue;
            };
            if let Err(e) = tables.fields.set(world, target, name, value) {
                warn!("Can't restore field {name} of edict {}: {e}", saved.edict);
            }
        }
        if *entity != target {
            // The snapshot of worldspawn was loaded into its own entity.
            world.despawn(*entity);
        }
    }

    let globals = world.remove_resource::<SavedGlobals>().unwrap_or_default();
    world.remove_resource::<SavedLevel>();
    restore_globals(world, &tables, &schema, &globals)?;

    {
        let mut level = world.resource_mut::<LevelState>();
        level.time = saved_level.time;
        level.lightstyles = saved_level.lightstyles.iter().map(SavedString::to_qc).collect();
        let max_models = level.model_precache.max_entries();
        let max_sounds = level.sound_precache.max_entries();
        level.model_precache = restore_precache(&saved_level.model_precache, max_models);
        level.sound_precache = restore_precache(&saved_level.sound_precache, max_sounds);
    }
    for index in 1..=world.resource::<LevelState>().model_count() {
        super::load_brush_model(world, index);
    }
    let init_protocol = saved_level.protocol.as_deref().unwrap_or(NETQUAKE.id());
    let init_protocol = world.resource::<NetProtocols>().get(init_protocol).ok_or_else(|| {
        anyhow::anyhow!("The save's messages use an unknown protocol, \"{init_protocol}\"")
    })?;
    world.resource_mut::<LevelState>().init = restore_messages(&saved_level.init, init_protocol);
    if let Some(buffers) = saved_level.string_buffers {
        world.entity_mut(worldspawn).insert(buffers);
    }

    // Link every entity, without touching triggers, as `ED_LoadFromFile` does when loading saves.
    let linked = world.resource::<EdictTable>().range(1..).collect::<Vec<_>>();
    let mut ctx = super::ServerCtx::new(world);
    for (edict, entity) in linked {
        if let Err(e) = ctx.link_raw(entity) {
            warn!("Failed to link edict {edict}: {e}");
        }
    }

    Ok(())
}

/// Decodes messages saved by [`snapshot`], so that they can be sent with the current protocol.
///
/// Anything that can't be decoded is kept as raw bytes.
fn restore_messages(mut bytes: &[u8], protocol: &'static dyn NetProtocol) -> ServerMessageBuf {
    let mut decoder = ServerCmdDecoder::new(protocol);
    let mut messages = ServerMessageBuf::new();
    loop {
        let remaining = bytes;
        match decoder.decode(&mut bytes) {
            Ok(Some(cmd)) => messages.push(cmd),
            Ok(None) => break,
            Err(e) => {
                warn!("Can't decode saved sign-on messages, sending them as they are: {e}");
                messages.extend_raw(remaining);
                break;
            }
        }
    }
    messages
}

fn restore_precache(names: &[String], max_entries: usize) -> Precache {
    let mut precache = Precache::new(max_entries);
    for name in names {
        if let Err(e) = precache.precache(&name[..]) {
            error!("{e}");
        }
    }
    precache
}

/// Converts a saved value back, or returns `None` if it refers to a function that the script
/// doesn't define.
fn restore_value(
    world: &World,
    schema: &ScriptSchema,
    worldspawn: Entity,
    value: &SavedValue,
) -> Option<QcValue> {
    Some(match value {
        SavedValue::Float(f) => QcValue::Float(*f),
        SavedValue::Vector(v) => QcValue::Vector(*v),
        SavedValue::String(s) => QcValue::String(s.to_qc()),
        SavedValue::Entity(edict) => QcValue::Entity(restore_entity(world, worldspawn, *edict)),
        SavedValue::Function(None) => QcValue::Function(ScriptFn::NULL),
        SavedValue::Function(Some(name)) => QcValue::Function(schema.function(name)?.clone()),
    })
}

fn restore_entity(world: &World, worldspawn: Entity, edict: Option<u16>) -> Entity {
    // References to removed entities can't be restored, so they become `world`.
    edict.and_then(|edict| world.resource::<EdictTable>().get(edict)).unwrap_or(worldspawn)
}

fn restore_globals(
    world: &mut World,
    tables: &QcTables,
    schema: &ScriptSchema,
    globals: &SavedGlobals,
) -> anyhow::Result<()> {
    let context = level_vm(world, tables)
        .ok_or_else(|| anyhow::format_err!("The level's VM isn't loaded"))?;
    let worldspawn = tables.worldspawn;

    for (name, value) in &globals.0 {
        if tables.globals.kind(name).is_some() {
            let Some(value) = restore_value(world, schema, worldspawn, value) else {
                warn!("Can't restore global {name}");
                continue;
            };
            if let Err(e) = tables.globals.set(world, worldspawn, name, value) {
                warn!("Can't restore global {name}: {e}");
            }
            continue;
        }

        let Some(def) = context.vm_global_def(name) else {
            warn!("The script doesn't define the saved global {name}");
            continue;
        };

        let vm_value = match value {
            SavedValue::Float(f) => qcvm::Value::Float(*f),
            SavedValue::Vector(v) => qcvm::Value::Vector(*v),
            SavedValue::String(s) => qcvm::Value::String(s.to_qc()),
            SavedValue::Entity(edict) => {
                context.entity_value(restore_entity(world, worldspawn, *edict))
            }
            SavedValue::Function(None) => {
                qcvm::Value::Function(Function::Index(FunctionIndex::NULL))
            }
            SavedValue::Function(Some(function)) => {
                let index = context
                    .vm()
                    .functions()
                    .get_by_name(&QcString::from_str(function))
                    .ok()
                    .map(|def| def.index);
                let Some(index) = index else {
                    warn!("Can't restore global {name}: the script doesn't define {function}");
                    continue;
                };
                qcvm::Value::Function(Function::Index(FunctionIndex(index)))
            }
        };

        if let Err(e) = context.vm().set_global(def.offset, vm_value) {
            warn!("Can't restore global {name}: {e}");
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_round_trip() {
        for s in [
            QcString::NULL,
            QcString::from(""),
            QcString::from("hello"),
            QcString::from_bytes(&[0xff, b'a']),
        ] {
            let saved = SavedString::new(s.clone());
            let ron = ron::to_string(&saved).unwrap();
            let back: SavedString = ron::from_str(&ron).unwrap();
            assert_eq!(back, saved);
            let back = back.to_qc();
            assert_eq!(back.is_null(), s.is_null(), "{s:?}");
            assert_eq!(back.as_bytes(), s.as_bytes());
        }
        assert_eq!(SavedString::new(QcString::from("hi")), SavedString::Text("hi".into()));
    }

    #[test]
    fn edicts_round_trip() {
        let edict = SavedEdict {
            edict: 3,
            fields: vec![
                ("health".into(), SavedValue::Float(100.)),
                ("origin".into(), SavedValue::Vector(Vec3::new(1., 2., 3.))),
                ("model".into(), SavedValue::String(SavedString::Null)),
                ("enemy".into(), SavedValue::Entity(Some(1))),
                ("goalentity".into(), SavedValue::Entity(None)),
                ("think".into(), SavedValue::Function(Some("monster_think".into()))),
                ("touch".into(), SavedValue::Function(None)),
            ],
        };
        let ron = ron::to_string(&edict).unwrap();
        assert_eq!(ron::from_str::<SavedEdict>(&ron).unwrap(), edict);
    }

    #[test]
    fn pending_save_needs_a_capture() {
        let mut world = World::new();
        world.init_resource::<SaveWrites>();
        let caller = world.spawn_empty().id();
        assert!(matches!(save_pending(&mut world, caller, "x"), Err(SaveError::NoPendingSave)));
    }

    #[test]
    fn save_command_arguments() {
        let parse = |args: &[&str]| {
            SaveCmd::try_parse_from(std::iter::once("sv_save").chain(args.iter().copied()))
        };
        assert!(matches!(parse(&[]), Ok(SaveCmd { name: None, pending: false })));
        assert!(matches!(parse(&["a"]), Ok(SaveCmd { name: Some(_), pending: false })));
        assert!(matches!(parse(&["--pending", "a"]), Ok(SaveCmd { name: Some(_), pending: true })));
        assert!(parse(&["--pending"]).is_err());
    }

    #[test]
    fn save_names_are_checked() {
        assert_eq!(save_path("quick").unwrap(), Path::new("saves/quick.sav"));
        assert_eq!(save_path("s1.sav").unwrap(), Path::new("saves/s1.sav"));
        for name in ["", "..", "../x", "a/b", "a\\b", ".hidden", "c:x"] {
            assert!(save_path(name).is_err(), "{name:?}");
        }
    }
}
