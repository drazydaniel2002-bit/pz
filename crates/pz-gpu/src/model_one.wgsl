@group(0) @binding(0) var<uniform> model_block: Model;
@group(0) @binding(1) var<uniform> bones_block: Bones;
@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var tex_sampler: sampler;

fn texel(draw: u32, uv: vec2<f32>) -> vec4<f32> {
    return textureSampleBias(tex, tex_sampler, uv, MIP_BIAS);
}

@vertex
fn vs_static(@location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) uv: vec2<f32>) -> VsOut {
    return static_vertex(0u, pos, normal, uv);
}

@vertex
fn vs_skinned(@location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) w: vec4<f32>, @location(3) idx: vec4<f32>, @location(4) uv: vec2<f32>) -> VsOut {
    return skinned_vertex(0u, pos, normal, w, idx, uv);
}

