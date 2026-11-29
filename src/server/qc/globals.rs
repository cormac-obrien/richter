//! QuakeC globals defined by `progdefs.h`, which are stored on worldspawn in [`QcGlobals`].
//!
//! Globals defined by the `progs.dat` itself (e.g. `newmis`) are stored in the VM, and the engine
//! never uses them.

use bevy::prelude::*;
use bevy_mod_scripting_qcvm::{QcString, qcvm::Type};
use hashbrown::HashMap;

use crate::{
    common::{qc::QcHandle, script::ScriptSchema},
    server::{
        limit_vec3,
        qc::fields::{Accessor, FieldError, QcValue, qc_components, type_mismatch},
    },
};

qc_components! {
    PROGDEFS_GLOBAL_ACCESSORS;

    /// The globals defined by `progdefs.h`.
    QcGlobals {
        self_: E = "self",
        other: E = "other",
        world: E = "world",
        time: F = "time",
        frametime: F = "frametime",
        force_retouch: F = "force_retouch",
        mapname: S = "mapname",
        deathmatch: F = "deathmatch",
        coop: F = "coop",
        teamplay: F = "teamplay",
        serverflags: F = "serverflags",
        total_secrets: F = "total_secrets",
        total_monsters: F = "total_monsters",
        found_secrets: F = "found_secrets",
        killed_monsters: F = "killed_monsters",
        parm1: F = "parm1",
        parm2: F = "parm2",
        parm3: F = "parm3",
        parm4: F = "parm4",
        parm5: F = "parm5",
        parm6: F = "parm6",
        parm7: F = "parm7",
        parm8: F = "parm8",
        parm9: F = "parm9",
        parm10: F = "parm10",
        parm11: F = "parm11",
        parm12: F = "parm12",
        parm13: F = "parm13",
        parm14: F = "parm14",
        parm15: F = "parm15",
        parm16: F = "parm16",
        v_forward: V = "v_forward",
        v_up: V = "v_up",
        v_right: V = "v_right",
        trace_allsolid: F = "trace_allsolid",
        trace_startsolid: F = "trace_startsolid",
        trace_fraction: F = "trace_fraction",
        trace_endpos: V = "trace_endpos",
        trace_plane_normal: V = "trace_plane_normal",
        trace_plane_dist: F = "trace_plane_dist",
        trace_ent: E = "trace_ent",
        trace_inopen: F = "trace_inopen",
        trace_inwater: F = "trace_inwater",
        msg_entity: E = "msg_entity",
        main: Fn = "main",
        start_frame: Fn = "StartFrame",
        player_pre_think: Fn = "PlayerPreThink",
        player_post_think: Fn = "PlayerPostThink",
        client_kill: Fn = "ClientKill",
        client_connect: Fn = "ClientConnect",
        put_client_in_server: Fn = "PutClientInServer",
        client_disconnect: Fn = "ClientDisconnect",
        set_new_parms: Fn = "SetNewParms",
        set_change_parms: Fn = "SetChangeParms",
    }
}

impl QcGlobals {
    /// The spawn parameters, `parm1` to `parm16`.
    pub fn parms(&self) -> [f32; 16] {
        [
            self.parm1,
            self.parm2,
            self.parm3,
            self.parm4,
            self.parm5,
            self.parm6,
            self.parm7,
            self.parm8,
            self.parm9,
            self.parm10,
            self.parm11,
            self.parm12,
            self.parm13,
            self.parm14,
            self.parm15,
            self.parm16,
        ]
    }

    pub fn set_parms(&mut self, parms: [f32; 16]) {
        [
            self.parm1,
            self.parm2,
            self.parm3,
            self.parm4,
            self.parm5,
            self.parm6,
            self.parm7,
            self.parm8,
            self.parm9,
            self.parm10,
            self.parm11,
            self.parm12,
            self.parm13,
            self.parm14,
            self.parm15,
            self.parm16,
        ] = parms;
    }
}

/// Accessors for the globals in [`QcGlobals`], by name.
pub struct QcGlobalTable {
    /// Indices into [`PROGDEFS_GLOBAL_ACCESSORS`], which [`QcHandle`]s also are.
    by_name: HashMap<&'static str, u32>,
}

impl Default for QcGlobalTable {
    fn default() -> Self {
        let by_name = PROGDEFS_GLOBAL_ACCESSORS
            .iter()
            .enumerate()
            .map(|(index, &(name, _))| (name, index as u32))
            .collect();
        Self { by_name }
    }
}

impl QcGlobalTable {
    /// Looks up the global named `name`.
    pub fn handle(&self, name: &str) -> Option<QcHandle> {
        let &index = self.by_name.get(name)?;
        Some(QcHandle { kind: PROGDEFS_GLOBAL_ACCESSORS[index as usize].1.kind, index })
    }

    /// The type of the global named `name`.
    pub fn kind(&self, name: &str) -> Option<Type> {
        self.handle(name).map(|handle| handle.kind)
    }

    fn handle_or_err(&self, name: &str) -> Result<QcHandle, FieldError> {
        self.handle(name).ok_or_else(|| FieldError::NoSuchField { name: name.to_owned() })
    }

    fn accessor(&self, handle: QcHandle) -> Result<Accessor, FieldError> {
        PROGDEFS_GLOBAL_ACCESSORS
            .get(handle.index as usize)
            .map(|&(_, accessor)| accessor)
            .ok_or_else(|| FieldError::NoSuchField { name: format!("#{}", handle.index) })
    }

    pub fn get(
        &self,
        world: &World,
        worldspawn: Entity,
        name: &str,
    ) -> Result<QcValue, FieldError> {
        self.get_by(world, worldspawn, self.handle_or_err(name)?)
    }

    pub fn get_by(
        &self,
        world: &World,
        worldspawn: Entity,
        handle: QcHandle,
    ) -> Result<QcValue, FieldError> {
        (self.accessor(handle)?.get)(world, worldspawn)
            .ok_or(FieldError::NoEntity { entity: worldspawn })
    }

    pub fn set(
        &self,
        world: &mut World,
        worldspawn: Entity,
        name: &str,
        value: QcValue,
    ) -> Result<(), FieldError> {
        self.set_by(world, worldspawn, self.handle_or_err(name)?, value)
    }

    pub fn set_by(
        &self,
        world: &mut World,
        worldspawn: Entity,
        handle: QcHandle,
        value: QcValue,
    ) -> Result<(), FieldError> {
        (self.accessor(handle)?.set)(world, worldspawn, value)
    }
}

/// Initialises the globals on `worldspawn` from the script's initial values (e.g. so that
/// `StartFrame` refers to the right function).
pub fn init_globals(
    world: &mut World,
    schema: &ScriptSchema,
    worldspawn: Entity,
    table: &QcGlobalTable,
) {
    for (name, value) in &schema.initial_globals {
        // The script's own globals aren't stored by the engine.
        if table.handle(name).is_none() {
            continue;
        }
        if let Err(e) = table.set(world, worldspawn, name, value.clone()) {
            error!("Failed to initialise global {name}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy_mod_scripting_qcvm::qcvm::{Address as _, strum::VariantArray as _};
    use qcvm_defs_quake1::GlobalAddr;

    use super::*;

    #[test]
    fn every_progdefs_global_has_an_accessor() {
        let table = QcGlobalTable::default();
        for addr in GlobalAddr::VARIANTS {
            assert!(table.handle(addr.name()).is_some(), "No accessor for {}", addr.name());
        }
        assert_eq!(table.by_name.len(), GlobalAddr::VARIANTS.len());
    }
}
