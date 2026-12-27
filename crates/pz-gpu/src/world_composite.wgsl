// `chunkShader`; appended to world.wgsl.

struct DepthOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@group(2) @binding(0) var chunk_depth: texture_2d<f32>;

@fragment
fn fs_composite(in: VsOut) -> DepthOut {
    let c = textureSampleBias(diffuse, diffuse_sampler, in.uv, MIP_BIAS) * in.col;
    if (!alpha_pass(c.a)) {
        discard;
    }
    // The depth texture is sampled GL_NEAREST. At twice the size a pixel is
    // right between two of its texels: always the second one, however `uv`
    // was rounded. Some cards are off by more than a hundredth of a texel;
    // a sixteenth is still less than any other zoom of the game leaves.
    let size = vec2<f32>(textureDimensions(chunk_depth));
    let texel = vec2<i32>(clamp(floor(in.uv * size + 0.0625), vec2<f32>(0.0), size - 1.0));
    let d = textureLoad(chunk_depth, texel, 0).r;
    var o: DepthOut;
    o.color = c;
    o.depth = in.depth.x + d;
    return o;
}
