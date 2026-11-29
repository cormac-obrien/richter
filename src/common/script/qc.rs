//! Loading QuakeC (`progs.dat` and `csprogs.dat`) VMs.
//!
//! This is the only part of the engine that knows that the game's scripts are QuakeC: it spawns
//! the root entity that a `progs.dat` is attached to (with the [`QcVmConfig`] that
//! `bevy_mod_scripting_qcvm` loads it with), and makes the [`ScriptSchema`] from the loaded VM.
//! Once a VM is loaded, everything goes through `bevy_mod_scripting`'s language-agnostic APIs
//! (see [`super`]).

use bevy::prelude::*;
use bevy_mod_scripting::{
    asset::ScriptAsset,
    bindings::{InteropError, ScriptValue, ThreadWorldContainer},
    core::{ConfigureScriptPlugin, script::ScriptComponent},
    script::ScriptAttachment,
};
use bevy_mod_scripting_qcvm::{
    QcScriptingPlugin, QcVmConfig, QcVmContext, QcWorldspawn,
    qcvm::{self, Type},
};
use hashbrown::HashMap;

use super::{ScriptFn, ScriptSchema, ScriptVar};
use crate::common::qc::{QcValue, is_storable, qc_error};

/// The `bevy_mod_scripting` plugin for QuakeC, set up to make the [`ScriptSchema`] of each VM.
pub fn scripting_plugin() -> QcScriptingPlugin {
    QcScriptingPlugin::default().add_context_initializer(insert_schema)
}

/// Spawns the root of a QuakeC VM, with `progs` attached to it. The VM is loaded once the root has
/// a [`ScriptSchema`] (see [`super`]); `bevy_mod_scripting` reports errors if it fails to load.
///
/// `bundle` is anything else that the root needs, e.g. its `Name` and [`QcStorage`] (if the
/// storage doesn't depend on the [`ScriptSchema`]).
///
/// [`QcStorage`]: crate::common::qc::QcStorage
pub fn spawn_vm(
    world: &mut World,
    progs: Handle<ScriptAsset>,
    config: QcVmConfig,
    bundle: impl Bundle,
) -> Entity {
    world.spawn((QcWorldspawn, config, bundle, ScriptComponent(vec![progs]))).id()
}

/// The CRC in the header of a `progs.dat`, which says which defs it was compiled against.
pub fn progs_crc(bytes: &[u8]) -> Option<i32> {
    Some(i32::from_le_bytes(bytes.get(4..8)?.try_into().ok()?))
}

/// Makes the [`ScriptSchema`] of a VM that has just been loaded (or reloaded), and inserts it on
/// its root.
fn insert_schema(
    _attachment: &ScriptAttachment,
    context: &mut QcVmContext,
) -> Result<(), InteropError> {
    let schema = schema(context)?;
    let root = context.worldspawn;
    ThreadWorldContainer::try_get_context()?.world.with_world_mut_access(|world| {
        match world.get_entity_mut(root) {
            Ok(mut entity) => {
                entity.insert(schema);
                Ok(())
            }
            Err(_) => Err(qc_error(format!("The root of the QuakeC VM, {root}, doesn't exist"))),
        }
    })?
}

fn schema(context: &QcVmContext) -> Result<ScriptSchema, InteropError> {
    let vm = context.vm();

    let mut functions = HashMap::new();
    for def in vm.functions().iter() {
        if def.index == 0 {
            continue;
        }
        let ScriptValue::Function(function) = context.function_value(def.index)? else {
            continue;
        };
        functions
            .entry(def.name.to_string_lossy().unwrap_or_default().into_owned())
            .or_insert(ScriptFn::new(function));
    }

    let fields = vm
        .field_defs()
        .iter()
        .filter_map(|def| {
            let ty = Type::try_from(def.type_).ok()?;
            Some(ScriptVar {
                name: def.name.to_string_lossy()?.into_owned(),
                offset: def.offset,
                ty,
            })
        })
        .collect::<Vec<_>>();

    // The globals in the defs are at fixed addresses (even if the `progs.dat` has no defs for
    // them), and the host globals are wherever the `progs.dat` put them.
    let mut globals = context
        .defs
        .globals()
        .into_iter()
        .map(|info| {
            (info.name.to_owned(), info.offset, info.type_, info.vector_root == info.offset)
        })
        .chain(context.host_globals().into_iter().map(|global| {
            let is_component = global.type_ == Type::Float
                && context.host_globals().iter().any(|other| {
                    other.type_ == Type::Vector
                        && (other.offset..other.offset + 3).contains(&global.offset)
                });
            (global.name, global.offset, global.type_, !is_component)
        }))
        .filter(|&(_, _, ty, _)| is_storable(ty))
        .collect::<Vec<_>>();
    globals.sort_by_key(|&(_, offset, ty, _)| (offset, ty != Type::Vector));

    let initial_globals = globals
        .iter()
        .filter(|&&(_, _, _, is_root)| is_root)
        .filter_map(|(name, offset, ty, _)| {
            Some((name.clone(), initial_value(context, *offset, *ty)?))
        })
        .collect();

    Ok(ScriptSchema {
        functions,
        fields,
        globals: globals
            .into_iter()
            .map(|(name, offset, ty, _)| ScriptVar { name, offset, ty })
            .collect(),
        initial_globals,
    })
}

/// The initial value of the global at `offset` from the `progs.dat`.
fn initial_value(context: &QcVmContext, offset: u16, ty: Type) -> Option<QcValue> {
    let world = context.worldspawn;
    let value = match ty {
        Type::Vector => {
            return context.initial_global_vector(offset).ok().map(QcValue::Vector);
        }
        _ => context.initial_global(offset).ok()?,
    };

    Some(match value {
        qcvm::Value::Float(f) => QcValue::Float(f),
        qcvm::Value::Vector(v) => QcValue::Vector(v.to_array().into()),
        qcvm::Value::String(s) => QcValue::String(s),
        // Entities can only be initialised to world.
        qcvm::Value::Entity(_) => QcValue::Entity(world),
        qcvm::Value::Function(qcvm::Function::Index(index)) => {
            match context.function_value(index.0).ok()? {
                ScriptValue::Function(function) => QcValue::Function(ScriptFn::new(function)),
                _ => QcValue::Function(ScriptFn::NULL),
            }
        }
        // The progs can only initialise globals to their own functions.
        qcvm::Value::Function(qcvm::Function::Host(_)) | qcvm::Value::Field(_) => return None,
        qcvm::Value::Void => QcValue::zero(ty, world)?,
    })
}
