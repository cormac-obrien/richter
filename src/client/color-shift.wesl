import bevy_core_pipeline::fullscreen_vertex_shader::FullscreenVertexOutput;

@group(0) @binding(0)
var screen_texture: texture_2d<f32>;
@group(0) @binding(1)
var texture_sampler: sampler;
struct ComputedColorShift {
    // sRGB color, with the strength of the shift in the alpha channel.
    color: vec4<f32>,
}
@group(0) @binding(2)
var<uniform> shift: ComputedColorShift;

fn linear_to_srgb(color: vec3<f32>) -> vec3<f32> {
    let c = max(color, vec3<f32>(0.0));
    let low = c * 12.92;
    let high = 1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(high, low, c <= vec3<f32>(0.0031308));
}

fn srgb_to_linear(color: vec3<f32>) -> vec3<f32> {
    let low = color / 12.92;
    let high = pow((color + 0.055) / 1.055, vec3<f32>(2.4));
    return select(high, low, color <= vec3<f32>(0.04045));
}

@fragment
fn main(in: FullscreenVertexOutput) -> @location(0) vec4<f32> {
    let in_color = textureSample(screen_texture, texture_sampler, in.uv);

    // Quake blends in gamma space.
    // TODO: Allow blending in other colourspaces
    let shifted = mix(linear_to_srgb(in_color.rgb), shift.color.rgb, shift.color.a);

    // The alpha is preserved so that the transparent parts of the overlay camera stay transparent.
    return vec4<f32>(srgb_to_linear(shifted), in_color.a);
}
