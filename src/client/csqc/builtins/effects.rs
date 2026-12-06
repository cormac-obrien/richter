//! CSQC's particle and temp entity builtins (`particle`, `te_*`, `particleeffectnum`,
//! `pointparticles` and `trailparticles`), which use the engine's particles, temp entity sounds
//! and beams (see [`crate::client::temp_entity`]).
//!
//! FTEQW's effects can come from particle scripts, but Seismon only has Quake's built-in effects,
//! so `particleeffectnum` only knows FTEQW's names for those ([`EFFECTS`]).

use bevy::prelude::*;
use bevy_mod_scripting::bindings::{InteropError, NamespaceBuilder};
use bevy_mod_scripting_qcvm::builtin_argc;

use crate::{
    client::{
        Connection,
        particles::{
            ParticleEvent,
            trails::{TrailEvent, TrailKind},
        },
        temp_entity::{BeamKey, TempEntityAssets, temp_entity_effects},
    },
    common::{
        net::{BeamEntityKind, PointEntityKind, TempEntity},
        qc::{
            QcVmCtx,
            storage::ref_entity,
            stub::{Ent, S, Vec3Arg, string},
            with_vm_ctx,
        },
    },
};

/// An effect that happens at a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointEffect {
    Gunshot,
    Spike,
    SuperSpike,
    WizSpike,
    KnightSpike,
    Explosion,
    TarExplosion,
    Teleport,
    LavaSplash,
    Blood,
}

/// An effect for `pointparticles` and `trailparticles`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsqcEffect {
    Point(PointEffect),
    Trail(TrailKind),
}

/// The effects that `particleeffectnum` knows, by FTEQW's names for them (from `CL_InitTEnts`).
/// An effect's number is its index here plus 1.
pub const EFFECTS: &[(&str, CsqcEffect)] = &[
    ("TE_GUNSHOT", CsqcEffect::Point(PointEffect::Gunshot)),
    ("TE_SPIKE", CsqcEffect::Point(PointEffect::Spike)),
    ("TE_SUPERSPIKE", CsqcEffect::Point(PointEffect::SuperSpike)),
    ("TE_WIZSPIKE", CsqcEffect::Point(PointEffect::WizSpike)),
    ("TE_KNIGHTSPIKE", CsqcEffect::Point(PointEffect::KnightSpike)),
    ("TE_EXPLOSION", CsqcEffect::Point(PointEffect::Explosion)),
    ("TE_TAREXPLOSION", CsqcEffect::Point(PointEffect::TarExplosion)),
    ("TE_TELEPORT", CsqcEffect::Point(PointEffect::Teleport)),
    ("TE_LAVASPLASH", CsqcEffect::Point(PointEffect::LavaSplash)),
    ("TE_BLOOD", CsqcEffect::Point(PointEffect::Blood)),
    ("TR_ROCKET", CsqcEffect::Trail(TrailKind::Rocket)),
    ("TR_GRENADE", CsqcEffect::Trail(TrailKind::Smoke)),
    ("TR_BLOOD", CsqcEffect::Trail(TrailKind::Blood)),
    ("TR_SLIGHTBLOOD", CsqcEffect::Trail(TrailKind::SlightBlood)),
    ("TR_WIZSPIKE", CsqcEffect::Trail(TrailKind::Tracer)),
    ("TR_KNIGHTSPIKE", CsqcEffect::Trail(TrailKind::Tracer2)),
    ("TR_VORESPIKE", CsqcEffect::Trail(TrailKind::Voor)),
];

/// `particleeffectnum`: the number of the effect called `name` (ignoring case), or 0 if there's
/// no such effect.
pub fn effect_number(name: &str) -> f32 {
    EFFECTS
        .iter()
        .position(|(effect, _)| effect.eq_ignore_ascii_case(name))
        .map_or(0., |i| (i + 1) as f32)
}

/// The effect with number `number`.
pub fn effect(number: f32) -> Option<CsqcEffect> {
    let index = (number as usize).checked_sub(1)?;
    EFFECTS.get(index).map(|(_, effect)| *effect)
}

/// The particles of `effect` at `origin`, moving along `direction`. Like FTEQW's classic
/// particles, `count` multiplies the number of particles in puffs.
pub fn point_particles(
    effect: PointEffect,
    origin: Vec3,
    direction: Vec3,
    count: f32,
) -> ParticleEvent {
    // `CL_ParseTEnt`'s colours and counts.
    let run = |color: u8, base: f32| ParticleEvent::RunEffect {
        origin,
        direction,
        color,
        count: (base * count).clamp(0., 255.) as u8,
    };
    match effect {
        PointEffect::Gunshot | PointEffect::SuperSpike => run(0, 20.),
        PointEffect::Spike => run(0, 10.),
        PointEffect::WizSpike => run(20, 30.),
        PointEffect::KnightSpike => run(226, 20.),
        PointEffect::Blood => run(73, 20.),
        PointEffect::Explosion => ParticleEvent::Explosion { origin },
        PointEffect::TarExplosion => ParticleEvent::BlobExplosion { origin },
        PointEffect::Teleport => ParticleEvent::TeleportSplash { origin },
        PointEffect::LavaSplash => ParticleEvent::LavaSplash { origin },
    }
}

/// Spawns `temp_entity` from CSQC, with its particles, sounds and beam. Beams belong to `owner`.
fn temp_entity(ctx: &mut QcVmCtx<'_>, temp_entity: TempEntity, owner: Entity) {
    let worldspawn = ctx
        .world
        .get_resource::<Connection>()
        .and_then(Connection::client_state)
        .map_or(ctx.root, |state| state.worldspawn);
    let assets = ctx.world.get_resource::<TempEntityAssets>().cloned();
    temp_entity_effects(
        &temp_entity,
        assets.as_ref(),
        BeamKey::Csqc(owner),
        None,
        &mut rand::rng(),
    )
    .write_world(worldspawn, ctx.world);
}

/// A point temp entity builtin (`te_spike` etc.).
fn point(kind: PointEntityKind, origin: Vec3Arg) -> Result<(), InteropError> {
    with_vm_ctx(|ctx| {
        let root = ctx.root;
        temp_entity(ctx, TempEntity::Point { kind, origin: origin.into() }, root);
        Ok(())
    })
}

/// A beam temp entity builtin (`te_lightning1` etc.), whose beam belongs to `owner`.
fn beam(
    kind: BeamEntityKind,
    owner: Ent,
    start: Vec3Arg,
    end: Vec3Arg,
) -> Result<(), InteropError> {
    with_vm_ctx(|ctx| {
        let owner = ref_entity(&owner)?;
        let beam = TempEntity::Beam { kind, entity_id: 0, start: start.into(), end: end.into() };
        temp_entity(ctx, beam, owner);
        Ok(())
    })
}

pub fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register("particle", |origin: Vec3Arg, direction: Vec3Arg, color: f32, count: f32| {
        with_vm_ctx(|ctx| {
            let event = ParticleEvent::from_particle_cmd(
                origin.into(),
                direction.into(),
                count.clamp(0., 255.) as u8,
                color as u8,
            );
            ctx.world.write_message(event);
            Ok(())
        })
    })
    .register("te_gunshot", |origin: Vec3Arg, count: f32| {
        let count = if builtin_argc() > 1 { count } else { 1. };
        with_vm_ctx(|ctx| {
            let event = point_particles(PointEffect::Gunshot, origin.into(), Vec3::ZERO, count);
            ctx.world.write_message(event);
            Ok(())
        })
    })
    .register("te_spike", |o: Vec3Arg| point(PointEntityKind::Spike, o))
    .register("te_superspike", |o: Vec3Arg| point(PointEntityKind::SuperSpike, o))
    .register("te_explosion", |o: Vec3Arg| point(PointEntityKind::Explosion, o))
    .register("te_tarexplosion", |o: Vec3Arg| point(PointEntityKind::TarExplosion, o))
    .register("te_wizspike", |o: Vec3Arg| point(PointEntityKind::WizSpike, o))
    .register("te_knightspike", |o: Vec3Arg| point(PointEntityKind::KnightSpike, o))
    .register("te_lavasplash", |o: Vec3Arg| point(PointEntityKind::LavaSplash, o))
    .register("te_teleport", |o: Vec3Arg| point(PointEntityKind::Teleport, o))
    .register("te_explosion2", |origin: Vec3Arg, color: f32, color_len: f32| {
        with_vm_ctx(|ctx| {
            let kind = PointEntityKind::ColorExplosion {
                color_start: color as u32,
                color_len: color_len as u32,
            };
            let root = ctx.root;
            temp_entity(ctx, TempEntity::Point { kind, origin: origin.into() }, root);
            Ok(())
        })
    })
    .register("te_lightning1", |e: Ent, a: Vec3Arg, b: Vec3Arg| {
        beam(BeamEntityKind::Lightning { model_id: 1 }, e, a, b)
    })
    .register("te_lightning2", |e: Ent, a: Vec3Arg, b: Vec3Arg| {
        beam(BeamEntityKind::Lightning { model_id: 2 }, e, a, b)
    })
    .register("te_lightning3", |e: Ent, a: Vec3Arg, b: Vec3Arg| {
        beam(BeamEntityKind::Lightning { model_id: 3 }, e, a, b)
    })
    .register("te_beam", |e: Ent, a: Vec3Arg, b: Vec3Arg| beam(BeamEntityKind::Grapple, e, a, b))
    .register("particleeffectnum", |name: S| effect_number(&String::from_utf8_lossy(string(&name))))
    .register("pointparticles", |number: f32, origin: Vec3Arg, direction: Vec3Arg, count: f32| {
        let argc = builtin_argc();
        let direction = if argc > 2 { Vec3::from(direction) } else { Vec3::ZERO };
        let count = if argc > 3 { count } else { 1. };
        with_vm_ctx(|ctx| {
            match effect(number) {
                Some(CsqcEffect::Point(effect)) => {
                    let event = point_particles(effect, origin.into(), direction, count);
                    ctx.world.write_message(event);
                }
                Some(CsqcEffect::Trail(_)) => {
                    warn_once!("pointparticles: trails can't be drawn at a point");
                }
                None => warn_once!("pointparticles: no such effect {number}"),
            }
            Ok(())
        })
    })
    .register("trailparticles", |number: f32, _entity: Ent, start: Vec3Arg, end: Vec3Arg| {
        with_vm_ctx(|ctx| {
            match effect(number) {
                Some(CsqcEffect::Trail(kind)) => {
                    ctx.world.write_message(TrailEvent {
                        kind,
                        start: start.into(),
                        end: end.into(),
                    });
                }
                Some(CsqcEffect::Point(effect)) => {
                    let event = point_particles(effect, end.into(), Vec3::ZERO, 1.);
                    ctx.world.write_message(event);
                }
                None => warn_once!("trailparticles: no such effect {number}"),
            }
            Ok(())
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_are_numbered_by_name() {
        assert_eq!(effect_number("TE_GUNSHOT"), 1.);
        assert_eq!(effect_number("tr_rocket"), effect_number("TR_ROCKET"));
        assert_eq!(effect(effect_number("TR_ROCKET")), Some(CsqcEffect::Trail(TrailKind::Rocket)));
        assert_eq!(effect_number("TE_NOT_AN_EFFECT"), 0.);
        assert_eq!(effect(0.), None);
        assert_eq!(effect(1000.), None);
    }

    #[test]
    fn point_particle_counts_are_scaled() {
        let event = point_particles(PointEffect::Spike, Vec3::ZERO, Vec3::ZERO, 2.);
        assert!(matches!(event, ParticleEvent::RunEffect { count: 20, color: 0, .. }));
        let event = point_particles(PointEffect::Gunshot, Vec3::ZERO, Vec3::ZERO, 100.);
        assert!(matches!(event, ParticleEvent::RunEffect { count: 255, .. }));
    }
}
