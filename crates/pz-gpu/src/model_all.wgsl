enable wgpu_binding_array;

@group(0) @binding(0) var<storage, read> model_blocks: array<Model>;
@group(0) @binding(1) var<storage, read> bones_blocks: array<Bones>;
@group(0) @binding(2) var samplers: binding_array<sampler, 16>;
@group(1) @binding(0) var textures: binding_array<texture_2d<f32>, TEXTURES>;

fn texel(draw: u32, uv: vec2<f32>) -> vec4<f32> {
    let ids = model_blocks[draw].ids;
    return textureSampleBias(textures[ids.x], samplers[ids.y], uv, MIP_BIAS);
}

// Both kinds of mesh have the vertices of a skinned one; the first bone of a
// static one is -1. The instance is the draw.
@vertex
fn vs_any(@builtin(instance_index) draw: u32, @location(0) pos: vec3<f32>, @location(1) normal: vec3<f32>, @location(2) w: vec4<f32>, @location(3) idx: vec4<f32>, @location(4) uv: vec2<f32>) -> VsOut {
    if (idx.x < 0.0) {
        return static_vertex(draw, pos, normal, uv);
    }
    return skinned_vertex(draw, pos, normal, w, idx, uv);
}

