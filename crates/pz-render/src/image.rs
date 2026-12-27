//! CPU-side texture data: `zombie.core.textures.ImageData` (power-of-two
//! RGBA buffers, mip maps, premultiplied alpha), `zombie.core.utils.BooleanGrid`
//! and `zombie.core.textures.Mask` (per-pixel hit masks).

use std::io::{self, Read};
use std::rc::Rc;

use crate::page::Page;
use crate::png::PngDecoder;

/// `PZMath.smallestEncompassingPowerOfTwo`.
pub fn pow2(n: i32) -> i32 {
    if n <= 1 {
        1
    } else {
        1i32.wrapping_shl(32 - (n - 1).leading_zeros())
    }
}

/// `zombie.core.utils.BooleanGrid`: a bit grid; out-of-range reads are false
/// and out-of-range writes are ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BooleanGrid {
    bit_width: i32,
    width: i32,
    height: i32,
    value: Vec<u32>,
}

impl BooleanGrid {
    pub fn new(width: i32, height: i32) -> Self {
        let words = width / 32 + i32::from(width % 32 != 0);
        let len = (words.max(0) as usize) * (height.max(0) as usize);
        BooleanGrid { bit_width: width, width: words, height, value: vec![0; len] }
    }

    fn index(&self, x: i32, y: i32) -> Option<usize> {
        if x >= self.bit_width || x < 0 || y >= self.height || y < 0 {
            return None;
        }
        let xx = x / 32;
        if xx >= self.width {
            return None;
        }
        Some((xx + y * self.width) as usize)
    }

    pub fn value(&self, x: i32, y: i32) -> bool {
        self.index(x, y).is_some_and(|i| self.value[i] & (1 << (x & 31)) != 0)
    }

    pub fn set_value(&mut self, x: i32, y: i32, v: bool) {
        if let Some(i) = self.index(x, y) {
            if v {
                self.value[i] |= 1 << (x & 31);
            } else {
                self.value[i] &= !(1 << (x & 31));
            }
        }
    }

    pub fn fill(&mut self) {
        self.value.fill(u32::MAX);
    }
}

/// `zombie.core.textures.Mask`. Pack sub-textures share their page's grid
/// through a sub-mask view.
#[derive(Clone, Debug)]
pub struct Mask {
    pub width: i32,
    pub height: i32,
    pub full: bool,
    grid: Grid,
    sub: Option<(i32, i32)>,
}

/// Where a mask's bits are.
#[derive(Clone, Debug)]
enum Grid {
    Whole(Rc<BooleanGrid>),
    /// In an image that may still be loading.
    Page(Rc<Page>),
}

impl Grid {
    fn value(&self, x: i32, y: i32) -> bool {
        match self {
            Grid::Whole(g) => g.value(x, y),
            Grid::Page(p) => p.mask_value(x, y),
        }
    }
}

impl Mask {
    /// `new Mask(ITexture, BooleanGrid)`: copies the top-left
    /// `width` x `height` of `grid`.
    pub fn copy_of(grid: &BooleanGrid, width: i32, height: i32) -> Self {
        let mut g = BooleanGrid::new(width, height);
        for y in 0..height {
            for x in 0..width {
                g.set_value(x, y, grid.value(x, y));
            }
        }
        Mask { width, height, full: false, grid: Grid::Whole(Rc::new(g)), sub: None }
    }

    /// `new Mask(BooleanGrid, x, y, w, h)`: a view into a shared grid.
    pub fn sub_mask(grid: Rc<BooleanGrid>, x: i32, y: i32, width: i32, height: i32) -> Self {
        Mask { width, height, full: false, grid: Grid::Whole(grid), sub: Some((x, y)) }
    }

    /// [`Self::sub_mask`] into the mask of a page.
    pub(crate) fn of_page(page: Rc<Page>, x: i32, y: i32, width: i32, height: i32) -> Self {
        Mask { width, height, full: false, grid: Grid::Page(page), sub: Some((x, y)) }
    }

    /// `Mask.get(x, y)`.
    pub fn get(&self, x: i32, y: i32) -> bool {
        if self.full {
            return true;
        }
        match self.sub {
            Some((ox, oy)) => {
                if x < 0 || x >= self.width || y < 0 || y >= self.height {
                    return false;
                }
                self.grid.value(ox + x, oy + y)
            }
            None => self.grid.value(x, y),
        }
    }
}

/// One mip level: `width * height` RGBA pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MipLevel {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u8>,
}

impl MipLevel {
    fn new(width: i32, height: i32) -> Self {
        MipLevel { width, height, pixels: vec![0; (width.max(0) * height.max(0) * 4) as usize] }
    }

    fn pixel_clamped(&self, x: i32, y: i32) -> [i32; 4] {
        let x = x.clamp(0, self.width - 1);
        let y = y.clamp(0, self.height - 1);
        let i = ((x + y * self.width) * 4) as usize;
        let p = &self.pixels[i..i + 4];
        [i32::from(p[0]), i32::from(p[1]), i32::from(p[2]), i32::from(p[3])]
    }

    fn set_pixel(&mut self, x: i32, y: i32, rgba: [i32; 4]) {
        let i = ((x + y * self.width) * 4) as usize;
        for (dst, v) in self.pixels[i..i + 4].iter_mut().zip(rgba) {
            *dst = (v & 0xFF) as u8;
        }
    }

    fn in_bounds(&self, x: i32, y: i32) -> bool {
        x >= 0 && x < self.width && y >= 0 && y < self.height
    }
}

/// An image of one byte per pixel (`GL_RED`) where nearly all are 0, as the
/// depth of a tile is: until somebody draws it, only the others are kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedImage {
    pub width: i32,
    pub height: i32,
    /// How many zeros, how many bytes that are not (two bytes each number),
    /// and these; again and again.
    runs: Box<[u8]>,
}

impl RedImage {
    pub fn new(width: i32, height: i32, values: &[u8]) -> Self {
        debug_assert_eq!(values.len(), (width * height) as usize);
        let mut runs = Vec::new();
        let end = values.iter().rposition(|v| *v != 0).map_or(0, |last| last + 1);
        let mut rest = &values[..end];
        const MOST: usize = u16::MAX as usize;
        while !rest.is_empty() {
            let zeros = rest.iter().take(MOST).take_while(|v| **v == 0).count();
            let some = rest[zeros..].iter().take(MOST).take_while(|v| **v != 0).count();
            runs.extend_from_slice(&(zeros as u16).to_le_bytes());
            runs.extend_from_slice(&(some as u16).to_le_bytes());
            runs.extend_from_slice(&rest[zeros..zeros + some]);
            rest = &rest[zeros + some..];
        }
        RedImage { width, height, runs: runs.into_boxed_slice() }
    }

    /// Every pixel.
    pub fn values(&self) -> Vec<u8> {
        let mut out = vec![0; (self.width * self.height) as usize];
        let (mut at, mut runs) = (0, &self.runs[..]);
        while let [a, b, c, d, rest @ ..] = runs {
            let some = usize::from(u16::from_le_bytes([*c, *d]));
            at += usize::from(u16::from_le_bytes([*a, *b]));
            out[at..at + some].copy_from_slice(&rest[..some]);
            at += some;
            runs = &rest[some..];
        }
        out
    }
}

/// What the decoder takes.
pub(crate) fn check_size(width: i32, height: i32) -> io::Result<()> {
    if (0..=16384).contains(&width) && (0..=16384).contains(&height) {
        Ok(())
    } else {
        Err(io::Error::new(io::ErrorKind::InvalidData, "image too large"))
    }
}

/// `ImageData`: the image padded to power-of-two dimensions.
#[derive(Clone, Debug)]
pub struct ImageData {
    pub width: i32,
    pub height: i32,
    pub width_hw: i32,
    pub height_hw: i32,
    pub solid: bool,
    pub data: MipLevel,
    pub mask: Option<BooleanGrid>,
    /// `preserveTransparentColor`: keep RGB of transparent pixels in mips.
    pub preserve_transparent_color: bool,
}

impl ImageData {
    /// `new ImageData(width, height)`: a blank (zeroed) image.
    pub fn new(width: i32, height: i32) -> Self {
        let (width_hw, height_hw) = (pow2(width), pow2(height));
        Self::from_level(width, height, MipLevel::new(width_hw, height_hw))
    }

    fn from_level(width: i32, height: i32, data: MipLevel) -> Self {
        ImageData {
            width, height, width_hw: data.width, height_hw: data.height,
            solid: true, data, mask: None, preserve_transparent_color: false,
        }
    }

    /// `new ImageData(InputStream, doMask)`: decodes a PNG with the
    /// original's decoder into the top-left of a power-of-two buffer.
    pub fn from_png(input: impl Read, do_mask: bool) -> io::Result<Self> {
        let mut png = PngDecoder::new(input, do_mask)?;
        check_size(png.width, png.height)?;
        let mut img = ImageData::new(png.width, png.height);
        let stride = 4 * img.width_hw as usize;
        png.decode_rgba(&mut img.data.pixels, stride)?;
        if do_mask {
            img.mask = png.mask.take();
        }
        Ok(img)
    }

    /// RGBA pixels already laid out `width_hw` wide.
    pub fn from_pixels(width: i32, height: i32, pixels: Vec<u8>) -> Self {
        let (width_hw, height_hw) = (pow2(width), pow2(height));
        assert_eq!(pixels.len(), width_hw as usize * height_hw as usize * 4);
        Self::from_level(width, height, MipLevel { width: width_hw, height: height_hw, pixels })
    }

    /// `calculateNumMips(widthHW, heightHW)`.
    pub fn mip_count(&self) -> i32 {
        let n = |d: i32| 32 - (d.max(0) as u32).leading_zeros() as i32;
        n(self.width_hw).max(n(self.height_hw))
    }

    /// What `TextureID.generateHwId` uploads for a `MIPMAPS` texture: every
    /// level, premultiplied by alpha. Levels 1 and 2 average only the
    /// non-transparent texels; deeper levels average all four.
    pub fn mip_maps(&self) -> Vec<MipLevel> {
        self.clone().into_mip_maps()
    }

    /// [`Self::mip_maps`] of an image nobody needs any more.
    pub fn into_mip_maps(mut self) -> Vec<MipLevel> {
        let count = self.mip_count();
        let mut levels = vec![std::mem::replace(&mut self.data, MipLevel::new(0, 0))];
        let next = |d: i32| if d > 1 { d >> 1 } else { d };
        let (mut w, mut h) = (next(self.width_hw), next(self.height_hw));
        for i in 0..count - 1 {
            let parent = levels.last().unwrap();
            let mut sub = MipLevel::new(w, h);
            // Every texel has its four: nothing to look out for.
            if parent.width == w * 2 && parent.height == h * 2 {
                let keep = i >= 2 || self.preserve_transparent_color;
                halve(parent, &mut sub, i < 2, keep);
                levels.push(sub);
                w = next(w);
                h = next(h);
                continue;
            }
            for y in 0..h {
                for x in 0..w {
                    let p = if i < 2 { self.sample_max_alpha(parent, x, y) } else { sample_average(parent, x, y) };
                    sub.set_pixel(x, y, p);
                }
            }
            levels.push(sub);
            w = next(w);
            h = next(h);
        }
        for level in &mut levels {
            premultiply(level);
        }
        levels
    }

    /// `scaleMipLevelMaxAlpha` for one texel.
    fn sample_max_alpha(&self, parent: &MipLevel, x: i32, y: i32) -> [i32; 4] {
        let orig = parent.pixel_clamped(x * 2, y * 2);
        let (mut r, mut n) = if self.preserve_transparent_color || orig[3] > 0 { (orig, 1) } else { ([0; 4], 0) };
        for (dx, dy) in [(1, 0), (0, 1), (1, 1)] {
            let (sx, sy) = (x * 2 + dx, y * 2 + dy);
            if !parent.in_bounds(sx, sy) {
                continue;
            }
            let p = parent.pixel_clamped(sx, sy);
            if p[3] > 0 {
                for k in 0..4 {
                    r[k] += p[k];
                }
                n += 1;
            }
        }
        if n > 0 {
            for v in &mut r {
                *v /= n;
            }
        }
        r
    }
}

/// Halves both sides: `scaleMipLevelMaxAlpha` for every texel if `solid`
/// (transparent ones do not count, but the first with `keep_first`), else
/// `scaleMipLevelAverage`.
fn halve(parent: &MipLevel, sub: &mut MipLevel, solid: bool, keep_first: bool) {
    let row = parent.width as usize * 4;
    let rows = parent.pixels.chunks_exact(row * 2);
    for (above, out) in rows.zip(sub.pixels.chunks_exact_mut(row / 2)) {
        let (top, bottom) = above.split_at(row);
        for ((t, b), out) in top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0).zip(out.as_chunks_mut::<4>().0) {
            let four = [&t[..4], &t[4..], &b[..4], &b[4..]];
            if !solid || four.iter().all(|p| p[3] > 0) {
                for (k, v) in out.iter_mut().enumerate() {
                    *v = (four.iter().map(|p| u32::from(p[k])).sum::<u32>() / 4) as u8;
                }
                continue;
            }
            let (mut sum, mut n) = ([0u32; 4], 0);
            for (i, p) in four.iter().enumerate() {
                if p[3] > 0 || i == 0 && keep_first {
                    sum.iter_mut().zip(*p).for_each(|(s, v)| *s += u32::from(*v));
                    n += 1;
                }
            }
            if n > 0 {
                *out = sum.map(|v| (v / n) as u8);
            }
        }
    }
}

/// `scaleMipLevelAverage` for one texel.
fn sample_average(parent: &MipLevel, x: i32, y: i32) -> [i32; 4] {
    let mut r = parent.pixel_clamped(x * 2, y * 2);
    let mut n = 1;
    for (dx, dy) in [(1, 0), (0, 1), (1, 1)] {
        let (sx, sy) = (x * 2 + dx, y * 2 + dy);
        if parent.in_bounds(sx, sy) {
            let p = parent.pixel_clamped(sx, sy);
            for k in 0..4 {
                r[k] += p[k];
            }
            n += 1;
        }
    }
    for v in &mut r {
        *v /= n;
    }
    r
}

/// `performPreMultipliedAlpha`: `(int)((float)(c * a) / 255f)`.
fn premultiply(level: &mut MipLevel) {
    for px in level.pixels.as_chunks_mut::<4>().0 {
        // The same as in the original's floats, for every pair.
        let a = u32::from(px[3]);
        for c in &mut px[..3] {
            *c = (u32::from(*c) * a / 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pow2_matches_pzmath() {
        assert_eq!([pow2(0), pow2(1), pow2(2), pow2(3), pow2(64), pow2(65)], [1, 1, 2, 4, 64, 128]);
    }

    #[test]
    fn boolean_grid_bounds() {
        let mut g = BooleanGrid::new(40, 2);
        g.set_value(39, 1, true);
        g.set_value(40, 1, true);
        assert!(g.value(39, 1));
        assert!(!g.value(40, 1));
        assert!(!g.value(-1, 0));
        let m = Mask::sub_mask(Rc::new(g), 30, 0, 10, 2);
        assert!(m.get(9, 1));
        assert!(!m.get(10, 1));
    }

    #[test]
    fn premultiplying_with_integers_is_exact() {
        for c in 0..=255i32 {
            for a in 0..=255i32 {
                assert_eq!(c * a / 255, ((c * a) as f32 / 255.0) as i32, "{c} {a}");
            }
        }
    }

    /// Whole rows at once give what one texel after another does.
    #[test]
    fn halving_rows_is_scaling_each_texel() {
        let mut seed = 77u32;
        let mut byte = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as u8
        };
        for keep in [false, true] {
            let mut img = ImageData::new(64, 32);
            img.preserve_transparent_color = keep;
            for px in img.data.pixels.as_chunks_mut::<4>().0 {
                *px = [byte(), byte(), byte(), if byte() < 100 { 0 } else { byte() }];
            }
            for solid in [true, false] {
                let mut sub = MipLevel::new(32, 16);
                halve(&img.data, &mut sub, solid, keep);
                for y in 0..16 {
                    for x in 0..32 {
                        let one = if solid { img.sample_max_alpha(&img.data, x, y) } else { sample_average(&img.data, x, y) };
                        assert_eq!(sub.pixel_clamped(x, y), one, "{x},{y} solid {solid} keep {keep}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_red_image_comes_back_whole() {
        let (w, h) = (512, 256);
        let same = |values: &[u8]| {
            let red = RedImage::new(w, h, values);
            assert!(red.values() == values);
            red.runs.len()
        };
        let mut values = vec![0; (w * h) as usize];
        assert_eq!(same(&values), 0);
        // Longer than a run can say, of both.
        *values.last_mut().unwrap() = 9;
        assert_eq!(same(&values), 4 * 3 + 1);
        values.fill(7);
        same(&values);
        values[0] = 0;
        same(&values);
        for i in 0..values.len() {
            values[i] = if i / 5 % 7 == 3 { (i % 251) as u8 } else { 0 };
        }
        same(&values);
    }

    #[test]
    fn mips_skip_transparent_texels_then_average() {
        let mut img = ImageData::new(4, 4);
        // Top-left 2x2: one opaque red texel, three transparent white ones.
        img.data.set_pixel(0, 0, [255, 0, 0, 255]);
        for (x, y) in [(1, 0), (0, 1), (1, 1)] {
            img.data.set_pixel(x, y, [255, 255, 255, 0]);
        }
        let mips = img.mip_maps();
        assert_eq!(mips.len(), 3);
        assert_eq!(&mips[1].pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&mips[0].pixels[4..8], &[0, 0, 0, 0]);
    }
}
