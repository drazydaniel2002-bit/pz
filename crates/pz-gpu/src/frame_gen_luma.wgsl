// The luma pyramid frame generation searches in: each level is half the
// one above, from the world image down to an eighth of it.

@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_samp: sampler;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
}

// The target texel's centre falls between four source texels, so one
// linear tap is their average.
fn tap(pos: vec4<f32>) -> vec4<f32> {
    return textureSampleLevel(src_tex, src_samp, pos.xy * 2.0 / vec2<f32>(textureDimensions(src_tex)), 0.0);
}

@fragment
fn fs_luma(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(dot(tap(pos).rgb, vec3<f32>(0.299, 0.587, 0.114)), 0.0, 0.0, 1.0);
}

@fragment
fn fs_half(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4<f32>(tap(pos).r, 0.0, 0.0, 1.0);
}
