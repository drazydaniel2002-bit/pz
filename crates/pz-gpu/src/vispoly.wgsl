// VisibilityPolygon2's shaders: `visPolygon` (the shadow triangles into
// the blur target) and `visibilityBlur` (the darkening over the world).
// Texture targets are drawn with clip-space y flipped, so a fragment's
// position addresses a texture target the way GL's gl_FragCoord does.

struct Vis {
    // ModelViewProjection (column major), y flipped for texture targets.
    mvp: mat4x4<f32>,
    // screenSize, displayOrigin.
    a: vec4<f32>,
    // displaySize, texSize.
    b: vec4<f32>,
    // TextureSize, zoom, opacityScale.
    c: vec4<f32>,
    // The main target's height when drawing into it (gl_FragCoord.y counts
    // from the bottom there), else 0.
    d: vec4<f32>,
};

@group(0) @binding(0) var<uniform> u: Vis;

// visPolygon.vert / visPolygon.frag.

struct PolyOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) dist: f32,
    @location(1) depth: f32,
};

@vertex
fn vs_polygon(@location(0) position: vec3<f32>, @location(1) dist: f32, @location(2) depth: f32) -> PolyOut {
    var o: PolyOut;
    o.dist = dist;
    o.depth = depth - 0.0001;
    o.pos = u.mvp * vec4<f32>(position, 1.0);
    return o;
}

struct PolyFrag {
    @location(0) colour: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_polygon(i: PolyOut) -> PolyFrag {
    let d = min(i.dist, 1.0);
    var o: PolyFrag;
    o.depth = i.depth;
    o.colour = vec4<f32>(d, d, d, 1.0);
    return o;
}

// visibilityBlur.vert over RenderTarget.DrawFullScreenQuad's quad
// (positions -1..1, drawn as 2 * (position - 0.5)).

@group(2) @binding(0) var depth_tex: texture_2d<f32>;

@vertex
fn vs_blur(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    // Indices 0, 1, 2, 1, 3, 2 of (-1,-1), (-1,1), (1,-1), (1,1).
    var idx = array<u32, 6>(0u, 1u, 2u, 1u, 3u, 2u);
    var p = array<vec2<f32>, 4>(vec2<f32>(-1.0, -1.0), vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0));
    let q = p[idx[i]];
    // The quad's depth (1.0) is replaced by gl_FragDepth.
    return vec4<f32>(2.0 * (q - vec2<f32>(0.5, 0.5)), 0.0, 1.0);
}

const BASE_OPACITY: f32 = 0.022;

struct BlurFrag {
    @location(0) colour: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_blur(@builtin(position) frag: vec4<f32>) -> BlurFrag {
    // d.y: the target's pixels for each one of the screen.
    var fc = frag.xy / u.d.y;
    if (u.d.x > 0.0) {
        fc.y = u.d.x - fc.y;
    }
    let screen_uv = (fc - u.a.zw) / u.b.xy;
    // The original adds up the alpha of the 25 texels of `visBlur` around
    // each pixel. The texture is GL_R8, which has no alpha: it reads 1
    // everywhere, and so the darkness is the same all over. That was most of
    // what a frame cost a small card, for a constant.
    let alpha = 1.0;

    // The depth texture: GL_NEAREST, GL_REPEAT.
    let dims = vec2<f32>(textureDimensions(depth_tex));
    let texel = vec2<i32>(floor(fract(screen_uv) * dims));
    var o: BlurFrag;
    o.depth = textureLoad(depth_tex, texel, 0).r;
    o.colour = vec4<f32>(0.0, 0.0, 0.0, alpha * (BASE_OPACITY * u.c.w));
    return o;
}
