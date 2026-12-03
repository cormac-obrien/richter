// Quake's sky, as flat layers above the map. Has the same bindings as `bevy_trenchbroom`'s
// `quake_sky.wesl`, which this replaces.

import bevy_pbr::render::{
    forward_io::VertexOutput,
    mesh_view_bindings::{fog, globals, view},
    mesh_view_types::FOG_MODE_OFF,
};

struct QuakeSkyMaterial {
    fg_scroll: vec2f,
    bg_scroll: vec2f,
    texture_scale: f32,
    // Unused, but part of the layout.
    sphere_scale: vec3f,
    // How much of the fog colour to blend into the sky, as QuakeSpasm's `r_skyfog`.
    sky_fog: f32,
    // Non-zero to draw `skybox` instead of the layers.
    has_skybox: u32,
}

@group(constants::MATERIAL_BIND_GROUP) @binding(0) var<uniform> material: QuakeSkyMaterial;

// The left half of the sky texture: clouds.
@group(constants::MATERIAL_BIND_GROUP) @binding(1) var fg_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(2) var fg_sampler: sampler;

// The right half: the sky behind them.
@group(constants::MATERIAL_BIND_GROUP) @binding(3) var bg_texture: texture_2d<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(4) var bg_sampler: sampler;

// A skybox, e.g. from worldspawn's `sky` key, laid out like Bevy's `Skybox`.
@group(constants::MATERIAL_BIND_GROUP) @binding(5) var skybox_texture: texture_cube<f32>;
@group(constants::MATERIAL_BIND_GROUP) @binding(6) var skybox_sampler: sampler;

// `TrenchBroomConfig::scale`
const QUAKE_UNITS_PER_METRE: f32 = 39.37008;

// Heights of the layers, in Quake units.
const SKY_HEIGHT: f32 = 6000.;
const CLOUD_HEIGHT: f32 = 2500.;
// Takes the place of the sky layer when looking down. It's above the origin too.
const GROUND_HEIGHT: f32 = 2500.;

// The size of one repeat of a layer, in Quake units: 128 texels of 60 units.
const LAYER_SIZE: f32 = 128. * 60.;
// How far from the horizon, as the vertical part of the view direction, the sky fades in.
const HORIZON_FADE: f32 = 0.08;
// Clouds at least this luminous hide the sky completely.
const CLOUD_OPAQUE_LUMINANCE: f32 = 0.1;

// From Bevy's Y-up metres to Quake's Z-up units.
fn to_quake(v: vec3f) -> vec3f {
    return vec3f(-v.z, -v.x, v.y) * QUAKE_UNITS_PER_METRE;
}

// Where the line through `origin` along `dir` crosses the horizontal plane at `height`.
fn layer_uv(origin: vec3f, dir: vec3f, height: f32) -> vec2f {
    let hit = origin + dir * ((height - origin.z) / dir.z);
    return hit.xy / LAYER_SIZE * material.texture_scale;
}

@fragment
fn fragment(mesh: VertexOutput) -> @location(0) vec4f {
    var color: vec3f;
    if material.has_skybox != 0u {
        let dir = normalize(mesh.world_position.xyz - view.world_position);
        // Cube maps are left-handed, so negate z, as Bevy's `Skybox` does.
        color = textureSample(skybox_texture, skybox_sampler, dir * vec3f(1., 1., -1.)).rgb;
    } else {
        color = layers(mesh);
    }

    // Distance fog would hide the sky completely, so blend in a fixed amount of the fog colour.
    // `fog` only exists when the view has fog.
    @if(DISTANCE_FOG)
    if fog.mode != FOG_MODE_OFF {
        color = mix(color, fog.base_color.rgb, clamp(material.sky_fog * fog.base_color.a, 0., 1.));
    }

    return vec4f(color, 1.);
}

// The classic sky: two scrolling layers from the map's sky texture.
fn layers(mesh: VertexOutput) -> vec3f {
    // This is calculated per fragment to be correct on sky surfaces that aren't parallel to the
    // layers, such as walls.
    let position = to_quake(mesh.world_position.xyz);
    var dir = normalize(position - to_quake(view.world_position));
    // Avoid dividing by zero at the horizon.
    if abs(dir.z) < 1e-4 {
        dir.z = 1e-4;
    }

    let is_ground = dir.z < 0.;
    let horizon = abs(dir.z) / HORIZON_FADE;

    let sky_uv = layer_uv(position, dir, select(SKY_HEIGHT, GROUND_HEIGHT, is_ground))
        + select(globals.time * material.bg_scroll, vec2f(0.), is_ground);
    let cloud_uv = layer_uv(position, dir, CLOUD_HEIGHT) + globals.time * material.fg_scroll;

    // The horizon is the colour of the first texel of the whole sky texture.
    let distant = textureLoad(fg_texture, vec2i(0), 0);
    let sky = mix(distant, textureSample(bg_texture, bg_sampler, sky_uv), min(horizon, 1.));

    // No clouds below the horizon. Above it they're brightened, by up to half again.
    let cloud_strength = select(clamp(horizon, 0., 1.5), 0., is_ground);
    let cloud = textureSample(fg_texture, fg_sampler, cloud_uv) * cloud_strength;

    let luminance = dot(cloud.rgb, vec3f(0.2126729, 0.7151522, 0.0721750));
    let blend = clamp(luminance / CLOUD_OPAQUE_LUMINANCE, 0., 1.);

    return mix(sky.rgb, cloud.rgb, blend);
}
