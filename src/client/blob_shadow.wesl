// A soft shadow under a model, drawn as a box that darkens the surfaces inside it.
//
// The box is in Quake space (local +Z is up). Its top is slightly above the model's feet and it
// extends down from there, so floors under the model are darkened, fading out as they get further
// below the feet. Anything above the box (the model's own body) is left alone.
//
// There are two kinds of shadow (see `blob_shadow.rs`):
// - Blob: a soft circle straight down.
// - Ellipsoid: the model is approximated by an ellipsoid sitting on its feet, which softly blocks
//   light coming from the direction the light grid (irradiance volume) says it comes from.

import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_functions::{get_local_from_world, get_tag, get_world_from_local},
    mesh_view_bindings::{fog, view},
    view_transformations::{frag_coord_to_ndc, position_ndc_to_world},
};

@if(DEPTH_PREPASS)
import bevy_pbr::prepass::utils::prepass_depth;

@if(DISTANCE_FOG)
import bevy_pbr::render::pbr_functions::apply_fog;

@if(IRRADIANCE_VOLUME)
import bevy_pbr::{
    light_probe::irradiance_volume::irradiance_volume_light,
    render::clustered_forward::{
        ClusterableObjectIndexRanges,
        unpack_clusterable_object_index_ranges,
        view_fragment_cluster_index,
    },
};

struct BlobShadowMaterial {
    // The darkness at the centre of the shadow, from 0 to 1.
    opacity: f32,
    // The height of the model's feet in the box's local space (-0.5 is the bottom, 0.5 the top).
    feet_z: f32,
    // 0: blob, 1: ellipsoid.
    mode: u32,
    // The box's half-width relative to the shadow's radius.
    spread: f32,
    // How far either side of the model the light grid is sampled for its gradient, along Quake's
    // X and Y axes: one grid cell, in world units.
    gradient_offset: vec2f,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> material: BlobShadowMaterial;

// The lowest angle above the horizon that ellipsoid shadows are cast from. Lower light would cast
// long streaks, which look out of place.
const MIN_LIGHT_ELEVATION: f32 = 0.61; // ~35 degrees
// How much the light grid's gradient (which side is brighter) counts towards the light direction.
// Light grids without directional samples (`LIGHTGRID_OCTREE`) only have this.
const GRADIENT_WEIGHT: f32 = 1.5;
// How strongly the light direction leans the shadow, relative to how directional the light is.
const DIRECTIONALITY_SCALE: f32 = 2.5;
// Shadows fade out as the light (after exposure) gets this dark, as unlit models cast none.
const PRESENCE_DARK: f32 = 0.01;
const PRESENCE_LIT: f32 = 0.1;

fn luminance(rgb: vec3f) -> f32 {
    return dot(rgb, vec3(0.2126, 0.7152, 0.0722));
}

// The soft falloff of a shadow, by distance from its centre relative to its radius.
fn soft_circle(distance: f32) -> f32 {
    return 1.0 - smoothstep(0.35, 1.0, distance);
}

// A soft circle straight down.
fn blob(local: vec3f) -> f32 {
    return soft_circle(length(local.xy) * 2.0);
}

// The shadow at point `p` of the unit sphere at the origin, lit from direction `dir`. This is the
// blob's soft circle, cast along `dir` instead of straight down: the distance is how close the
// ray from `p` towards the light passes to the sphere's centre. Points between the sphere and the
// light aren't shadowed.
fn cast_soft_circle(p: vec3f, dir: vec3f) -> f32 {
    let along = dot(-p, dir);
    let closest = length(p + dir * along);
    return soft_circle(closest) * smoothstep(0.0, 0.5, along);
}

@if(IRRADIANCE_VOLUME)
fn grid_luminance(
    position: vec3f,
    N: vec3f,
    ranges: ptr<function, ClusterableObjectIndexRanges>,
) -> f32 {
    return luminance(irradiance_volume_light(position, N, ranges));
}

// The ellipsoid's shadow on the surface at `local` (the box's local space).
@if(IRRADIANCE_VOLUME)
fn ellipsoid(in: VertexOutput, world_position: vec3f, local: vec3f) -> f32 {
    let world_from_local = get_world_from_local(in.instance_index);
    let local_from_world = get_local_from_world(in.instance_index);

    // The ellipsoid sits on the feet. Its half-height is passed in the mesh tag.
    let half_height = bitcast<f32>(get_tag(in.instance_index));
    let radius = 0.5 / material.spread;
    let radii = vec3(radius, radius, half_height);
    let centre_local = vec3(0.0, 0.0, material.feet_z + half_height);
    let centre = (world_from_local * vec4(centre_local, 1.0)).xyz;

    // Quake's axes in world space.
    let up = normalize((world_from_local * vec4(0.0, 0.0, 1.0, 0.0)).xyz);
    let across = normalize((world_from_local * vec4(1.0, 0.0, 0.0, 0.0)).xyz);
    let along = normalize((world_from_local * vec4(0.0, 1.0, 0.0, 0.0)).xyz);

    // The light grid's ambient cube at the model. Its faces are along the world axes.
    let view_z = dot(
        vec4(
            view.view_from_world[0].z,
            view.view_from_world[1].z,
            view.view_from_world[2].z,
            view.view_from_world[3].z,
        ),
        vec4(world_position, 1.0),
    );
    let is_orthographic = view.clip_from_view[3].w == 1.0;
    var ranges = unpack_clusterable_object_index_ranges(
        view_fragment_cluster_index(in.position.xy, view_z, is_orthographic),
    );

    let px = grid_luminance(centre, vec3(1.0, 0.0, 0.0), &ranges);
    let nx = grid_luminance(centre, vec3(-1.0, 0.0, 0.0), &ranges);
    let py = grid_luminance(centre, vec3(0.0, 1.0, 0.0), &ranges);
    let ny = grid_luminance(centre, vec3(0.0, -1.0, 0.0), &ranges);
    let pz = grid_luminance(centre, vec3(0.0, 0.0, 1.0), &ranges);
    let nz = grid_luminance(centre, vec3(0.0, 0.0, -1.0), &ranges);
    let total = px + nx + py + ny + pz + nz;

    let presence = smoothstep(PRESENCE_DARK, PRESENCE_LIT, total / 6.0 * view.exposure);
    if presence <= 0.0 {
        return 0.0;
    }

    // Towards the light: the difference between opposite faces of the cube...
    let towards_cube = vec3(px - nx, py - ny, pz - nz) / total;

    // ...and towards the brighter side, for light grids without directional samples.
    let offset_across = across * material.gradient_offset.x;
    let offset_along = along * material.gradient_offset.y;
    let across_pos = grid_luminance(centre + offset_across, up, &ranges);
    let across_neg = grid_luminance(centre - offset_across, up, &ranges);
    let along_pos = grid_luminance(centre + offset_along, up, &ranges);
    let along_neg = grid_luminance(centre - offset_along, up, &ranges);
    let towards_gradient =
        across * (across_pos - across_neg) / max(across_pos + across_neg, 1e-6) +
        along * (along_pos - along_neg) / max(along_pos + along_neg, 1e-6);

    let towards = towards_cube + towards_gradient * GRADIENT_WEIGHT;
    let directionality = saturate(length(towards) * DIRECTIONALITY_SCALE);

    // Keep the light above the horizon, high enough that the shadow stays near the model.
    var dir = up;
    let horizontal = towards - up * dot(towards, up);
    if length(horizontal) > 1e-4 {
        let elevation = max(atan2(dot(towards, up), length(horizontal)), MIN_LIGHT_ELEVATION);
        dir = normalize(horizontal) * cos(elevation) + up * sin(elevation);
    }
    // Diffuse light casts a soft shadow straight down.
    dir = normalize(mix(up, dir, directionality));

    // In the ellipsoid's space, where it's the unit sphere.
    let p = (local - centre_local) / radii;
    let dir_ellipsoid = normalize((local_from_world * vec4(dir, 0.0)).xyz / radii);

    // Fade out towards the box's edges, in case the shadow is cut off by them.
    let edge = 1.0 - smoothstep(0.4, 0.5, max(abs(local.x), abs(local.y)));

    return cast_soft_circle(p, dir_ellipsoid) * presence * edge;
}

@if(IRRADIANCE_VOLUME)
fn falloff(in: VertexOutput, world_position: vec3f, local: vec3f) -> f32 {
    if material.mode == 1u {
        return ellipsoid(in, world_position, local);
    }
    return blob(local);
}

// Ellipsoid shadows need a light grid. `blob_shadow.rs` picks blobs when there isn't one, but the
// view may not have it yet.
@if(!IRRADIANCE_VOLUME)
fn falloff(in: VertexOutput, world_position: vec3f, local: vec3f) -> f32 {
    return blob(local);
}

@if(DEPTH_PREPASS)
fn shadow(in: VertexOutput) -> vec4f {
    // The visible surface behind this fragment of the box.
    let depth = prepass_depth(in.position, 0u);
    let world_position = position_ndc_to_world(frag_coord_to_ndc(vec4(in.position.xy, depth, 1.0)));
    let local = (get_local_from_world(in.instance_index) * vec4(world_position, 1.0)).xyz;

    // Derivatives must be taken before any non-uniform control flow.
    let surface_normal = normalize(cross(dpdx(world_position), dpdy(world_position)));

    if any(abs(local) > vec3(0.5)) {
        return vec4(0.0);
    }

    // Fades out as the surface gets further below the feet.
    let below = saturate((material.feet_z - local.z) / (material.feet_z + 0.5));
    let height = 1.0 - below * below;

    // Only darkens surfaces facing up or down, so walls inside the box don't get streaks.
    let world_up =
        normalize((get_world_from_local(in.instance_index) * vec4(0.0, 0.0, 1.0, 0.0)).xyz);
    let facing = smoothstep(0.4, 0.8, abs(dot(surface_normal, world_up)));

    let alpha = material.opacity * falloff(in, world_position, local) * height * facing;

    // Blending towards black darkens the surface. In fog, the fog in front of the surface
    // shouldn't be darkened, so blend towards the fog's contribution instead.
    var color = vec4(0.0, 0.0, 0.0, alpha);
@if(DISTANCE_FOG)
    color = apply_fog(fog, color, world_position, view.world_position, in.position.xy);
    return color;
}

// Without a depth prepass there's no surface to darken.
@if(!DEPTH_PREPASS)
fn shadow(in: VertexOutput) -> vec4f {
    return vec4(0.0);
}

@fragment
fn fragment(in: VertexOutput) -> @location(0) vec4f {
    return shadow(in);
}
