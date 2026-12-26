//! `GL_COMPRESSED_RGBA_S3TC_DXT5`: what the original asks the driver to
//! make of a `COMPRESS` texture as it uploads it. A quarter of the memory,
//! and of what the card reads to draw with it. wgpu uploads blocks already
//! made, so this makes them, on the thread that decodes the image.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Sixteen pixels, a channel after another.
type Block = [[f32; 16]; 4];

/// Compresses `width` x `height` RGBA pixels: blocks of 4 x 4, 16 bytes
/// each, in rows. A side below 4 repeats its last pixel. Once `hurry` is
/// set, on every core.
pub fn encode(width: usize, height: usize, rgba: &[u8], hurry: &AtomicBool) -> Vec<u8> {
    assert_eq!(rgba.len(), width * height * 4);
    let row = width.div_ceil(4) * 16;
    let mut out = vec![0; row * height.div_ceil(4)];
    let mut rows: Vec<(usize, &mut [u8])> = out.chunks_exact_mut(row).enumerate().collect();
    for at in 0..rows.len() {
        if hurry.load(Ordering::Relaxed) {
            // A pair takes some 0.3 ms.
            pz_jobs::for_each(&mut rows[at..], 2, |(n, out)| encode_row(width, height, rgba, *n, out));
            break;
        }
        let (n, out) = &mut rows[at];
        encode_row(width, height, rgba, *n, out);
    }
    out
}

/// The blocks of row `n`.
fn encode_row(width: usize, height: usize, rgba: &[u8], n: usize, out: &mut [u8]) {
    let mut block = [[0u8; 4]; 16];
    for (across, out) in out.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        for (y, line) in block.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let line_at = (n * 4 + y).min(height - 1) * width;
            for (x, p) in line.iter_mut().enumerate() {
                let i = (line_at + (across * 4 + x).min(width - 1)) * 4;
                p.copy_from_slice(&rgba[i..i + 4]);
            }
        }
        *out = encode_block(&block);
    }
}

fn encode_block(pixels: &[[u8; 4]; 16]) -> [u8; 16] {
    let mut out = [0; 16];
    out[..8].copy_from_slice(&alpha(pixels));
    out[8..].copy_from_slice(&colour(pixels));
    out
}

// ---- alpha ----------------------------------------------------------------

/// The eight values two end points stand for.
fn alphas(a: u8, b: u8) -> [u8; 8] {
    let (x, y) = (u32::from(a), u32::from(b));
    let mut v = [a, b, 0, 0, 0, 0, 0, 255];
    if a > b {
        (0..6).for_each(|n| v[n as usize + 2] = (((6 - n) * x + (n + 1) * y) / 7) as u8);
    } else {
        (0..4).for_each(|n| v[n as usize + 2] = (((4 - n) * x + (n + 1) * y) / 5) as u8);
    }
    v
}

fn alpha(pixels: &[[u8; 4]; 16]) -> [u8; 8] {
    let first = pixels[0][3];
    if pixels.iter().all(|p| p[3] == first) {
        return [first, first, 0, 0, 0, 0, 0, 0];
    }
    let (mut low, mut high, mut inner) = (255, 0, (255, 0));
    for p in pixels {
        low = low.min(p[3]);
        high = high.max(p[3]);
        if p[3] != 0 && p[3] != 255 {
            inner = (inner.0.min(p[3]), inner.1.max(p[3]));
        }
    }
    let with = |a: u8, b: u8| {
        let values = alphas(a, b);
        let (mut bits, mut error) = (0u64, 0u32);
        for (n, p) in pixels.iter().enumerate() {
            let (index, off) = values.iter().map(|v| u32::from(v.abs_diff(p[3]))).enumerate().min_by_key(|(_, off)| *off).unwrap();
            bits |= (index as u64) << (3 * n);
            error += off * off;
        }
        let b6 = bits.to_le_bytes();
        ([a, b, b6[0], b6[1], b6[2], b6[3], b6[4], b6[5]], error)
    };
    let (block, error) = with(high, low);
    // A cut-out's soft edge: 0 and 255 apart, four steps for the rest.
    if error > 0 && (low == 0 || high == 255) && inner.0 <= inner.1 {
        let (other, less) = with(inner.0, inner.1);
        if less < error {
            return other;
        }
    }
    block
}

// ---- colour ---------------------------------------------------------------

/// A channel of `bits` bits as the card widens it.
fn widen(v: u32, bits: u32) -> u32 {
    (v << (8 - bits)) | (v >> (2 * bits - 8))
}

fn to_565(c: [f32; 3]) -> u16 {
    let q = |v: f32, max: f32| (v.clamp(0.0, 255.0) * max / 255.0 + 0.5) as u16;
    (q(c[0], 31.0) << 11) | (q(c[1], 63.0) << 5) | q(c[2], 31.0)
}

fn from_565(c: u16) -> [f32; 3] {
    let c = u32::from(c);
    [widen(c >> 11, 5) as f32, widen((c >> 5) & 63, 6) as f32, widen(c & 31, 5) as f32]
}

/// The end points whose mix at two thirds is closest to each value.
fn closest_mixes(bits: u32) -> [[u8; 2]; 256] {
    let mut table = [[0; 2]; 256];
    for (value, best) in table.iter_mut().enumerate() {
        let mut least = u32::MAX;
        for a in 0..1 << bits {
            for b in 0..1 << bits {
                let (x, y) = (widen(a, bits), widen(b, bits));
                // End points far apart depend more on how the card rounds.
                let error = ((2 * x + y) / 3).abs_diff(value as u32) * 100 + x.abs_diff(y) * 3;
                if error < least {
                    (least, *best) = (error, [a as u8, b as u8]);
                }
            }
        }
    }
    table
}

fn colour(pixels: &[[u8; 4]; 16]) -> [u8; 8] {
    let first = [pixels[0][0], pixels[0][1], pixels[0][2]];
    if pixels.iter().all(|p| p[..3] == first) {
        static MIXES: OnceLock<([[u8; 2]; 256], [[u8; 2]; 256])> = OnceLock::new();
        let (five, six) = MIXES.get_or_init(|| (closest_mixes(5), closest_mixes(6)));
        let end = |n: usize| {
            let [r, g, b] = [five[first[0] as usize][n], six[first[1] as usize][n], five[first[2] as usize][n]].map(u16::from);
            (r << 11) | (g << 5) | b
        };
        return pack(end(0), end(1), [2; 16]);
    }
    let mut c: Block = [[0.0; 16]; 4];
    for (n, p) in pixels.iter().enumerate() {
        for k in 0..3 {
            c[k][n] = f32::from(p[k]);
        }
    }
    let (mut a, mut b) = ends(&c);
    let (mut steps, mut error) = fit(&c, a, b);
    for _ in 0..2 {
        let Some((x, y)) = refine(&c, &steps) else { break };
        if (x, y) == (a, b) {
            break;
        }
        let (other, less) = fit(&c, x, y);
        if less >= error {
            break;
        }
        (a, b, steps, error) = (x, y, other, less);
    }
    // From steps between `b` (0) and `a` (3) to the format's numbers.
    pack(a, b, steps.map(|s| [1, 3, 2, 0][s as usize]))
}

fn pack(a: u16, b: u16, index: [u8; 16]) -> [u8; 8] {
    let bits = index.iter().enumerate().fold(0u32, |bits, (n, i)| bits | u32::from(*i) << (2 * n));
    let (a, b, i) = (a.to_le_bytes(), b.to_le_bytes(), bits.to_le_bytes());
    [a[0], a[1], b[0], b[1], i[0], i[1], i[2], i[3]]
}

/// The two pixels furthest apart along the direction the colours spread in.
fn ends(c: &Block) -> (u16, u16) {
    let mean: [f32; 3] = std::array::from_fn(|k| c[k].iter().sum::<f32>() / 16.0);
    let mut spread = [[0.0f32; 3]; 3];
    for i in 0..3 {
        for j in i..3 {
            let mut sum = 0.0;
            for n in 0..16 {
                sum += (c[i][n] - mean[i]) * (c[j][n] - mean[j]);
            }
            (spread[i][j], spread[j][i]) = (sum, sum);
        }
    }
    // Any direction not across the widest one ends up along it.
    let widest = (0..3).max_by(|&i, &j| spread[i][i].total_cmp(&spread[j][j])).unwrap();
    let mut axis = spread[widest];
    for _ in 0..4 {
        let next: [f32; 3] = std::array::from_fn(|i| (0..3).map(|j| spread[i][j] * axis[j]).sum());
        let size = next.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        if size == 0.0 {
            break;
        }
        axis = next.map(|v| v / size);
    }
    let mut along = [0.0f32; 16];
    for n in 0..16 {
        along[n] = c[0][n] * axis[0] + c[1][n] * axis[1] + c[2][n] * axis[2];
    }
    let (mut low, mut high) = (0, 0);
    for n in 1..16 {
        if along[n] < along[low] {
            low = n;
        }
        if along[n] > along[high] {
            high = n;
        }
    }
    let at = |n: usize| to_565([c[0][n], c[1][n], c[2][n]]);
    (at(high), at(low))
}

/// How many thirds from `b` to `a` each pixel is closest to, and by how
/// much they miss.
fn fit(c: &Block, a: u16, b: u16) -> ([u8; 16], f32) {
    let (a, b) = (from_565(a), from_565(b));
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    let length = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    let scale = if length > 0.0 { 3.0 / length } else { 0.0 };
    let mut steps = [0u8; 16];
    let mut error = 0.0;
    for n in 0..16 {
        let t = ((c[0][n] - b[0]) * d[0] + (c[1][n] - b[1]) * d[1] + (c[2][n] - b[2]) * d[2]) * scale;
        let step = (t + 0.5).clamp(0.0, 3.0) as u8;
        steps[n] = step;
        let t = f32::from(step) / 3.0;
        for k in 0..3 {
            let off = b[k] + d[k] * t - c[k][n];
            error += off * off;
        }
    }
    (steps, error)
}

/// The end points that miss least with those steps (least squares).
fn refine(c: &Block, steps: &[u8; 16]) -> Option<(u16, u16)> {
    let (mut aa, mut bb, mut ab) = (0.0f32, 0.0f32, 0.0f32);
    let (mut x, mut y) = ([0.0f32; 3], [0.0f32; 3]);
    for n in 0..16 {
        let t = f32::from(steps[n]) / 3.0;
        let u = 1.0 - t;
        aa += t * t;
        bb += u * u;
        ab += t * u;
        for k in 0..3 {
            x[k] += t * c[k][n];
            y[k] += u * c[k][n];
        }
    }
    let det = aa * bb - ab * ab;
    if det.abs() < 1e-6 {
        return None;
    }
    Some((
        to_565(std::array::from_fn(|k| (x[k] * bb - y[k] * ab) / det)),
        to_565(std::array::from_fn(|k| (y[k] * aa - x[k] * ab) / det)),
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn encode(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
        super::encode(width, height, rgba, &AtomicBool::new(false))
    }

    /// What a card reads back.
    pub fn decode(width: usize, height: usize, blocks: &[u8]) -> Vec<u8> {
        let mut out = vec![0; width * height * 4];
        let across = width.div_ceil(4);
        for (at, block) in blocks.chunks_exact(16).enumerate() {
            let values = alphas(block[0], block[1]);
            let alpha = u64::from_le_bytes([block[2], block[3], block[4], block[5], block[6], block[7], 0, 0]);
            let (a, b) = (u16::from_le_bytes([block[8], block[9]]), u16::from_le_bytes([block[10], block[11]]));
            let (x, y) = (from_565(a), from_565(b));
            let index = u32::from_le_bytes(block[12..].try_into().unwrap());
            for n in 0..16 {
                let (px, py) = (at % across * 4 + n % 4, at / across * 4 + n / 4);
                if px >= width || py >= height {
                    continue;
                }
                let o = (py * width + px) * 4;
                let t = [3.0, 0.0, 2.0, 1.0][(index >> (2 * n) & 3) as usize];
                for k in 0..3 {
                    out[o + k] = ((x[k] * t + y[k] * (3.0 - t)) / 3.0) as u8;
                }
                out[o + 3] = values[(alpha >> (3 * n) & 7) as usize];
            }
        }
        out
    }

    /// How alike two images are, in decibels.
    fn likeness(a: &[u8], b: &[u8], channels: std::ops::Range<usize>) -> f64 {
        let (mut sum, mut count) = (0.0, 0.0f64);
        for (p, q) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
            for k in channels.clone() {
                sum += (f64::from(p[k]) - f64::from(q[k])).powi(2);
                count += 1.0;
            }
        }
        10.0 * (255.0f64.powi(2) / (sum / count).max(1e-9)).log10()
    }

    /// Something like a page of tiles: planks and bricks with some noise,
    /// cut out, with a soft edge.
    pub fn tiles(side: usize) -> Vec<u8> {
        let mut seed = 0x1234_5678u32;
        let mut out = Vec::with_capacity(side * side * 4);
        for y in 0..side {
            for x in 0..side {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 28) as i32 - 8;
                let (tx, ty) = (x % 128, y % 128);
                let base = match (x / 128 + y / 128) % 3 {
                    0 if ty % 16 < 2 => [70, 50, 35],
                    0 => [140, 100, 65],
                    1 if ty % 12 == 0 || (tx + ty / 12 * 9) % 24 == 0 => [170, 165, 160],
                    1 => [150, 62, 50],
                    _ => [90, 120, 60],
                };
                let reach = 60.0 - ((tx as f32 - 64.0).powi(2) + (ty as f32 - 64.0).powi(2)).sqrt();
                let alpha = (reach.clamp(0.0, 1.0) * 255.0) as i32;
                out.extend(base.map(|v| ((v + noise).clamp(0, 255) * alpha / 255) as u8));
                out.push(alpha as u8);
            }
        }
        out
    }

    #[test]
    fn flat_blocks_keep_their_colour() {
        for v in [0u8, 1, 17, 100, 128, 200, 254, 255] {
            for p in [[v, 255 - v, v / 2, 255], [v, v, v, v], [0, 0, 0, 0]] {
                let back = decode(4, 4, &encode(4, 4, &p.repeat(16)));
                for q in back.chunks_exact(4) {
                    assert!((0..3).all(|k| q[k].abs_diff(p[k]) <= 2) && q[3] == p[3], "{p:?} -> {q:?}");
                }
            }
        }
    }

    #[test]
    fn cut_outs_stay_cut_out() {
        // Every mix of clear and solid pixels a block can have, sampled.
        for mask in (0..=u16::MAX).step_by(97) {
            let px: Vec<u8> = (0..16).flat_map(|n| if mask >> n & 1 == 1 { [200, 150, 90, 255] } else { [0; 4] }).collect();
            let back = decode(4, 4, &encode(4, 4, &px));
            for (p, q) in px.chunks_exact(4).zip(back.chunks_exact(4)) {
                assert_eq!(p[3], q[3]);
                assert!((0..3).all(|k| q[k].abs_diff(p[k]) <= 8), "{p:?} -> {q:?}");
            }
        }
    }

    #[test]
    fn tiles_look_the_same() {
        let side = 512;
        let page = tiles(side);
        let back = decode(side, side, &encode(side, side, &page));
        assert_eq!(encode(side, side, &page), super::encode(side, side, &page, &AtomicBool::new(true)));
        let (rgb, alpha) = (likeness(&page, &back, 0..3), likeness(&page, &back, 3..4));
        assert!(rgb > 36.0 && alpha > 45.0, "{rgb:.1} dB, alpha {alpha:.1} dB");
    }

    #[test]
    fn small_and_odd_sizes() {
        for (w, h) in [(1, 1), (2, 1), (2, 2), (8, 2), (1, 16)] {
            let px: Vec<u8> = [120, 80, 40, 255].repeat(w * h);
            let blocks = encode(w, h, &px);
            assert_eq!(blocks.len(), w.div_ceil(4) * h.div_ceil(4) * 16);
            assert!(decode(w, h, &blocks).iter().zip(&px).all(|(a, b)| a.abs_diff(*b) <= 2));
        }
    }

    #[test]
    #[ignore = "a measurement, not a check"]
    fn speed() {
        let page = tiles(2048);
        let since = std::time::Instant::now();
        let n = 5;
        for _ in 0..n {
            std::hint::black_box(encode(2048, 2048, &page));
        }
        println!("{:.1} ms for a page of 2048 x 2048", since.elapsed().as_secs_f64() * 1000.0 / f64::from(n));
        let since = std::time::Instant::now();
        for _ in 0..n {
            std::hint::black_box(super::encode(2048, 2048, &page, &AtomicBool::new(true)));
        }
        println!("{:.1} ms in a hurry, {} cores", since.elapsed().as_secs_f64() * 1000.0 / f64::from(n), pz_jobs::cores());
        let back = decode(2048, 2048, &encode(2048, 2048, &page));
        println!("{:.1} dB, alpha {:.1} dB", likeness(&page, &back, 0..3), likeness(&page, &back, 3..4));
    }
}
