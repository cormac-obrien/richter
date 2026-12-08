//! Infrastructure shared by every QuakeC VM: the server's `progs.dat` (SSQC) and the client's
//! `csprogs.dat` (CSQC).
//!
//! Each VM is a `progs.dat` attached to its own worldspawn entity, configured with a
//! [`QcVmConfig`] (its defs and builtin namespace) and a [`QcStorage`] (where its fields and
//! globals live). Entities belong to a single VM through the [`QcOwnedBy`] relationship, and VMs
//! can never access each other's entities, even when they run in the same world (as with a listen
//! server).
//!
//! Builtins that both SSQC and CSQC have and that don't depend on which side they run on are
//! registered in both VMs' namespaces by [`core_builtins::core_builtins`], and engine extensions are
//! added to each VM by [`extension`].
//!
//! [`QcVmConfig`]: bevy_mod_scripting_qcvm::QcVmConfig
//! [`QcOwnedBy`]: bevy_mod_scripting_qcvm::QcOwnedBy

pub mod core_builtins;
pub mod ext;
pub mod extension;
pub mod storage;
pub mod stub;
pub mod text;
mod value;

use std::{fmt, sync::Arc};

use bevy::prelude::*;
use bevy_mod_commands::{CvarValue, Registry, registry_entity};
use bevy_mod_scripting::bindings::{
    AppScriptFunctionRegistry, InteropError, MagicFunctions, ReflectReference, ThreadWorldContainer,
};
use bevy_mod_scripting_qcvm::{QcField, QcString, qcvm::Type};

use crate::common::{
    console::{LocalClientReplicatedCvars, LocalServerReplicatedCvars},
    script::{self, ScriptSchema},
};

pub use self::{
    storage::{QcComponentIds, QcHandle, QcStorage, QcStorageImpl},
    value::QcValue,
};

/// The description of cvars created by QuakeC, like FTEQW's. This is how cvars that the engine
/// created are told apart from QuakeC's.
pub const QC_CREATED_HELP: &str = "cvar created by QuakeC";

/// The namespace that the server's builtins are registered in.
pub struct SsqcBuiltins;

/// The namespace that the client's CSQC builtins are registered in.
pub struct CsqcBuiltins;

/// Whether fields and globals can have type `ty`: true for floats, vectors, strings, entities
/// and functions.
pub fn is_storable(ty: Type) -> bool {
    matches!(ty, Type::Float | Type::Vector | Type::String | Type::Entity | Type::Function)
}

/// A QuakeC runtime error, e.g. from a builtin.
pub fn qc_error(msg: impl fmt::Display) -> InteropError {
    InteropError::external_boxed(msg.to_string().into())
}

/// Sets up `bevy_mod_scripting` to run QuakeC. This is added by both the server and the client,
/// so use [`add_core_plugin`] rather than adding it directly.
pub struct SeismonQcCorePlugin;

impl Plugin for SeismonQcCorePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(bevy_mod_scripting::core::BMSScriptingInfrastructurePlugin::default())
            .add_plugins(script::qc::scripting_plugin())
            .register_type::<QcString>()
            .register_type::<QcField>();

        let ids = QcComponentIds::new(app.world_mut());
        app.insert_resource(ids);

        let mut registry =
            app.world_mut().get_resource_or_init::<AppScriptFunctionRegistry>().clone();
        let mut registry = registry.write();
        registry.magic_functions = MagicFunctions { get: storage::qc_get, set: storage::qc_set };
    }
}

/// Adds [`SeismonQcCorePlugin`] if it hasn't been added yet.
pub fn add_core_plugin(app: &mut App) {
    if !app.is_plugin_added::<SeismonQcCorePlugin>() {
        app.add_plugins(SeismonQcCorePlugin);
    }
}

/// Access to the world from a builtin, through the storage of the VM that called it.
pub struct QcVmCtx<'w> {
    pub world: &'w mut World,
    /// The calling VM's worldspawn, which QuakeC calls `world`.
    pub root: Entity,
    pub storage: Arc<dyn QcStorageImpl>,
}

impl QcVmCtx<'_> {
    /// A reference to `entity` to return to QuakeC.
    pub fn entity_ref(&self, entity: Entity) -> ReflectReference {
        storage::entity_ref(self.world.resource::<QcComponentIds>(), entity)
    }

    /// Looks up the entity field named `name`.
    pub fn field(&self, name: &str) -> Result<QcHandle, InteropError> {
        self.storage.field(self.world, name).ok_or_else(|| storage::no_such_field(name))
    }

    fn global(&self, name: &str) -> Result<QcHandle, InteropError> {
        self.storage.global(self.world, name).ok_or_else(|| storage::no_such_field(name))
    }

    pub fn get_global(&self, name: &str) -> Result<QcValue, InteropError> {
        self.storage.get_global(self.world, self.global(name)?)
    }

    pub fn set_global(&mut self, name: &str, value: QcValue) -> Result<(), InteropError> {
        let global = self.global(name)?;
        self.storage.set_global(self.world, global, value)
    }

    pub fn get_field(&self, entity: Entity, name: &str) -> Result<QcValue, InteropError> {
        self.storage.get_field(self.world, entity, self.field(name)?)
    }

    pub fn set_field(
        &mut self,
        entity: Entity,
        name: &str,
        value: QcValue,
    ) -> Result<(), InteropError> {
        let field = self.field(name)?;
        self.storage.set_field(self.world, entity, field, value)
    }

    /// The entity whose console this VM belongs to: the parent of its root (e.g. the server, for
    /// the server's VM). Commands run by the VM (e.g. `localcmd`) are queued on it, and its cvars
    /// are read from its registry.
    pub fn console(&self) -> Result<Entity, InteropError> {
        self.world
            .get::<ChildOf>(self.root)
            .map(ChildOf::parent)
            .ok_or_else(|| qc_error(format!("The VM of {} has no console", self.root)))
    }

    /// The registry of this VM's [console](Self::console).
    pub fn registry(&self) -> Result<&Registry, InteropError> {
        let console = self.console()?;
        registry_entity(self.world, console)
            .and_then(|registry| self.world.get::<Registry>(registry))
            .ok_or_else(|| qc_error(format!("The console {console} has no registry")))
    }

    /// The registry of this VM's [console](Self::console).
    pub fn registry_mut(&mut self) -> Result<Mut<'_, Registry>, InteropError> {
        let console = self.console()?;
        let registry = registry_entity(self.world, console)
            .ok_or_else(|| qc_error(format!("The console {console} has no registry")))?;
        Ok(self.world.get_mut::<Registry>(registry).expect("Checked by `registry_entity`"))
    }

    /// The local client's cvars, if this VM's console is a local server (see
    /// [`LocalClientReplicatedCvars`]). Cvars that the VM's own registry doesn't have are set on
    /// this instead.
    pub fn local_client_replicated_cvars_mut(
        &mut self,
    ) -> Option<Mut<'_, LocalClientReplicatedCvars>> {
        let registry = registry_entity(self.world, self.console().ok()?)?;
        self.world.get_mut::<LocalClientReplicatedCvars>(registry)
    }

    /// The value of a cvar that this VM's own registry doesn't have, from the copy of another
    /// console's cvars: the local client's on the local server (see
    /// [`LocalClientReplicatedCvars`]), or the local server's on the local client (see
    /// [`LocalServerReplicatedCvars`]).
    pub fn fallback_cvar(&self, name: &str) -> Option<&CvarValue> {
        let registry = self.world.entity(registry_entity(self.world, self.console().ok()?)?);
        registry
            .get::<LocalClientReplicatedCvars>()
            .and_then(|local_client| local_client.get(name))
            .or_else(|| registry.get::<LocalServerReplicatedCvars>()?.get(name))
    }

    /// What the calling VM's script defines.
    pub fn schema(&self) -> Result<&ScriptSchema, InteropError> {
        self.world
            .get::<ScriptSchema>(self.root)
            .ok_or_else(|| qc_error(format!("The VM of {} isn't loaded", self.root)))
    }

    /// The entity in the global named `name`.
    pub fn entity_global(&self, name: &str) -> Result<Entity, InteropError> {
        match self.get_global(name)? {
            QcValue::Entity(e) => Ok(e),
            other => Err(qc_error(format!("Global {name} is not an entity: {other:?}"))),
        }
    }
}

/// Runs `f` with exclusive access to the world, for the VM that is running the current builtin.
pub fn with_vm_ctx<O>(
    f: impl FnOnce(&mut QcVmCtx<'_>) -> Result<O, InteropError>,
) -> Result<O, InteropError> {
    let root = script::current_root().ok_or_else(|| qc_error("No script is running"))?;
    let thread_ctx = ThreadWorldContainer::try_get_context()?;
    thread_ctx.world.with_world_mut_access_and_then(|world| {
        let storage = world
            .get::<QcStorage>(root)
            .ok_or_else(|| qc_error(format!("The QuakeC VM of {root} has no storage")))?
            .0
            .clone();
        f(&mut QcVmCtx { world, root, storage })
    })
}
