//! Full CSQC's view builtins (`clearscene`, `setproperty`, `renderscene`, `project` etc.), which
//! set up [`CsqcScene`].

use bevy::prelude::*;
use bevy_mod_scripting::bindings::NamespaceBuilder;
use bevy_mod_scripting_qcvm::{builtin_argc, builtin_vector_arg};

use crate::{
    client::{
        Connection,
        csqc::{
            render,
            scene::{
                CsqcScene, CsqcView, default_view, physical_screen_size, vf, virtual_screen_size,
            },
        },
    },
    common::qc::{
        QcValue,
        storage::ref_entity,
        stub::{Any, Ent, S, Vec3Arg, string},
        with_vm_ctx,
    },
};

fn flag(b: bool) -> Vec3 {
    Vec3::new(if b { 1. } else { 0. }, 0., 0.)
}

fn float(f: f32) -> Vec3 {
    Vec3::new(f, 0., 0.)
}

/// The client's view angles, which `VF_CL_VIEWANGLES` reads and writes.
fn client_angles(world: &World) -> Vec3 {
    world
        .get_resource::<Connection>()
        .and_then(Connection::client_state)
        .map(|state| {
            let angles = state.look_angles;
            Vec3::new(angles.pitch_deg, angles.yaw_deg, angles.roll_deg)
        })
        .unwrap_or_default()
}

fn set_client_angles(world: &mut World, f: impl FnOnce(&mut Vec3)) {
    let mut angles = client_angles(world);
    f(&mut angles);
    if let Some(mut conn) = world.get_resource_mut::<Connection>()
        && let Some(state) = conn.client_state_mut()
    {
        state.look_angles.pitch_deg = angles.x;
        state.look_angles.yaw_deg = angles.y;
        state.look_angles.roll_deg = angles.z;
    }
}

/// `getproperty`: the view property `property`, as a vector (QuakeC reads floats from its first
/// component), like FTEQW's `PF_R_GetViewFlag`.
pub fn get_property(world: &mut World, property: i32) -> Vec3 {
    let view = match world.get_resource::<CsqcScene>() {
        Some(scene) => scene.view.clone(),
        None => return Vec3::ZERO,
    };
    let fov = view.fov();
    match property {
        vf::FOV => fov.extend(0.),
        vf::FOV_X => float(fov.x),
        vf::FOV_Y => float(fov.y),
        vf::AFOV => float(view.afov),
        vf::ORIGIN => view.origin,
        vf::ORIGIN_X..=vf::ORIGIN_Z => float(view.origin[(property - vf::ORIGIN_X) as usize]),
        vf::ANGLES => view.angles,
        vf::ANGLES_X..=vf::ANGLES_Z => float(view.angles[(property - vf::ANGLES_X) as usize]),
        vf::CL_VIEWANGLES_V => client_angles(world),
        vf::CL_VIEWANGLES_X..=vf::CL_VIEWANGLES_Z => {
            float(client_angles(world)[(property - vf::CL_VIEWANGLES_X) as usize])
        }
        vf::VIEWPORT | vf::SIZE => view.size.extend(0.),
        vf::SIZE_X => float(view.size.x),
        vf::SIZE_Y => float(view.size.y),
        vf::MIN => view.min.extend(0.),
        vf::MIN_X => float(view.min.x),
        vf::MIN_Y => float(view.min.y),
        vf::MINDIST => float(view.min_dist),
        vf::MAXDIST => float(view.max_dist),
        vf::DRAWWORLD => flag(view.draw_world),
        vf::ENGINESBAR => flag(view.draw_engine_sbar),
        vf::DRAWCROSSHAIR => flag(view.draw_crosshair),
        vf::PERSPECTIVE => flag(view.perspective),
        // There's only ever one player on this client.
        vf::ACTIVESEAT => Vec3::ZERO,
        vf::SCREENVSIZE => virtual_screen_size(world).extend(0.),
        vf::SCREENPSIZE => physical_screen_size(world).extend(0.),
        _ => {
            debug!("getproperty: view property {property} isn't supported");
            Vec3::ZERO
        }
    }
}

/// `setproperty`: sets the view property `property` to `value` (and `value2`, for the properties
/// that take two vectors), like FTEQW's `PF_R_SetViewFlag`.
pub fn set_property(world: &mut World, property: i32, value: Vec3, value2: Vec3) {
    match property {
        vf::CL_VIEWANGLES_V => return set_client_angles(world, |angles| *angles = value),
        vf::CL_VIEWANGLES_X..=vf::CL_VIEWANGLES_Z => {
            let axis = (property - vf::CL_VIEWANGLES_X) as usize;
            return set_client_angles(world, |angles| angles[axis] = value.x);
        }
        _ => {}
    }

    let Some(mut scene) = world.get_resource_mut::<CsqcScene>() else {
        return;
    };
    let view = &mut scene.view;
    let p = value.x;
    match property {
        vf::FOV => {
            view.afov = 0.;
            view.fov = value.truncate();
        }
        vf::FOV_X => {
            view.afov = 0.;
            view.fov.x = p;
        }
        vf::FOV_Y => {
            view.afov = 0.;
            view.fov.y = p;
        }
        vf::AFOV => {
            view.afov = p;
            view.fov = Vec2::ZERO;
        }
        vf::ORIGIN => view.origin = value,
        vf::ORIGIN_X..=vf::ORIGIN_Z => view.origin[(property - vf::ORIGIN_X) as usize] = p,
        vf::ANGLES => view.angles = value,
        vf::ANGLES_X..=vf::ANGLES_Z => view.angles[(property - vf::ANGLES_X) as usize] = p,
        vf::VIEWPORT => {
            view.min = value.truncate();
            view.size = value2.truncate();
        }
        vf::SIZE => view.size = value.truncate(),
        vf::SIZE_X => view.size.x = p,
        vf::SIZE_Y => view.size.y = p,
        vf::MIN => view.min = value.truncate(),
        vf::MIN_X => view.min.x = p,
        vf::MIN_Y => view.min.y = p,
        vf::MINDIST => view.min_dist = p,
        vf::MAXDIST => view.max_dist = p,
        vf::DRAWWORLD => view.draw_world = p != 0.,
        vf::ENGINESBAR => view.draw_engine_sbar = p != 0.,
        vf::DRAWCROSSHAIR => view.draw_crosshair = p != 0.,
        vf::PERSPECTIVE => view.perspective = p != 0.,
        // There's only ever one player on this client, and its entity is always the view.
        vf::ACTIVESEAT | vf::VIEWENTITY => {}
        _ => debug!("setproperty: view property {property} isn't supported"),
    }
}

fn view(world: &World) -> CsqcView {
    world.get_resource::<CsqcScene>().map(|scene| scene.view.clone()).unwrap_or_default()
}

pub fn register<N: 'static>(ns: &mut NamespaceBuilder<'_, N>) {
    ns.register("clearscene", || {
        with_vm_ctx(|ctx| {
            let view = default_view(ctx.world);
            if let Some(mut scene) = ctx.world.get_resource_mut::<CsqcScene>() {
                scene.clear(view);
            }
            Ok(())
        })
    })
    .register(
        "setproperty",
        |property: f32,
         _va0: Any,
         _va1: Any,
         _va2: Any,
         _va3: Any,
         _va4: Any,
         _va5: Any,
         _va6: Any| {
            let argc = builtin_argc();
            let value = builtin_vector_arg(1).unwrap_or_default();
            let value2 = builtin_vector_arg(2).unwrap_or_default();
            with_vm_ctx(|ctx| {
                // FTEQW reads the property instead without a value.
                if argc < 2 {
                    warn!("setproperty called without a value");
                    return Ok(get_property(ctx.world, property as i32).x);
                }
                set_property(ctx.world, property as i32, value, value2);
                Ok(1.)
            })
        },
    )
    .register("getproperty", |property: f32| {
        with_vm_ctx(|ctx| Ok(get_property(ctx.world, property as i32).to_array()))
    })
    .register("renderscene", || {
        with_vm_ctx(|ctx| {
            if let Some(mut scene) = ctx.world.get_resource_mut::<CsqcScene>() {
                if scene.rendered_this_frame {
                    warn_once!("renderscene: only one view per frame is supported");
                }
                scene.rendered_this_frame = true;
            }
            Ok(())
        })
    })
    .register("addentity", |e: Ent| {
        with_vm_ctx(|ctx| render::add_entity(ctx.world, ctx.root, ref_entity(&e)?))
    })
    .register("addentities", |mask: f32| {
        with_vm_ctx(|ctx| render::add_entities(ctx.world, ctx.root, mask as i32))
    })
    .register("makestatic", |e: Ent| {
        with_vm_ctx(|ctx| render::make_static(ctx.world, ctx.root, ref_entity(&e)?))
    })
    .register("setattachment", |e: Ent, tag: Ent, tag_name: S| {
        with_vm_ctx(|ctx| {
            let entity = ref_entity(&e)?;
            let tag = ref_entity(&tag)?;
            // MDLs don't have tags, so entities are attached to the tag entity's origin.
            if !string(&tag_name).is_empty() {
                warn_once!("setattachment: models don't have tags, so attaching to the origin");
            }
            for (name, value) in
                [("tag_entity", QcValue::Entity(tag)), ("tag_index", QcValue::Float(0.))]
            {
                if ctx.storage.field_kind(ctx.world, name).is_some() {
                    ctx.set_field(entity, name, value)?;
                }
            }
            Ok(())
        })
    })
    .register("project", |point: Vec3Arg| {
        with_vm_ctx(|ctx| Ok(view(ctx.world).project(point.into()).to_array()))
    })
    .register("unproject", |point: Vec3Arg| {
        with_vm_ctx(|ctx| Ok(view(ctx.world).unproject(point.into()).to_array()))
    });
}
