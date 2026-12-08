//! The QuakeC builtins, as defined by Quake's `pr_cmds.c`.
//!
//! Builtins are registered by name in the [`SsqcBuiltins`] namespace, along with the
//! [`core_builtins`] shared with CSQC. Arguments and return values
//! are converted by `bevy_mod_scripting`: floats are `f32`, vectors are `[f32; 3]`, entities are
//! references to their `QcEntity` component, strings are `QcString` and field references are
//! `QcField`.

use std::{any::TypeId, io::Write as _};

use bevy::prelude::*;
use bevy_mod_scripting::bindings::{
    InteropError, NamespaceBuilder, ReflectBase, ReflectReference, ThreadWorldContainer,
};
use bevy_mod_scripting_qcvm::{
    QcEntity, QcString,
    qcvm::{BuiltinListDefs, QcDefs},
};
use byteorder::{LittleEndian, WriteBytesExt as _};
use num::FromPrimitive as _;
use seismon_utils::QString;

use crate::{
    common::net::{EntityState, NetProtocol, ServerCmd, ServerMessageBuf},
    common::qc::{
        SsqcBuiltins,
        core_builtins::{core_builtins, local_cmd},
        extension::SeismonExtension,
        stub::{Ent, Fld, S, Vec3Arg, string, var_string},
    },
    server::{
        MsgDest, ServerCtx,
        error::ServerError,
        qc::fields::QcTables,
        quake_contents,
        world::{EntityFlags, phys::CollideKind},
    },
};

pub(crate) fn to_interop(error: ServerError) -> InteropError {
    match error {
        ServerError::Qc { source } => source,
        other => InteropError::external_boxed(Report(other).to_string().into()),
    }
}

/// Formats an error with its sources.
struct Report(ServerError);

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", snafu::Report::from_error(&self.0))
    }
}

/// Runs `f` with exclusive access to the world.
fn with_ctx<O>(
    f: impl FnOnce(&mut ServerCtx<'_>) -> Result<O, ServerError>,
) -> Result<O, InteropError> {
    let thread_ctx = ThreadWorldContainer::try_get_context()?;
    thread_ctx
        .world
        .with_world_mut_access_and_then(|world| f(&mut ServerCtx::new(world)).map_err(to_interop))
}

/// The entity that an entity argument refers to.
fn entity(reference: &ReflectReference) -> Result<Entity, ServerError> {
    match *reference.base.base_id() {
        ReflectBase::Component(entity, _)
            if reference.base.type_id() == TypeId::of::<QcEntity>() =>
        {
            Ok(entity)
        }
        _ => Err(ServerError::with_msg(format!("Expected an entity, found {reference:?}"))),
    }
}

/// A reference to pass an entity to QuakeC.
fn entity_ref(ctx: &ServerCtx<'_>, entity: Entity) -> ReflectReference {
    let component = ctx.world.resource::<QcTables>().qc_entity_component;
    // Safety: `qc_entity_component` is the component ID of `QcEntity`.
    unsafe {
        ReflectReference::new_component_ref_by_id(entity, component, TypeId::of::<QcEntity>())
    }
}

/// Registers the builtins with `bevy_mod_scripting`.
pub fn register(world: &mut World) {
    let mut ns = NamespaceBuilder::<SsqcBuiltins>::new_unregistered(world);
    core_builtins(&mut ns);
    ns.register("setorigin", |e: Ent, origin: Vec3Arg| {
        with_ctx(|ctx| ctx.set_entity_origin(entity(&e)?, origin.into()))
    })
    .register("setmodel", |e: Ent, model: S| {
        with_ctx(|ctx| ctx.set_entity_model(entity(&e)?, model.0))
    })
    .register("setsize", |e: Ent, min: Vec3Arg, max: Vec3Arg| {
        with_ctx(|ctx| ctx.set_entity_size(entity(&e)?, min.into(), max.into()))
    })
    .register("sound", |e: Ent, channel: f32, sample: S, volume: f32, attenuation: f32| {
        with_ctx(|ctx| {
            let entity = entity(&e)?;
            if sample.is_null() {
                debug!("Tried to start null sound");
                return Ok(());
            }
            let sample_name = sample.0.to_string_lossy().unwrap_or_default().into_owned();

            debug!(
                "Playing sound on {entity}.{channel}: {sample_name} vol {volume} attn {attenuation}"
            );

            ctx.sound(entity, channel as _, &sample_name, volume, attenuation)
        })
    })
    .register("traceline", |v1: Vec3Arg, v2: Vec3Arg, kind: f32, e: Ent| {
        with_ctx(|ctx| builtin_trace_line(ctx, v1.into(), v2.into(), kind, entity(&e)?))
    })
    .register("checkclient", || {
        with_ctx(|ctx| {
            let entity = builtin_check_client(ctx)?;
            Ok(entity_ref(ctx, entity))
        })
    })
    .register("precache_sound", precache_sound)
    .register("precache_sound2", precache_sound)
    .register("precache_model", precache_model)
    .register("precache_model2", precache_model)
    .register("stuffcmd", |e: Ent, s: S| {
        with_ctx(|ctx| {
            let entity = entity(&e)?;
            let text = QString::from(string(&s).to_vec());

            let Some(mut dest) = ctx.client_message(entity) else {
                return Err(ServerError::with_msg(format!("stuffcmd: {entity} is not a client")));
            };

            dest.push(ServerCmd::StuffText { text });

            Ok(())
        })
    })
    .register("bprint", |s: S, _b: S, _c: S, _d: S, _e: S, _f: S, _g: S, _h: S| {
        debug!("BPRINT: {}", String::from_utf8_lossy(string(&s)));

        // TODO: Broadcast to all clients
    })
    .register(
        "sprint",
        |e: Ent, a: S, b: S, c: S, d: S, f: S, g: S, h: S| -> Result<(), InteropError> {
            let text = var_string(&[&a, &b, &c, &d, &f, &g, &h]);
            with_ctx(|ctx| {
                let entity = entity(&e)?;
                let Some(mut dest) = ctx.client_message(entity) else {
                    warn!("tried to sprint to a non-client ({entity})");
                    return Ok(());
                };

                dest.push(ServerCmd::Print { text });

                Ok(())
            })
        },
    )
    .register("walkmove", |yaw: f32, dist: f32| with_ctx(|ctx| builtin_walk_move(ctx, yaw, dist)))
    // `droptofloor` is defined with 2 arguments, but every example calls it with none and
    // Quake ignores them.
    .register("droptofloor", || {
        with_ctx(|ctx| {
            let ent_id = ctx.globals().self_;
            let hit_floor = ctx.drop_entity_to_floor(ent_id)?;
            Ok(hit_floor as u8 as f32)
        })
    })
    .register("lightstyle", |style: f32, value: S| {
        with_ctx(|ctx| builtin_lightstyle(ctx, style, value.0))
    })
    .register("checkbottom", |e: Ent| {
        with_ctx(|ctx| Ok(if ctx.check_bottom(entity(&e)?)? { 1. } else { 0. }))
    })
    .register("pointcontents", |pos: Vec3Arg| {
        with_ctx(|ctx| Ok(quake_contents(ctx.point_contents(pos.into()))))
    })
    // TODO: This always just emulates the `noaim` client option (or `sv_aim 1`), we should
    // implement aim properly. Without autoaim, Quake returns `v_forward`, which QuakeC sets
    // with `makevectors(self.v_angle)` before calling `aim`.
    .register("aim", |_e: Ent, _speed: f32| with_ctx(|ctx| Ok(ctx.globals().v_forward.to_array())))
    .register("particle", |origin: Vec3Arg, direction: Vec3Arg, color: f32, count: f32| {
        with_ctx(|ctx| {
            ctx.level_mut().broadcast.push(ServerCmd::Particle {
                origin: origin.into(),
                direction: direction.into(),
                color: color as _,
                count: count as _,
            });
            Ok(())
        })
    })
    .register("ChangeYaw", || {
        with_ctx(|ctx| {
            let self_id = ctx.globals().self_;
            ctx.change_yaw(self_id)
        })
    })
    .register("WriteByte", |to: f32, value: f32| {
        write(to, |dest, _| Ok(dest.raw().write_u8(value as i32 as u8)?))
    })
    .register("WriteChar", |to: f32, value: f32| {
        write(to, |dest, _| Ok(dest.raw().write_i8(value as i32 as i8)?))
    })
    .register("WriteShort", |to: f32, value: f32| {
        write(to, |dest, _| Ok(dest.raw().write_i16::<LittleEndian>(value as i32 as i16)?))
    })
    .register("WriteLong", |to: f32, value: f32| {
        write(to, |dest, _| Ok(dest.raw().write_i32::<LittleEndian>(value as i32)?))
    })
    .register("WriteCoord", |to: f32, value: f32| {
        write(to, |dest, protocol| {
            dest.raw().write_coord(protocol, value);
            Ok(())
        })
    })
    .register("WriteAngle", |to: f32, value: f32| {
        write(to, |dest, protocol| {
            dest.raw().write_angle(protocol, value);
            Ok(())
        })
    })
    .register("WriteString", |to: f32, s: S| {
        let bytes = string(&s).to_vec();
        write(to, move |dest, _| {
            let mut raw = dest.raw();
            raw.write_all(&bytes)?;
            raw.write_u8(0)?;
            Ok(())
        })
    })
    .register("WriteEntity", |to: f32, e: Ent| {
        let target = entity(&e).map_err(to_interop)?;
        with_ctx(|ctx| {
            let edict = ctx.edict(target)?;
            write_dest(ctx, to, |dest, protocol| {
                dest.raw().write_entity(protocol, edict as _);
                Ok(())
            })
        })
    })
    .register("movetogoal", |dist: f32| with_ctx(|ctx| builtin_move_to_goal(ctx, dist)))
    .register("makestatic", |e: Ent| with_ctx(|ctx| builtin_make_static(ctx, entity(&e)?)))
    .register("changelevel", |level: S| {
        with_ctx(|ctx| {
            // Equivalent to `PF_changelevel`: only the first call in a level counts, as
            // QuakeC may call this several times before the level actually changes.
            if ctx.level().changelevel_issued {
                return Ok(());
            }
            ctx.level_mut().changelevel_issued = true;

            let mut text = b"changelevel ".to_vec();
            text.extend_from_slice(string(&level));
            text.push(b'\n');
            let server = ctx.server();
            local_cmd(ctx.world, server, &text);
            Ok(())
        })
    })
    .register(
        "centerprint",
        |e: Ent, a: S, b: S, c: S, d: S, f: S, g: S, h: S| -> Result<(), InteropError> {
            let text = var_string(&[&a, &b, &c, &d, &f, &g, &h]);
            with_ctx(|ctx| {
                let entity = entity(&e)?;
                let Some(mut dest) = ctx.client_message(entity) else {
                    warn!("tried to centerprint to a non-client ({entity})");
                    return Ok(());
                };

                dest.push(ServerCmd::CenterPrint { text });

                Ok(())
            })
        },
    )
    .register("ambientsound", |origin: Vec3Arg, sample: S, volume: f32, attenuation: f32| {
        with_ctx(|ctx| {
            let volume = (volume * 255.) as _;
            let attenuation = (attenuation * 64.) as _;

            let Some(sound_id) = ctx.level().sound_id(sample.0.clone()) else {
                error!("Cannot find sound {} in precache", sample.0);
                return Ok(());
            };

            // Static sounds are part of the sign-on message, so clients get them when they
            // connect.
            ctx.level_mut().init.push(ServerCmd::StaticSound {
                origin: origin.into(),
                sound_id: sound_id as _,
                volume,
                attenuation,
            });

            Ok(())
        })
    })
    .register("setspawnparms", |e: Ent| {
        with_ctx(|ctx| {
            let parms = ctx
                .client_spawn_params(entity(&e)?)
                .ok_or_else(|| ServerError::with_msg("setspawnparms: entity is not a client"))?;
            ctx.globals_mut().set_parms(parms);
            Ok(())
        })
    });
}

fn precache_sound(s: S) -> Result<S, InteropError> {
    with_ctx(|ctx| {
        ctx.level_mut().sound_precache.precache(s.0.clone())?;
        Ok(())
    })?;

    Ok(s)
}

fn precache_model(s: S) -> Result<S, InteropError> {
    with_ctx(|ctx| {
        // TODO: disable precaching after server is active
        if ctx.level().model_id(s.0.clone()).is_none() {
            ctx.level_mut().model_precache.precache(s.0.clone())?;
        }
        if let Some(index) = ctx.level().model_id(s.0.clone()) {
            crate::server::load_brush_model(ctx.world, index);
        }
        Ok(())
    })?;

    Ok(s)
}

/// Runs `f` with the destination for the `Write*` builtins, and the protocol that the bytes it
/// writes are in.
fn write_dest(
    ctx: &mut ServerCtx<'_>,
    to: f32,
    f: impl FnOnce(&mut ServerMessageBuf, &dyn NetProtocol) -> Result<(), ServerError>,
) -> Result<(), ServerError> {
    let dest: MsgDest = (to as usize).try_into()?;
    let protocol = ctx.level().protocol();
    match dest {
        // TODO: `All` should be for reliable messages, but as we don't currently have an
        // unreliable/reliable       message split we just combine it with broadcast
        // (i.e. unreliable) messages.
        MsgDest::All | MsgDest::Broadcast => f(&mut ctx.level_mut().broadcast, protocol),
        MsgDest::One => {
            let client = ctx.globals().msg_entity;
            let Some(mut dest) = ctx.client_message(client) else {
                return Err(ServerError::with_msg(format!("WriteDest: {client} is not a client")));
            };
            f(&mut dest, protocol)
        }
        MsgDest::Init => f(&mut ctx.level_mut().init, protocol),
    }
}

fn write(
    to: f32,
    f: impl FnOnce(&mut ServerMessageBuf, &dyn NetProtocol) -> Result<(), ServerError>,
) -> Result<(), InteropError> {
    with_ctx(|ctx| write_dest(ctx, to, f))
}

fn builtin_trace_line(
    ctx: &mut ServerCtx<'_>,
    v1: Vec3,
    v2: Vec3,
    kind: f32,
    ent: Entity,
) -> Result<(), ServerError> {
    let (trace, hit_ent) = ctx.trace_entity_move(
        ent,
        v1,
        Vec3::ZERO,
        Vec3::ZERO,
        v2,
        CollideKind::from_f32(kind).unwrap_or_default(),
    )?;

    let worldspawn = ctx.worldspawn();
    let mut globals = ctx.globals_mut();
    globals.trace_allsolid = if trace.all_solid() { 1. } else { 0. };
    globals.trace_startsolid = if trace.start_solid() { 1. } else { 0. };
    globals.trace_fraction = trace.ratio();
    globals.trace_inwater = if trace.in_water { 1. } else { 0. };
    globals.trace_inopen = if trace.in_open { 1. } else { 0. };
    globals.trace_endpos = trace.end_point();
    // Our trace planes face into the surface, but QuakeC expects them to face out of it.
    globals.trace_plane_normal = trace.plane().map(|plane| -plane.normal()).unwrap_or(Vec3::ZERO);
    globals.trace_plane_dist = trace.plane_dist().map(|dist| -dist).unwrap_or_default();
    // `trace_ent` is world if nothing was hit.
    globals.trace_ent = hit_ent.unwrap_or(worldspawn);

    Ok(())
}

fn builtin_lightstyle(
    ctx: &mut ServerCtx<'_>,
    style: f32,
    value: QcString,
) -> Result<(), ServerError> {
    let index = match style as i32 {
        i if i < 0 => return Err(ServerError::with_msg("negative lightstyle ID")),
        i => i as usize,
    };

    let mut level = ctx.level_mut();
    let max_lightstyles = level.protocol().limits().max_lightstyles;
    if index >= max_lightstyles {
        return Err(ServerError::with_msg(format!(
            "lightstyle {index} out of range (max {})",
            max_lightstyles - 1
        )));
    }
    let id = index as u32;
    let num_styles = level.lightstyles.len();
    level.lightstyles.resize(num_styles.max(index + 1), QcString::NULL);

    if level.lightstyles[index] == value {
        return Ok(());
    }

    level.lightstyles[index] = value.clone();

    // Clients are sent all of the light styles when they connect, so this only needs to send
    // changes. Anything written before the level is active is cleared by `init_frame`, which
    // matches Quake only sending changes once the server is active.
    // TODO: This should be reliable (Quake sends it to each client's reliable message).
    level.broadcast.push(ServerCmd::LightStyle {
        id,
        value: value.as_bytes().unwrap_or_default().to_vec().into(),
    });

    Ok(())
}

fn builtin_walk_move(ctx: &mut ServerCtx<'_>, yaw: f32, dist: f32) -> Result<f32, ServerError> {
    let this_id = ctx.globals().self_;
    let did_move = crate::common::world::movement::walk_move(ctx, this_id, yaw, dist)?;

    // Restore after `move_step`, which can run touch functions.
    let worldspawn = ctx.worldspawn();
    let mut globals = ctx.globals_mut();
    globals.self_ = this_id;
    globals.world = worldspawn;

    Ok(if did_move { 1. } else { 0. })
}

/// Picks the next client for `checkclient` to return.
///
/// Cycles through the clients after `check`, skipping any which are dead or have `notarget`.
/// If no other client is suitable, returns `check`.
///
/// Equivalent to `PF_newcheckclient`.
fn new_check_client(ctx: &ServerCtx<'_>, check: usize) -> Result<usize, ServerError> {
    let max_clients = ctx.level().max_clients.max(1);
    let check = check.clamp(1, max_clients);

    let mut i = check;
    loop {
        i = if i == max_clients { 1 } else { i + 1 };

        if i == check {
            // Didn't find anything else.
            break;
        }

        let Some(ent_id) = ctx.edicts().get(i as u16) else {
            continue;
        };

        if ctx.player(ent_id)?.health <= 0. || ctx.phys(ent_id)?.has_flag(EntityFlags::NO_TARGET) {
            continue;
        }

        break;
    }

    Ok(i)
}

/// Returns a client that `self` might be able to see, or world.
///
/// Monsters use this to look for a player to attack. It only checks one client every 0.1s.
///
/// Equivalent to `PF_checkclient`
fn builtin_check_client(ctx: &mut ServerCtx<'_>) -> Result<Entity, ServerError> {
    const CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);

    let time = ctx.time();
    if time.saturating_sub(ctx.level().last_check_time) >= CHECK_INTERVAL {
        let check = new_check_client(ctx, ctx.level().last_check_client)?;

        // Remember what the new client might be able to see from where it is now.
        let mut check_pvs = std::mem::take(&mut ctx.level_mut().check_pvs);
        let check_org = ctx.edicts().get(check as u16).and_then(|ent| ctx.view_origin(ent).ok());
        match (ctx.vis(), check_org) {
            (Some(vis), Some(org)) => vis.leaf_pvs(org, &mut check_pvs),
            _ => check_pvs.clear(),
        }

        let mut level = ctx.level_mut();
        level.last_check_client = check;
        level.last_check_time = time;
        level.check_pvs = check_pvs;
    }

    let check_id = ctx.edicts().get(ctx.level().last_check_client as u16);

    let mut visible = match check_id {
        Some(check_id) => ctx.player(check_id)?.health > 0.,
        None => false,
    };

    // Like Quake, `self` can only find the client if its eye is in the client's PVS.
    if visible
        && let Some(vis) = ctx.vis()
        && let Ok(view) = ctx.view_origin(ctx.globals().self_)
    {
        visible = vis.point_visible(view, &ctx.level().check_pvs);
    }

    Ok(match check_id {
        Some(check_id) if visible => check_id,
        _ => ctx.worldspawn(),
    })
}

fn builtin_make_static(ctx: &mut ServerCtx<'_>, ent: Entity) -> Result<(), ServerError> {
    if !ctx.exists(ent) {
        error!("Tried to call `make_static` on a non-existant entity");
        return Ok(());
    }

    let render = ctx.render(ent)?;
    let phys = ctx.phys(ent)?;
    let (model_name, frame_id, colormap, skin_id, origin, angles) = (
        render.model.clone(),
        render.frame as _,
        render.colormap as _,
        render.skin as _,
        phys.origin,
        phys.angles,
    );

    // Even though there is a `ModelId` field, it seems like quake searches for the model in the
    // precache manually
    let model_id = ctx.level().model_index(model_name)? as _;

    // Static entities are part of the sign-on message, so clients get them when they connect.
    // TODO: FitzQuake's alpha, from the entity's `alpha` field.
    let state = EntityState {
        model_id,
        frame_id,
        colormap,
        skin_id,
        origin,
        angles,
        ..EntityState::uninitialized()
    };
    ctx.level_mut().init.push(ServerCmd::SpawnStatic { state });

    ctx.free(ent)?;

    Ok(())
}

fn builtin_move_to_goal(ctx: &mut ServerCtx<'_>, dist: f32) -> Result<f32, ServerError> {
    let this_id = ctx.globals().self_;
    // TODO: `movetogoal` seemingly doesn't return anything in Quake should we remove this?
    let did_move = crate::common::world::movement::move_to_goal(ctx, this_id, dist)?;
    Ok(if did_move { 1. } else { 0. })
}

/// `addstat` (DarkPlaces `#232`), which sends an entity field to the client's CSQC as a stat.
///
/// The server doesn't send stats to CSQC, and doesn't advertise any extension that provides
/// `addstat`, so this is added hidden: this stub only exists as a hack so Arcane Dimensions can
/// run. Its `worldspawn` calls `addstat` unconditionally whenever `pr_checkextension` is set, and an
/// unknown builtin there would abort the rest of `worldspawn`.
#[derive(Debug, Clone, Copy, Default)]
pub struct StatsExtension;

/// The numbers of [`StatsExtension`]'s builtins.
static STATS_BUILTINS: BuiltinListDefs = BuiltinListDefs(&[(232, "addstat")]);

impl SeismonExtension for StatsExtension {
    fn defs(&self) -> Option<&'static dyn QcDefs> {
        Some(&STATS_BUILTINS)
    }

    fn builtins<N: 'static>(&self, ns: &mut NamespaceBuilder<'_, N>) {
        ns.register("addstat", |_index: f32, _type: f32, _field: Fld| {});
    }
}

#[cfg(test)]
mod tests {
    use bevy_mod_scripting::bindings::AppScriptFunctionRegistry;

    use super::*;

    #[test]
    fn extension_builtins_are_registered() {
        let mut app = App::new();
        super::super::register_builtins(&mut app);
        let registry = app.world().resource::<AppScriptFunctionRegistry>().read();
        let names = registry
            .iter_type(TypeId::of::<SsqcBuiltins>())
            .map(|(key, _)| key.name.to_string())
            .collect::<Vec<_>>();
        for builtin in crate::common::qc::ext::ext_builtin_names()
            .iter()
            .map(String::as_str)
            .chain(["addstat"])
        {
            assert!(
                names.iter().any(|name| name == builtin),
                "{builtin} isn't registered for SSQC",
            );
        }
    }
}
