//! Where in a chunk texture something is drawn. Most of one is empty: the
//! floor of a chunk is a diamond, and what stands on it covers little. Each
//! frame puts some thirty of them on top of one another, and passing over
//! the empty pixels is most of what that costs a card that shares the
//! computer's memory.

/// In how many strips, one below another, a texture is looked at.
const STRIPS: usize = 32;
/// Pixels around what is drawn that the smaller levels mix with it, down to
/// an eighth of the size.
const AROUND: f32 = 16.0;

/// The first column of each strip with something and the one after the last,
/// in pixels.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Drawn {
    size: [f32; 2],
    strips: [[f32; 2]; STRIPS],
}

/// A part of a texture, from 0 to 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Part {
    pub u: [f32; 2],
    pub v: [f32; 2],
}

impl Drawn {
    /// Nothing, on a texture of `width` by `height`.
    pub fn nothing(width: u32, height: u32) -> Self {
        Drawn { size: [width as f32, height as f32], strips: [[f32::INFINITY, f32::NEG_INFINITY]; STRIPS] }
    }

    /// Something may be anywhere.
    pub fn all(&mut self) {
        self.strips = [[0.0, self.size[0]]; STRIPS];
    }

    /// Something is within the points `clip`, in clip space, of a
    /// `viewport` (x, y, width, height).
    pub fn add(&mut self, clip: impl Iterator<Item = [f32; 2]>, viewport: [f32; 4]) {
        let (mut lo, mut hi) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
        for [x, y] in clip {
            let at = [viewport[0] + (x * 0.5 + 0.5) * viewport[2], viewport[1] + (0.5 - y * 0.5) * viewport[3]];
            if !(at[0].is_finite() && at[1].is_finite()) {
                return self.all();
            }
            for a in 0..2 {
                lo[a] = lo[a].min(at[a] - AROUND);
                hi[a] = hi[a].max(at[a] + AROUND);
            }
        }
        if lo[0] >= self.size[0] || lo[1] >= self.size[1] || hi[0] <= 0.0 || hi[1] <= 0.0 {
            return;
        }
        let strip = STRIPS as f32 / self.size[1];
        let from = (lo[1].max(0.0) * strip) as usize;
        let to = ((hi[1] * strip).ceil() as usize).min(STRIPS);
        for s in self.strips.iter_mut().take(to).skip(from) {
            *s = [s[0].min(lo[0].max(0.0).floor()), s[1].max(hi[0].min(self.size[0]).ceil())];
        }
    }

    /// The parts that have all there is, one below another. Strips go
    /// together where that adds little.
    pub fn parts(&self) -> impl Iterator<Item = Part> + '_ {
        let [width, height] = self.size;
        let tall = height / STRIPS as f32;
        // A quad more costs as much as passing over this many pixels.
        let little = 2048.0 / tall;
        let mut i = 0;
        std::iter::from_fn(move || {
            while self.strips.get(i)?[1] <= self.strips[i][0] {
                i += 1;
            }
            let (from, mut both, mut wasted) = (i, self.strips[i], 0.0);
            i += 1;
            while let Some(next) = self.strips.get(i).filter(|n| n[1] > n[0]) {
                let wider = [both[0].min(next[0]), both[1].max(next[1])];
                let more = (wider[1] - wider[0]) * (i + 1 - from) as f32 - (both[1] - both[0]) * (i - from) as f32 - (next[1] - next[0]);
                if wasted + more > little {
                    break;
                }
                (both, wasted) = (wider, wasted + more);
                i += 1;
            }
            Some(Part { u: [both[0] / width, both[1] / width], v: [from as f32 * tall / height, i as f32 * tall / height] })
        })
    }
}

/// The corners of the box around a mesh's vertices, of `floats` each.
pub(crate) fn corners(vertices: &[f32], floats: usize) -> [[f32; 3]; 8] {
    let (mut lo, mut hi) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
    for v in vertices.chunks_exact(floats) {
        for a in 0..3 {
            lo[a] = lo[a].min(v[a]);
            hi[a] = hi[a].max(v[a]);
        }
    }
    std::array::from_fn(|i| std::array::from_fn(|a| if i >> a & 1 == 0 { lo[a] } else { hi[a] }))
}

/// `m * (p, w)`, by columns.
fn times(m: &[[f32; 4]; 4], p: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|r| m[0][r] * p[0] + m[1][r] * p[1] + m[2][r] * p[2] + m[3][r] * p[3])
}

/// Points around all of the model `d` in clip space, `flip`ped or not:
/// `corners` moved by each of its bones. A vertex is somewhere between where
/// its bones would take it.
pub(crate) fn around<'a>(d: &'a pz_render::model::ModelDraw, corners: [[f32; 3]; 8], flip: bool) -> impl Iterator<Item = [f32; 2]> + 'a {
    let bones: &[[[f32; 4]; 4]] = if d.mesh.kind == pz_render::model::MeshKind::Skinned { &d.palette } else { std::slice::from_ref(&d.transform) };
    bones.iter().flat_map(move |bone| {
        corners.map(|[x, y, z]| {
            let p = times(bone, [x, y, z, 1.0]);
            let s = d.final_scale;
            let o = times(&d.mvp, [p[0] * s, p[1] * s, p[2] * s, p[3]]);
            [o[0] / o[3], if flip { -o[1] } else { o[1] } / o[3]]
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn whole(d: &Drawn) -> Vec<Part> {
        d.parts().collect()
    }

    #[test]
    fn the_parts_have_what_is_drawn_and_little_more() {
        let side = 1024.0f32;
        let clip = |x: f32, y: f32| [x / side * 2.0 - 1.0, 1.0 - y / side * 2.0];
        let mut d = Drawn::nothing(1024, 1024);
        assert!(whole(&d).is_empty());
        // The floor of a chunk, tile by tile.
        let mut tiles = Vec::new();
        for x in 0..8 {
            for y in 0..8 {
                let (cx, cy) = (512.0 + (x - y) as f32 * 64.0, 512.0 + (x + y) as f32 * 32.0);
                tiles.push([cx - 64.0, cy, cx + 64.0, cy + 64.0]);
            }
        }
        for t in &tiles {
            d.add([clip(t[0], t[1]), clip(t[2], t[3])].into_iter(), [0.0, 0.0, side, side]);
        }
        let parts = whole(&d);
        let area: f32 = parts.iter().map(|p| (p.u[1] - p.u[0]) * (p.v[1] - p.v[0])).sum();
        assert!((0.25..0.36).contains(&area), "{area} in {}", parts.len());
        assert!(parts.len() <= 20 && parts.windows(2).all(|p| p[0].v[1] <= p[1].v[0]));
        for (n, t) in tiles.iter().enumerate() {
            // Each point of it, and as far as the smaller levels reach.
            for (x, y) in (0..=8).flat_map(|i| (0..=8).map(move |j| (i as f32 / 8.0, j as f32 / 8.0))) {
                let u = (t[0] - 12.0 + (t[2] - t[0] + 24.0) * x) / side;
                let v = (t[1] - 12.0 + (t[3] - t[1] + 24.0) * y) / side;
                let inside = |p: &&Part| (p.u[0]..=p.u[1]).contains(&u.clamp(0.0, 1.0)) && (p.v[0]..=p.v[1]).contains(&v.clamp(0.0, 1.0));
                assert!(parts.iter().any(|p| inside(&p)), "{n}: {u} {v}");
            }
        }
        // Out of the texture, nothing; who knows where, everywhere.
        let before = d.clone();
        d.add([clip(-90.0, -90.0), clip(-40.0, 2000.0)].into_iter(), [0.0, 0.0, side, side]);
        assert_eq!(d, before);
        d.add([[f32::NAN, 0.0]].into_iter(), [0.0, 0.0, side, side]);
        assert_eq!(whole(&d), [Part { u: [0.0, 1.0], v: [0.0, 1.0] }]);
    }
}
