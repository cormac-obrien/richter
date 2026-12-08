//! Entity builtins (`findfloat`, `findchain`, `edict_num`, `copyentity` etc.), as in FTEQW. They
//! only see the calling VM's entities and fields, through its storage.

use bevy::prelude::*;
use bevy_mod_scripting::bindings::{InteropError, NamespaceBuilder};
use bevy_mod_scripting_qcvm::{
    builtin_argc,
    qcvm::{BuiltinListDefs, QcDefs},
};

use super::AnyArg;
use crate::common::qc::{
    QcValue, QcVmCtx,
    extension::SeismonExtension,
    qc_error,
    storage::ref_entity,
    stub::{Any, Ent, Fld, MaybeRemoved, S, string},
    with_vm_ctx,
};

/// The edict number of `entity` (0 for `world`), including removed entities.
pub fn edict_of(ctx: &QcVmCtx<'_>, entity: Entity) -> usize {
    if entity == ctx.root {
        return 0;
    }
    ctx.storage
        .edict(ctx.world, entity)
        .or_else(|| ctx.storage.freed_edict(ctx.world, entity))
        .unwrap_or(0)
}

/// The entity with edict number `edict`, if it is in use.
pub fn entity_for_edict(ctx: &QcVmCtx<'_>, edict: usize) -> Option<Entity> {
    if edict == 0 {
        return Some(ctx.root);
    }
    match ctx.storage.next_edict(ctx.world, edict - 1) {
        Some((found, entity)) if found == edict => Some(entity),
        _ => None,
    }
}

/// The name of the field that `field` refers to.
fn field_name(ctx: &QcVmCtx<'_>, field: &Fld) -> Result<String, InteropError> {
    ctx.storage
        .field_name(ctx.world, field.0.0)
        .ok_or_else(|| qc_error(format!("Invalid field reference {}", field.0.0)))
}

/// The entities after `start` (all of them for `world`), in edict order.
fn entities_after(ctx: &QcVmCtx<'_>, start: Entity) -> Vec<Entity> {
    let mut edict = edict_of(ctx, start);
    let mut out = Vec::new();
    while let Some((next, entity)) = ctx.storage.next_edict(ctx.world, edict) {
        edict = next;
        out.push(entity);
    }
    out
}

/// Whether the field `name` of `entity` is a float with any of the bits of `flags`.
fn has_flags(ctx: &QcVmCtx<'_>, entity: Entity, name: &str, flags: f32) -> bool {
    matches!(ctx.get_field(entity, name), Ok(QcValue::Float(f)) if (f as i32) & (flags as i32) != 0)
}

/// Links every entity that `matches` into a chain through the field `chain` (`.chain` by
/// default), like `findchain`. Returns the head of the chain (`world` if there are none).
fn find_chain(
    ctx: &mut QcVmCtx<'_>,
    chain: Option<&Fld>,
    mut matches: impl FnMut(&QcVmCtx<'_>, Entity) -> bool,
) -> Result<Entity, InteropError> {
    let chain = match chain {
        Some(field) if builtin_argc() > 2 => field_name(ctx, field)?,
        _ => "chain".to_owned(),
    };

    let mut head = ctx.root;
    for entity in entities_after(ctx, ctx.root) {
        if matches(ctx, entity) {
            ctx.set_field(entity, &chain, QcValue::Entity(head))?;
            head = entity;
        }
    }
    Ok(head)
}

/// Copies every field of `from` to `to`.
pub fn copy_fields(ctx: &mut QcVmCtx<'_>, from: Entity, to: Entity) -> Result<(), InteropError> {
    let names = ctx.schema()?.fields.iter().map(|field| field.name.clone()).collect::<Vec<_>>();
    for name in names {
        if ctx.storage.field(ctx.world, &name).is_none() {
            continue;
        }
        let value = ctx.get_field(from, &name)?;
        ctx.set_field(to, &name, value)?;
    }
    Ok(())
}

/// Finding entities by their fields (`findfloat`, `findchain` etc.), converting between entities
/// and edict numbers, and copying entities.
#[derive(Debug, Clone, Copy, Default)]
pub struct EntitySearchExtension;

/// The numbers of [`EntitySearchExtension`]'s builtins, as numbered by DarkPlaces and FTEQW.
static ENTITY_SEARCH_BUILTINS: BuiltinListDefs = BuiltinListDefs(&[(512, "num_for_edict")]);

impl SeismonExtension for EntitySearchExtension {
    fn names(&self) -> &'static [&'static str] {
        &[
            "DP_QC_COPYENTITY",
            "DP_QC_EDICT_NUM",
            "DP_QC_FINDCHAIN",
            "DP_QC_FINDCHAINFLAGS",
            "DP_QC_FINDCHAINFLOAT",
            "DP_QC_FINDCHAIN_TOFIELD",
            "DP_QC_FINDFLAGS",
            "DP_QC_FINDFLOAT",
            "DP_QC_NUM_FOR_EDICT",
        ]
    }

    fn defs(&self) -> Option<&'static dyn QcDefs> {
        Some(&ENTITY_SEARCH_BUILTINS)
    }

    fn builtins<N: 'static>(&self, ns: &mut NamespaceBuilder<'_, N>) {
        register(ns);
    }
}

fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register("findfloat", |start: MaybeRemoved, field: Fld, matching: Any| {
        let matching = AnyArg::decode(&matching)?;
        with_vm_ctx(|ctx| {
            let name = field_name(ctx, &field)?;
            let start = ref_entity(&start.0)?;
            for entity in entities_after(ctx, start) {
                let found = match (ctx.get_field(entity, &name)?, &matching) {
                    (QcValue::Entity(e), AnyArg::Entity(m)) => e == *m,
                    (QcValue::Entity(e), other) => e == ctx.root && other.float() == 0.,
                    (QcValue::Float(f), other) => f == other.float(),
                    (QcValue::Function(f), AnyArg::Function(m)) => f == *m,
                    (QcValue::Function(f), other) => f.is_null() && other.float() == 0.,
                    _ => false,
                };
                if found {
                    return Ok(ctx.entity_ref(entity));
                }
            }
            Ok(ctx.entity_ref(ctx.root))
        })
    })
    .register("findflags", |start: MaybeRemoved, field: Fld, flags: f32| {
        with_vm_ctx(|ctx| {
            let name = field_name(ctx, &field)?;
            let start = ref_entity(&start.0)?;
            let found = entities_after(ctx, start)
                .into_iter()
                .find(|&entity| has_flags(ctx, entity, &name, flags))
                .unwrap_or(ctx.root);
            Ok(ctx.entity_ref(found))
        })
    })
    .register("findchain", |field: Fld, matching: S, chain: Fld| {
        with_vm_ctx(|ctx| {
            let name = field_name(ctx, &field)?;
            let matching = string(&matching);
            let head = find_chain(ctx, Some(&chain), |ctx, entity| {
                // Null strings never match, like `PF_findchain`.
                matches!(ctx.get_field(entity, &name), Ok(QcValue::String(s)) if s.as_bytes() == Some(matching))
            })?;
            Ok(ctx.entity_ref(head))
        })
    })
    .register("findchainfloat", |field: Fld, matching: f32, chain: Fld| {
        with_vm_ctx(|ctx| {
            let name = field_name(ctx, &field)?;
            let head = find_chain(ctx, Some(&chain), |ctx, entity| match ctx.get_field(entity, &name) {
                Ok(QcValue::Float(f)) => f == matching,
                Ok(QcValue::Entity(e)) => e == ctx.root && matching == 0.,
                _ => false,
            })?;
            Ok(ctx.entity_ref(head))
        })
    })
    .register("findchainflags", |field: Fld, flags: f32, chain: Fld| {
        with_vm_ctx(|ctx| {
            let name = field_name(ctx, &field)?;
            let head =
                find_chain(ctx, Some(&chain), |ctx, entity| has_flags(ctx, entity, &name, flags))?;
            Ok(ctx.entity_ref(head))
        })
    })
    .register("edict_num", |number: f32| {
        with_vm_ctx(|ctx| {
            let entity = entity_for_edict(ctx, number.max(0.) as usize).unwrap_or(ctx.root);
            Ok(ctx.entity_ref(entity))
        })
    })
    .register("num_for_edict", |e: Ent| {
        with_vm_ctx(|ctx| Ok(edict_of(ctx, ref_entity(&e)?) as f32))
    })
    .register("wasfreed", |e: Ent| {
        with_vm_ctx(|ctx| {
            let entity = ref_entity(&e)?;
            let freed = entity != ctx.root && ctx.storage.edict(ctx.world, entity).is_none();
            Ok(if freed { 1. } else { 0. })
        })
    })
    .register("copyentity", |from: Ent, to: Ent| {
        with_vm_ctx(|ctx| {
            let from = ref_entity(&from)?;
            let to = if builtin_argc() > 1 { ref_entity(&to)? } else { ctx.storage.spawn(ctx.world)? };
            for (entity, which) in [(from, "source"), (to, "destination")] {
                if entity != ctx.root && ctx.storage.edict(ctx.world, entity).is_none() {
                    return Err(qc_error(format!("copyentity: {which} is free")));
                }
            }
            if to == ctx.root {
                return Err(qc_error("copyentity: can't copy over world"));
            }
            copy_fields(ctx, from, to)?;
            Ok(ctx.entity_ref(to))
        })
    });
}
