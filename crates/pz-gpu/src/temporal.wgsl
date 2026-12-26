// What an upscaler reads besides the image: how deep each pixel is, and from
// where it comes in the image before (`temporal.rs`).

struct Params {
    // Pixels of this image for each one of the screen, and the screen's
    // height.
    pixels: vec2<f32>,
    screen_height: f32,
    // The camera between the two images: a point of the screen was at
    // itself + itself * grow + shift before.
    grow: f32,
    shift: vec2<f32>,
    // How far this image's geometry is moved, in its pixels.
    jitter: vec2<f32>,
};

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var depth: texture_depth_2d;
@group(0) @binding(2) var marks: texture_2d<u32>;

// From a pixel (rows bottom-up, as GL keeps a texture) to where it was, for
// something that itself was `own` (screen pixels) away.
fn motion(at: vec2<f32>, own: vec2<f32>) -> vec2<f32> {
    let q = (at - p.jitter) / p.pixels;
    let screen = vec2<f32>(q.x, p.screen_height - q.y);
    let before = screen * p.grow + p.shift + own;
    return vec2<f32>(before.x, -before.y) * p.pixels;
}

struct Inputs {
    @location(0) depth: f32,
    @location(1) motion: vec2<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32(i & 1u) * 4.0 - 1.0, f32(i >> 1u) * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_inputs(@builtin(position) at: vec4<f32>) -> Inputs {
    var o: Inputs;
    o.depth = textureLoad(depth, vec2<i32>(at.xy), 0);
    o.motion = motion(at.xy, vec2<f32>(0.0));
    return o;
}

// What moves by itself: a box around it, where its own pixels are the ones
// that carry its mark.
struct Mover {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) own: vec2<f32>,
    @location(1) @interpolate(flat) mark: u32,
};

@vertex
fn vs_mover(@builtin(vertex_index) i: u32, @location(0) box: vec4<f32>, @location(1) own: vec2<f32>, @location(2) mark: u32) -> Mover {
    let corner = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let screen = mix(box.xy, box.zw, corner);
    let at = vec2<f32>(screen.x, p.screen_height - screen.y) * p.pixels;
    let size = vec2<f32>(textureDimensions(marks));
    var o: Mover;
    o.pos = vec4<f32>(at.x / size.x * 2.0 - 1.0, 1.0 - at.y / size.y * 2.0, 0.0, 1.0);
    o.own = own;
    o.mark = mark;
    return o;
}

@fragment
fn fs_mover(in: Mover) -> @location(0) vec2<f32> {
    if textureLoad(marks, vec2<i32>(in.pos.xy), 0).r != in.mark {
        discard;
    }
    return motion(in.pos.xy, in.own);
}
