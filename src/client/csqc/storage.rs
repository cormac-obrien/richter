//! Where CSQC's fields, globals and entities are stored.
//!
//! CSQC entities only have the components here (never the server's), and belong to the CSQC VM
//! through [`QcOwnedBy`], so the server can't see them even on a listen server.
//!
//! Fields and globals are stored by offset: [`CsqcGlobals`] on the CSQC worldspawn and
//! [`CsqcFields`] on each entity. Vectors are stored as three floats, so that vectors and their
//! `_x` etc. components alias like they do in Quake. The engine reads the fields it needs through
//! [`CsqcHotFields`].
//!
//! The globals stored here are those in the defs (`progdefs.q1`), and the engine extension globals
//! that FTEQW defines for CSQC (e.g. `player_localentnum`, see [`super::HOST_GLOBALS`]). The
//! `csprogs.dat`'s other globals are its own, and the engine never uses them.

use std::sync::Arc;

use bevy::prelude::*;
use bevy_mod_scripting::bindings::InteropError;
use bevy_mod_scripting_qcvm::{QcEntity, QcOwnedBy, QcString, qcvm::Type};
use hashbrown::HashMap;

use crate::{
    common::{
        qc::{
            QcStorage, QcStorageImpl, QcValue, is_storable, qc_error,
            storage::{QcHandle, no_such_field},
        },
        script::{ScriptFn, ScriptSchema},
    },
    server::qc::format_value,
};

/// The fields of a CSQC entity, by offset.
#[derive(Component, Debug, Clone)]
pub struct CsqcFields(pub Vec<QcValue>);

/// The globals of the CSQC VM that the engine stores (see [`super::HOST_GLOBALS`]), by offset.
/// This is on the CSQC worldspawn.
#[derive(Component, Debug, Clone)]
pub struct CsqcGlobals(pub Vec<QcValue>);

/// The edict number of a CSQC entity. Worldspawn is 0.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CsqcEdict(pub usize);

/// The entities of the CSQC VM by edict number, on the CSQC worldspawn.
#[derive(Component, Debug, Default)]
pub struct CsqcEdicts {
    slots: Vec<Option<Entity>>,
    /// The edict numbers that removed entities had (see [`QcStorageImpl::freed_edict`]).
    freed: HashMap<Entity, usize>,
}

/// Where a field is stored in [`CsqcFields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot {
    index: usize,
    kind: Type,
}

impl Slot {
    pub fn kind(self) -> Type {
        self.kind
    }
}

impl CsqcFields {
    /// A float field, which is 0 if the field doesn't exist (`slot` is `None`).
    pub fn float(&self, slot: Option<Slot>) -> f32 {
        let Some(slot) = slot else { return 0. };
        match self.0.get(slot.index) {
            Some(QcValue::Float(f)) => *f,
            _ => 0.,
        }
    }

    /// A vector field, which is zero if the field doesn't exist.
    pub fn vec3(&self, slot: Option<Slot>) -> Vec3 {
        let Some(slot) = slot.filter(|slot| slot.kind == Type::Vector) else {
            return Vec3::ZERO;
        };
        let float = |i: usize| match self.0.get(i) {
            Some(QcValue::Float(f)) => *f,
            _ => 0.,
        };
        Vec3::new(float(slot.index), float(slot.index + 1), float(slot.index + 2))
    }

    /// A string field, which is null if the field doesn't exist.
    pub fn string(&self, slot: Option<Slot>) -> QcString {
        match slot.and_then(|slot| self.0.get(slot.index)) {
            Some(QcValue::String(s)) => s.clone(),
            _ => QcString::NULL,
        }
    }

    /// An entity field, which is `None` if it is `world` or the field doesn't exist.
    pub fn entity(&self, slot: Option<Slot>, world: Entity) -> Option<Entity> {
        match slot.and_then(|slot| self.0.get(slot.index)) {
            Some(QcValue::Entity(e)) if *e != world => Some(*e),
            _ => None,
        }
    }

    /// A function field, which is `None` if it is null or the field doesn't exist.
    pub fn function(&self, slot: Option<Slot>) -> Option<ScriptFn> {
        match slot.and_then(|slot| self.0.get(slot.index)) {
            Some(QcValue::Function(f)) if !f.is_null() => Some(f.clone()),
            _ => None,
        }
    }

    /// Sets a float field, if it exists.
    pub fn set_float(&mut self, slot: Option<Slot>, value: f32) {
        if let Some(slot) = slot.filter(|slot| slot.kind == Type::Float)
            && let Some(out) = self.0.get_mut(slot.index)
        {
            *out = QcValue::Float(value);
        }
    }

    /// Sets a vector field, if it exists.
    pub fn set_vec3(&mut self, slot: Option<Slot>, value: Vec3) {
        if let Some(slot) = slot.filter(|slot| slot.kind == Type::Vector)
            && let Some(out) = self.0.get_mut(slot.index..slot.index + 3)
        {
            for (out, value) in out.iter_mut().zip(value.to_array()) {
                *out = QcValue::Float(value);
            }
        }
    }

    /// Sets an entity field, if it exists. `None` is `world`.
    pub fn set_entity(&mut self, slot: Option<Slot>, value: Option<Entity>, world: Entity) {
        if let Some(slot) = slot.filter(|slot| slot.kind == Type::Entity)
            && let Some(out) = self.0.get_mut(slot.index)
        {
            *out = QcValue::Entity(value.unwrap_or(world));
        }
    }

    /// Sets a string field, if it exists.
    pub fn set_string(&mut self, slot: Option<Slot>, value: QcString) {
        if let Some(slot) = slot.filter(|slot| slot.kind == Type::String)
            && let Some(out) = self.0.get_mut(slot.index)
        {
            *out = QcValue::String(value);
        }
    }
}

macro_rules! hot_fields {
    ($($name:ident),* $(,)?) => {
        /// The slots of the fields that the engine reads and writes directly, each `None` if the
        /// `csprogs.dat` doesn't define it.
        #[derive(Debug, Clone, Default)]
        pub struct CsqcHotFields {
            $(pub $name: Option<Slot>,)*
        }

        impl CsqcHotFields {
            fn new(fields: &SlotTable) -> Self {
                Self { $($name: fields.slot(stringify!($name)),)* }
            }
        }
    };
}

hot_fields!(
    origin,
    angles,
    velocity,
    avelocity,
    mins,
    maxs,
    absmin,
    absmax,
    size,
    model,
    modelindex,
    frame,
    frame2,
    lerpfrac,
    skin,
    effects,
    alpha,
    scale,
    colormap,
    renderflags,
    drawmask,
    predraw,
    solid,
    movetype,
    flags,
    owner,
    chain,
    think,
    nextthink,
    touch,
    groundentity,
    ideal_yaw,
    yaw_speed,
    goalentity,
    enemy,
    waterlevel,
    watertype,
    view_ofs,
    health,
    classname,
    tag_entity,
    tag_index,
    forward,
    right,
    up,
    v_angle,
    punchangle,
    button0,
    button2,
    impulse,
    teleport_time,
    oldorigin,
    gravity,
    pmove_flags,
    entnum,
);

impl CsqcEdicts {
    /// The entity with edict number `edict`, if it is in use.
    pub fn get(&self, edict: usize) -> Option<Entity> {
        self.slots.get(edict).copied().flatten()
    }

    /// The entities in use, in edict order.
    pub fn iter(&self) -> impl Iterator<Item = Entity> + '_ {
        self.slots.iter().copied().flatten()
    }
}

/// A table of named values stored by offset.
#[derive(Debug, Default)]
struct SlotTable {
    by_name: HashMap<String, (usize, Type)>,
    by_offset: HashMap<u16, String>,
    /// Every name, in offset order, without vector component aliases.
    names: Vec<String>,
    /// The zero value of each slot.
    zero: Vec<QcValue>,
}

impl SlotTable {
    fn new<'a>(defs: impl IntoIterator<Item = (&'a str, u16, Type)>, world: Entity) -> Self {
        let mut table = Self::default();
        let mut defs = defs.into_iter().collect::<Vec<_>>();
        // Vectors first, so that the `_x` etc. aliases of vectors don't overwrite them.
        defs.sort_by_key(|&(_, offset, kind)| (offset, kind != Type::Vector));

        for (name, offset, kind) in defs {
            if !is_storable(kind) || table.by_name.contains_key(name) {
                continue;
            }

            let slot = offset as usize;
            let len = if kind == Type::Vector { 3 } else { 1 };
            if table.zero.len() < slot + len {
                table.zero.resize(slot + len, QcValue::Float(0.));
            }

            table.by_offset.entry(offset).or_insert_with(|| name.to_owned());
            table.names.push(name.to_owned());
            table.by_name.insert(name.to_owned(), (slot, kind));

            if kind == Type::Vector {
                for (i, axis) in ["x", "y", "z"].iter().enumerate() {
                    table
                        .by_name
                        .entry(format!("{name}_{axis}"))
                        .or_insert((slot + i, Type::Float));
                }
            } else if let Some(zero) = QcValue::zero(kind, world) {
                table.zero[slot] = zero;
            }
        }

        table
    }

    fn handle(&self, name: &str) -> Option<QcHandle> {
        self.by_name.get(name).map(|&(index, kind)| QcHandle { kind, index: index as u32 })
    }

    fn slot(&self, name: &str) -> Option<Slot> {
        self.by_name.get(name).map(|&(index, kind)| Slot { index, kind })
    }

    fn set_named(
        &self,
        values: &mut [QcValue],
        name: &str,
        value: QcValue,
    ) -> Result<(), InteropError> {
        let handle = self.handle(name).ok_or_else(|| no_such_field(name))?;
        self.set(values, handle, value)
    }

    fn get(
        &self,
        values: &[QcValue],
        handle: QcHandle,
        world: Entity,
    ) -> Result<QcValue, InteropError> {
        let (slot, kind) = (handle.index as usize, handle.kind);
        let float = |i: usize| match values.get(i) {
            Some(QcValue::Float(f)) => *f,
            _ => 0.,
        };

        Ok(match kind {
            Type::Vector => {
                QcValue::Vector(Vec3::new(float(slot), float(slot + 1), float(slot + 2)))
            }
            _ => match values.get(slot) {
                Some(value) if value.kind() == kind => value.clone(),
                _ => QcValue::zero(kind, world)
                    .ok_or_else(|| qc_error(format!("slot {slot} has unstorable type {kind}")))?,
            },
        })
    }

    fn set(
        &self,
        values: &mut [QcValue],
        handle: QcHandle,
        value: QcValue,
    ) -> Result<(), InteropError> {
        let (slot, kind) = (handle.index as usize, handle.kind);
        if value.kind() != kind {
            return Err(qc_error(format!(
                "type mismatch for slot {slot}: expected {kind}, found {}",
                value.kind()
            )));
        }

        let out_of_range = || qc_error(format!("slot {slot} is out of range"));
        match value {
            QcValue::Vector(v) => {
                let slots = values.get_mut(slot..slot + 3).ok_or_else(out_of_range)?;
                for (slot, value) in slots.iter_mut().zip(v.to_array()) {
                    *slot = QcValue::Float(value);
                }
            }
            scalar => *values.get_mut(slot).ok_or_else(out_of_range)? = scalar,
        }

        Ok(())
    }
}

/// The [`QcStorageImpl`] of the CSQC VM.
#[derive(Debug)]
pub struct CsqcStorage {
    worldspawn: Entity,
    fields: SlotTable,
    globals: SlotTable,
    hot: CsqcHotFields,
}

impl CsqcStorage {
    /// The slots of the fields that the engine uses.
    pub fn hot(&self) -> &CsqcHotFields {
        &self.hot
    }

    /// The slot of the field called `name`.
    pub fn field_slot(&self, name: &str) -> Option<Slot> {
        self.fields.slot(name)
    }

    /// The worldspawn (QuakeC's `world`).
    pub fn worldspawn(&self) -> Entity {
        self.worldspawn
    }

    /// Every field's name, in offset order.
    pub fn field_names(&self) -> &[String] {
        &self.fields.names
    }

    /// Gets the global named `name`.
    pub fn get_global_named(&self, world: &World, name: &str) -> Result<QcValue, InteropError> {
        let global = self.globals.handle(name).ok_or_else(|| no_such_field(name))?;
        self.get_global(world, global)
    }

    /// Sets the global named `name`.
    pub fn set_global_named(
        &self,
        world: &mut World,
        name: &str,
        value: QcValue,
    ) -> Result<(), InteropError> {
        let global = self.globals.handle(name).ok_or_else(|| no_such_field(name))?;
        self.set_global(world, global, value)
    }
}

/// The CSQC storage on a CSQC worldspawn.
pub fn csqc_storage(world: &World, worldspawn: Entity) -> Option<Arc<CsqcStorage>> {
    as_csqc_storage(world.get::<QcStorage>(worldspawn)?)
}

/// The CSQC storage in `storage`, if it is CSQC's.
pub fn as_csqc_storage(storage: &QcStorage) -> Option<Arc<CsqcStorage>> {
    let any: Arc<dyn std::any::Any + Send + Sync> = storage.0.clone();
    any.downcast().ok()
}

/// Moves CSQC's entities' transforms to their `origin`s, so that things attached to them (e.g.
/// sounds) follow them.
pub fn sync_csqc_transforms(
    csqc: Option<Res<super::Csqc>>,
    storages: Query<&QcStorage>,
    mut entities: Query<(&mut Transform, &CsqcFields)>,
) {
    let Some(storage) =
        csqc.and_then(|csqc| storages.get(csqc.worldspawn).ok()).and_then(as_csqc_storage)
    else {
        return;
    };
    let origin = storage.hot().origin;
    for (mut transform, fields) in &mut entities {
        let new = fields.vec3(origin);
        if transform.translation != new {
            transform.translation = new;
        }
    }
}

/// Sets up the storage of the CSQC VM with root `worldspawn`, initialising the globals from the
/// `csprogs.dat`.
pub fn init_storage(world: &mut World, worldspawn: Entity, schema: &ScriptSchema) {
    let fields = SlotTable::new(
        schema.fields.iter().map(|field| (field.name.as_str(), field.offset, field.ty)),
        worldspawn,
    );
    let globals = SlotTable::new(
        schema.globals.iter().map(|global| (global.name.as_str(), global.offset, global.ty)),
        worldspawn,
    );

    let mut global_values = globals.zero.clone();
    for (name, value) in &schema.initial_globals {
        if let Err(e) = globals.set_named(&mut global_values, name, value.clone()) {
            error!("Failed to initialise CSQC global {name}: {e}");
        }
    }

    let mut edicts = CsqcEdicts::default();
    edicts.slots.push(Some(worldspawn));

    let field_values = CsqcFields(fields.zero.clone());
    let hot = CsqcHotFields::new(&fields);
    let storage = CsqcStorage { worldspawn, fields, globals, hot };
    world.entity_mut(worldspawn).insert((
        CsqcGlobals(global_values),
        field_values,
        CsqcEdict(0),
        edicts,
        QcStorage(Arc::new(storage)),
    ));
}

impl CsqcStorage {
    fn edicts<'w>(&self, world: &'w World) -> Option<&'w CsqcEdicts> {
        world.get::<CsqcEdicts>(self.worldspawn)
    }
}

impl QcStorageImpl for CsqcStorage {
    fn field(&self, _world: &World, name: &str) -> Option<QcHandle> {
        self.fields.handle(name)
    }

    fn global(&self, _world: &World, name: &str) -> Option<QcHandle> {
        self.globals.handle(name)
    }

    fn field_name(&self, _world: &World, offset: u16) -> Option<String> {
        self.fields.by_offset.get(&offset).cloned()
    }

    fn get_field(
        &self,
        world: &World,
        entity: Entity,
        field: QcHandle,
    ) -> Result<QcValue, InteropError> {
        let fields = world
            .get::<CsqcFields>(entity)
            .ok_or_else(|| qc_error(format!("{entity} has no CSQC fields")))?;
        self.fields.get(&fields.0, field, self.worldspawn)
    }

    fn set_field(
        &self,
        world: &mut World,
        entity: Entity,
        field: QcHandle,
        value: QcValue,
    ) -> Result<(), InteropError> {
        let mut fields = world
            .get_mut::<CsqcFields>(entity)
            .ok_or_else(|| qc_error(format!("{entity} has no CSQC fields")))?;
        self.fields.set(&mut fields.0, field, value)
    }

    fn get_global(&self, world: &World, global: QcHandle) -> Result<QcValue, InteropError> {
        let globals = world
            .get::<CsqcGlobals>(self.worldspawn)
            .ok_or_else(|| qc_error("The CSQC worldspawn has no globals"))?;
        self.globals.get(&globals.0, global, self.worldspawn)
    }

    fn set_global(
        &self,
        world: &mut World,
        global: QcHandle,
        value: QcValue,
    ) -> Result<(), InteropError> {
        let mut globals = world
            .get_mut::<CsqcGlobals>(self.worldspawn)
            .ok_or_else(|| qc_error("The CSQC worldspawn has no globals"))?;
        self.globals.set(&mut globals.0, global, value)
    }

    fn edict(&self, world: &World, entity: Entity) -> Option<usize> {
        world.get::<CsqcEdict>(entity).map(|edict| edict.0)
    }

    fn freed_edict(&self, world: &World, entity: Entity) -> Option<usize> {
        self.edicts(world)?.freed.get(&entity).copied()
    }

    fn next_edict(&self, world: &World, after: usize) -> Option<(usize, Entity)> {
        let edicts = self.edicts(world)?;
        edicts
            .slots
            .iter()
            .enumerate()
            .skip(after + 1)
            .find_map(|(edict, entity)| Some((edict, (*entity)?)))
    }

    fn spawn(&self, world: &mut World) -> Result<Entity, InteropError> {
        let edict = {
            let edicts = self.edicts(world).ok_or_else(|| qc_error("CSQC isn't loaded"))?;
            edicts
                .slots
                .iter()
                .enumerate()
                .skip(1)
                .find(|(_, entity)| entity.is_none())
                .map(|(edict, _)| edict)
                .unwrap_or(edicts.slots.len())
        };

        let entity = world
            .spawn((
                QcEntity,
                QcOwnedBy(self.worldspawn),
                CsqcEdict(edict),
                CsqcFields(self.fields.zero.clone()),
                super::physics::CsqcAreaLink::default(),
                // So that sounds can follow the entity (see `sync_csqc_transforms`).
                Transform::default(),
            ))
            .id();

        let mut edicts = world
            .get_mut::<CsqcEdicts>(self.worldspawn)
            .ok_or_else(|| qc_error("CSQC isn't loaded"))?;
        if edicts.slots.len() <= edict {
            edicts.slots.resize(edict + 1, None);
        }
        edicts.slots[edict] = Some(entity);
        edicts.freed.remove(&entity);

        Ok(entity)
    }

    fn free(&self, world: &mut World, entity: Entity) -> Result<(), InteropError> {
        if entity == self.worldspawn {
            return Err(qc_error("Can't remove world"));
        }
        let Some(CsqcEdict(edict)) = world.get::<CsqcEdict>(entity).copied() else {
            return Ok(());
        };

        // Removed entities can't be collided with.
        if let Ok(mut ctx) = super::physics::CsqcMoveCtx::new(world, self.worldspawn) {
            ctx.with_collision(|collision, ents, world| {
                collision.unlink_entity(ents, world, entity)
            })?;
        }
        world.despawn(entity);
        if let Some(mut edicts) = world.get_mut::<CsqcEdicts>(self.worldspawn) {
            if let Some(slot) = edicts.slots.get_mut(edict) {
                *slot = None;
            }
            edicts.freed.insert(entity, edict);
        }

        Ok(())
    }

    fn random(&self, _world: &mut World) -> f32 {
        // Like Quake's `PF_random`, this only has 15 bits of precision.
        (rand::random::<u16>() & 0x7fff) as f32 / 0x7fff as f32
    }

    fn format_entity(&self, world: &World, entity: Entity) -> String {
        let mut out = String::from("{");
        for name in &self.fields.names {
            let Some(field) = self.fields.handle(name) else {
                continue;
            };
            let Ok(value) = self.get_field(world, entity, field) else {
                continue;
            };
            out.push_str(&format!(" {name}: {},", format_value(world, &value)));
        }
        out.push_str(" }");
        out
    }
}
