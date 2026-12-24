// Frame generation for the isometric world.
//
// Every pass works in output pixels, origin top left. `prev` and `cur` are
// two consecutive world images (after the screen pass, before the UI). The
// camera's movement between them is known exactly, so motion is searched
// for only where the two images do not match under it: the blocks holding
// something that moves by itself.

struct Params {
    size: vec2<f32>,
    // Camera motion prev -> cur: cur = scale * prev + shift.
    shift: vec2<f32>,
    scale: f32,
    // The wanted image's place between prev (0) and cur (1).
    t: f32,
    // 1 when the camera moves every pixel by the same whole number.
    whole: f32,
    pad: f32,
};

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var prev_tex: texture_2d<f32>;
@group(0) @binding(3) var cur_tex: texture_2d<f32>;
@group(0) @binding(4) var prev_l1: texture_2d<f32>;
@group(0) @binding(5) var cur_l1: texture_2d<f32>;
@group(0) @binding(6) var prev_l2: texture_2d<f32>;
@group(0) @binding(7) var cur_l2: texture_2d<f32>;
@group(0) @binding(8) var prev_l3: texture_2d<f32>;
@group(0) @binding(9) var cur_l3: texture_2d<f32>;
// Blocks of BLOCK pixels of `cur`: motion prev -> cur, its matching error,
// and 1 when the block moves by itself (not with the camera).
@group(0) @binding(10) var flow_tex: texture_2d<f32>;

const BLOCK: f32 = 8.0;
// The worst match a block's motion is believed with. Ground an object just
// uncovered matches nothing in prev.
const BELIEVED: f32 = 0.045;
// Per pixel error (0..1) under which two images show the same thing.
const SAME: f32 = 0.03;
// How much a moving object that explains a pixel is preferred over the
// background, which may match as well when the object is thin.
const FRONT: f32 = 0.05;
// A longer path away from the camera's motion has to match better.
const UNKNOWN: f32 = 1000.0;
const LENGTH: f32 = 0.0001;

@vertex
fn vs_full(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let xy = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(xy * 2.0 - 1.0, 0.0, 1.0);
}

// Where the static world point at `c` of cur was in prev.
fn camera_before(c: vec2<f32>) -> vec2<f32> {
    return (c - p.shift) / p.scale;
}

// The camera's motion for the static world point at `x` of the wanted image.
fn camera_motion(x: vec2<f32>) -> vec2<f32> {
    if (p.whole > 0.5) {
        return p.shift;
    }
    let a = (x - p.t * p.shift) / (1.0 + p.t * (p.scale - 1.0));
    return p.scale * a + p.shift - a;
}

fn cell(x: vec2<f32>) -> vec4<f32> {
    let grid = vec2<i32>(textureDimensions(flow_tex));
    return textureLoad(flow_tex, clamp(vec2<i32>(floor(x / BLOCK)), vec2<i32>(0), grid - 1), 0);
}

fn luma(tex: texture_2d<f32>, x: vec2<f32>, texel: f32) -> f32 {
    return textureSampleLevel(tex, samp, x / (vec2<f32>(textureDimensions(tex)) * texel), 0.0).r;
}

// Mean and greatest difference around block centre `c` of cur, `radius`
// taps of `step` pixels each way.
fn match1(c: vec2<f32>, v: vec2<f32>, radius: i32, step: f32) -> vec2<f32> {
    var sum = 0.0;
    var top = 0.0;
    for (var y = -radius; y <= radius; y++) {
        for (var x = -radius; x <= radius; x++) {
            let o = c + vec2<f32>(f32(x), f32(y)) * step;
            let d = abs(luma(prev_l1, o - v, 2.0) - luma(cur_l1, o, 2.0));
            sum += d;
            top = max(top, d);
        }
    }
    let n = f32((2 * radius + 1) * (2 * radius + 1));
    return vec2<f32>(sum / n, top);
}

fn match2(c: vec2<f32>, v: vec2<f32>) -> f32 {
    var sum = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let o = c + vec2<f32>(f32(x), f32(y)) * 4.0;
            sum += abs(luma(prev_l2, o - v, 4.0) - luma(cur_l2, o, 4.0));
        }
    }
    return sum / 25.0;
}

fn match3(c: vec2<f32>, v: vec2<f32>) -> f32 {
    var sum = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let o = c + vec2<f32>(f32(x), f32(y)) * 8.0;
            sum += abs(luma(prev_l3, o - v, 8.0) - luma(cur_l3, o, 8.0));
        }
    }
    return sum / 9.0;
}

fn match_full(c: vec2<f32>, v: vec2<f32>) -> f32 {
    var sum = 0.0;
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let o = floor(c) + vec2<f32>(f32(x), f32(y)) * 2.0 + 0.5;
            let a = textureSampleLevel(prev_tex, samp, (o - v) / p.size, 0.0).rgb;
            let b = textureSampleLevel(cur_tex, samp, o / p.size, 0.0).rgb;
            let d = abs(a - b);
            sum += (d.r + d.g + d.b) / 3.0;
        }
    }
    return sum / 25.0;
}

// Coarse search of one block: steps of 8 pixels around the camera's motion
// and around standing still on the screen (what the camera follows), then
// of 4.
@fragment
fn fs_search(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = pos.xy * BLOCK;
    let cam = c - camera_before(c);
    let still = match1(c, cam, 2, 2.0);
    // Ground coming in at the border was in no part of prev.
    let source = c - cam;
    let entering = any(source < vec2<f32>(BLOCK)) || any(source > p.size - BLOCK);
    if (still.y < 1.5 * SAME || (entering && any(abs(cam) > vec2<f32>(0.5)))) {
        return vec4<f32>(cam, still.x, 0.0);
    }
    var best = cam;
    var cost = match3(c, cam);
    for (var y = -3; y <= 3; y++) {
        for (var x = -3; x <= 3; x++) {
            let d = vec2<f32>(f32(x), f32(y)) * 8.0;
            let e = match3(c, cam + d) + LENGTH * length(d);
            if (e < cost) {
                cost = e;
                best = cam + d;
            }
        }
    }
    let away = round(-cam);
    for (var y = -2; y <= 2; y++) {
        for (var x = -2; x <= 2; x++) {
            let d = away + vec2<f32>(f32(x), f32(y)) * 8.0;
            let e = match3(c, cam + d) + LENGTH * length(d);
            if (e < cost) {
                cost = e;
                best = cam + d;
            }
        }
    }
    let from2 = best;
    cost = 1000.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let v = from2 + vec2<f32>(f32(x), f32(y)) * 4.0;
            let e = match2(c, v) + LENGTH * length(v - cam);
            if (e < cost) {
                cost = e;
                best = v;
            }
        }
    }
    return vec4<f32>(best, cost, 1.0);
}

// The block's motion to the pixel: the best of its own, its neighbours',
// the camera's and none, refined by 2 and by 1.
@fragment
fn fs_refine(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = pos.xy * BLOCK;
    let own = cell(c);
    if (own.a < 0.5) {
        return own;
    }
    let cam = c - camera_before(c);
    var tries = array<vec2<f32>, 7>(
        own.xy,
        cell(c + vec2<f32>(BLOCK, 0.0)).xy,
        cell(c - vec2<f32>(BLOCK, 0.0)).xy,
        cell(c + vec2<f32>(0.0, BLOCK)).xy,
        cell(c - vec2<f32>(0.0, BLOCK)).xy,
        cam + round(-cam),
        cam,
    );
    var best = cam;
    var cost = 1000.0;
    for (var i = 0; i < 7; i++) {
        let e = match1(c, tries[i], 2, 2.0).x + LENGTH * length(tries[i] - cam);
        if (e < cost) {
            cost = e;
            best = tries[i];
        }
    }
    let from1 = best;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let v = from1 + vec2<f32>(f32(x), f32(y)) * 2.0;
            let e = match1(c, v, 2, 2.0).x + LENGTH * length(v - cam);
            if (e < cost) {
                cost = e;
                best = v;
            }
        }
    }
    let from0 = best;
    cost = 1000.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let v = from0 + vec2<f32>(f32(x), f32(y));
            let e = match_full(c, v) + LENGTH * length(v - cam);
            if (e < cost) {
                cost = e;
                best = v;
            }
        }
    }
    let with_camera = match_full(c, cam);
    if (length(best - cam) < 0.6 || cost + 0.005 > with_camera || cost > BELIEVED) {
        return vec4<f32>(cam, with_camera, 0.0);
    }
    // Ground just uncovered finds other ground that looks like it. That
    // one is still there in cur, moved by the camera: no object left it.
    if (match_full(c - best + cam, cam) <= cost) {
        return vec4<f32>(cam, with_camera, 0.0);
    }
    return vec4<f32>(best, cost, 1.0);
}

// Neighbouring blocks of one object move alike: of the motions around a
// moving block, the one that matches it and agrees with the others.
@fragment
fn fs_settle(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let c = pos.xy * BLOCK;
    let own = cell(c);
    if (own.a < 0.5) {
        return own;
    }
    var around = array<vec4<f32>, 9>();
    for (var i = 0; i < 9; i++) {
        around[i] = cell(c + vec2<f32>(f32(i % 3 - 1), f32(i / 3 - 1)) * BLOCK);
    }
    var best = own;
    var cost = 1000.0;
    for (var i = 0; i < 9; i++) {
        let f = around[i];
        if (f.a < 0.5) {
            continue;
        }
        var apart_sum = 0.0;
        for (var j = 0; j < 9; j++) {
            if (around[j].a > 0.5) {
                apart_sum += min(distance(f.xy, around[j].xy), 8.0);
            }
        }
        let e = match_full(c, f.xy) + 0.001 * apart_sum;
        if (e < cost) {
            cost = e;
            best = vec4<f32>(f.xy, e, 1.0);
        }
    }
    return best;
}

struct Pair {
    before: vec2<f32>,
    after: vec2<f32>,
};

// Where the point at `x` of the wanted image is in prev and cur when it
// moves by `v`. Whole motions stay on whole pixels in both, so the image
// keeps the sprites' sharpness.
fn ends(x: vec2<f32>, v: vec2<f32>) -> Pair {
    var o: Pair;
    var back = p.t * v;
    if (p.whole > 0.5) {
        back = round(back);
    }
    o.before = x - back;
    o.after = x - back + v;
    return o;
}

fn prev_at(x: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(prev_tex, samp, x / p.size, 0.0).rgb;
}

fn cur_at(x: vec2<f32>) -> vec3<f32> {
    return textureSampleLevel(cur_tex, samp, x / p.size, 0.0).rgb;
}

fn inside(x: vec2<f32>) -> bool {
    return all(x >= vec2<f32>(0.0)) && all(x < p.size);
}

fn apart(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let d = abs(a - b);
    return (d.r + d.g + d.b) / 3.0;
}

// How differently prev and cur show the point, over the 3x3 pixels around
// it, the point itself counting most.
fn error_of(e: Pair) -> f32 {
    if (!inside(e.before) || !inside(e.after)) {
        return UNKNOWN;
    }
    var sum = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let o = vec2<f32>(f32(x), f32(y));
            sum += select(1.0, 4.0, x == 0 && y == 0) * apart(prev_at(e.before + o), cur_at(e.after + o));
        }
    }
    return sum / 12.0;
}

fn blend(e: Pair) -> vec3<f32> {
    if (!inside(e.before)) {
        return cur_at(e.after);
    }
    let a = prev_at(e.before);
    if (!inside(e.after)) {
        return a;
    }
    let b = cur_at(e.after);
    // Slow changes (light) fade; different contents take the nearer image
    // instead of a double exposure.
    let nearer = select(0.0, 1.0, p.t >= 0.5);
    return mix(a, b, mix(p.t, nearer, smoothstep(0.08, 0.2, apart(a, b))));
}

// Whether a block of cur touching `x` moves by `v`.
fn moves_by(x: vec2<f32>, v: vec2<f32>) -> bool {
    for (var i = 0; i < 4; i++) {
        let f = cell(x + vec2<f32>(f32(i & 1), f32(i >> 1u)) * 8.0 - 4.0);
        if (f.a > 0.5 && distance(f.xy, v) < 1.5) {
            return true;
        }
    }
    return false;
}

// Whether the camera alone explains either end of the path as well as the
// path does: then it joins two places of the ground that look alike.
fn is_ground(e: Pair, cam: vec2<f32>, err: f32) -> bool {
    var g: Pair;
    g.before = e.before;
    g.after = e.before + cam;
    if (error_of(g) <= err) {
        return true;
    }
    g.before = e.after - cam;
    g.after = e.after;
    return error_of(g) <= err;
}

@fragment
fn fs_between(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let x = pos.xy;
    let cam = camera_motion(x);
    let ground = ends(x, cam);
    let ground_error = error_of(ground);

    var best = ground;
    var score = ground_error;
    var error = ground_error;
    var last = cam;
    // How well the nearby motions explain what prev and cur show at the
    // ground's place: the one they explain better is an object over it.
    var object_before = 1.0;
    var object_after = 1.0;
    // The moving blocks near the pixel, in rows: an object two blocks away
    // in cur can be over it half-way.
    for (var i = 0; i < 25; i++) {
        let f = cell(x + vec2<f32>(f32(i % 5 - 2), f32(i / 5 - 2)) * BLOCK);
        if (f.a < 0.5 || all(abs(f.xy - last) < vec2<f32>(0.5))) {
            continue;
        }
        last = f.xy;
        let e = ends(x, f.xy);
        let err = error_of(e);
        let s = err + select(0.01, -FRONT, err < SAME && moves_by(e.after, f.xy));
        if (s < score && !is_ground(e, cam, err)) {
            score = s;
            error = err;
            best = e;
        }
        if (ground_error > SAME) {
            var g: Pair;
            g.before = ground.before;
            g.after = ground.before + f.xy;
            object_before = min(object_before, error_of(g));
            g.after = ground.after;
            g.before = ground.after - f.xy;
            object_after = min(object_after, error_of(g));
        }
    }
    if (error > SAME && ground_error > SAME) {
        // Nothing explains the pixel in both images: ground an object
        // hides in one of them. Take it from the other.
        if (inside(ground.before) && (object_after < object_before || !inside(ground.after))) {
            return vec4<f32>(prev_at(ground.before), 1.0);
        }
        return vec4<f32>(cur_at(ground.after), 1.0);
    }
    return vec4<f32>(blend(best), 1.0);
}
