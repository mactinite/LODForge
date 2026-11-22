//! The silhouette check: orthographic coverage frames of a mesh and their comparison.

/// Orthographic silhouette frames of a mesh from five directions (along Y, X, Z and the two
/// horizontal diagonals), `texel` units per texel, reduced to the covered texel count of each
/// `BLOCK` x `BLOCK` texel block, framed on the reference mesh with a block of margin. The same
/// frames rasterize the reference and each result, so [`coverage`] compares like with like; a
/// result vertex outside the frame is clipped (its extent is checked separately).
pub(crate) struct Frames {
    pub(crate) views: Vec<Frame>,
}

pub(crate) struct Frame {
    pub(crate) right: [f32; 3],
    pub(crate) up: [f32; 3],
    pub(crate) x0: f32,
    pub(crate) z0: f32,
    pub(crate) texel: f32,
    /// Texels.
    pub(crate) w: usize,
    pub(crate) h: usize,
    /// Blocks.
    pub(crate) bw: usize,
    pub(crate) bh: usize,
}

pub(crate) const BLOCK: usize = 4;
pub(crate) const MAX_TEXELS: f32 = 1024.0;
/// Smallest share of the model's silhouette blocks (in the same view) a part needs for a check
/// of its own.
pub(crate) const PART_SHARE: f32 = 0.03;

impl Frames {
    pub(crate) fn new(positions: &[[f32; 3]], indices: &[u32], texel: f32) -> Frames {
        let s = std::f32::consts::FRAC_1_SQRT_2;
        let dirs: [([f32; 3], [f32; 3]); 5] = [
            ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
            ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]),
            ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]),
            ([s, -s, 0.0], [0.0, 0.0, 1.0]),
            ([s, s, 0.0], [0.0, 0.0, 1.0]),
        ];
        let used: Vec<[f32; 3]> = indices.iter().map(|&i| positions[i as usize]).collect();
        let views = dirs
            .iter()
            .map(|&(right, up)| {
                let (mut x0, mut x1, mut z0, mut z1) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
                for p in &used {
                    let x = dot3(*p, right);
                    let z = dot3(*p, up);
                    x0 = x0.min(x);
                    x1 = x1.max(x);
                    z0 = z0.min(z);
                    z1 = z1.max(z);
                }
                if used.is_empty() {
                    (x0, x1, z0, z1) = (0.0, 1.0, 0.0, 1.0);
                }
                let margin = texel * BLOCK as f32;
                let (x0, x1, z0, z1) = (x0 - margin, x1 + margin, z0 - margin, z1 + margin);
                let texel = texel.max((x1 - x0).max(z1 - z0) / MAX_TEXELS).max(1e-3);
                let w = ((x1 - x0) / texel).ceil().max(1.0) as usize;
                let h = ((z1 - z0) / texel).ceil().max(1.0) as usize;
                Frame { right, up, x0, z0, texel, w, h, bw: w.div_ceil(BLOCK), bh: h.div_ceil(BLOCK) }
            })
            .collect();
        Frames { views }
    }

    /// One block mask per view: covered texels per block.
    pub(crate) fn masks(&self, positions: &[[f32; 3]], indices: &[u32]) -> Vec<Vec<u16>> {
        self.views.iter().map(|f| f.mask(positions, indices)).collect()
    }
}

pub(crate) fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Frame {
    /// Rasterizes the triangles into texels (the interior at texel centres, either winding, and
    /// the three edges as lines, so a sliver or an edge-on surface covers the same texels whether
    /// it is one triangle or a thousand) and returns the covered texels per block.
    pub(crate) fn mask(&self, positions: &[[f32; 3]], indices: &[u32]) -> Vec<u16> {
        let mut bits = vec![false; self.w * self.h];
        let proj = |p: [f32; 3]| [(dot3(p, self.right) - self.x0) / self.texel, (dot3(p, self.up) - self.z0) / self.texel];
        let mark = |x: f32, y: f32, bits: &mut Vec<bool>| {
            if x >= 0.0 && y >= 0.0 && (x as usize) < self.w && (y as usize) < self.h {
                bits[y as usize * self.w + x as usize] = true;
            }
        };
        for t in indices.chunks_exact(3) {
            let a = proj(positions[t[0] as usize]);
            let b = proj(positions[t[1] as usize]);
            let c = proj(positions[t[2] as usize]);
            for (p, q) in [(a, b), (b, c), (c, a)] {
                let steps = ((q[0] - p[0]).abs().max((q[1] - p[1]).abs()).ceil() as usize).clamp(1, 4096);
                for s in 0..=steps {
                    let f = s as f32 / steps as f32;
                    mark(p[0] + (q[0] - p[0]) * f, p[1] + (q[1] - p[1]) * f, &mut bits);
                }
            }
            let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
            let (xmin, xmax) = (a[0].min(b[0]).min(c[0]), a[0].max(b[0]).max(c[0]));
            let (ymin, ymax) = (a[1].min(b[1]).min(c[1]), a[1].max(b[1]).max(c[1]));
            let i0 = (xmin.floor().max(0.0)) as usize;
            let i1 = (xmax.ceil().min(self.w as f32)) as usize;
            let j0 = (ymin.floor().max(0.0)) as usize;
            let j1 = (ymax.ceil().min(self.h as f32)) as usize;
            if i0 >= i1 || j0 >= j1 || area.abs() < 1e-12 {
                continue;
            }
            let sign = if area < 0.0 { -1.0 } else { 1.0 };
            for j in j0..j1 {
                let py = j as f32 + 0.5;
                for i in i0..i1 {
                    let px = i as f32 + 0.5;
                    let w0 = ((b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0])) * sign;
                    let w1 = ((c[0] - b[0]) * (py - b[1]) - (c[1] - b[1]) * (px - b[0])) * sign;
                    let w2 = ((a[0] - c[0]) * (py - c[1]) - (a[1] - c[1]) * (px - c[0])) * sign;
                    if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        bits[j * self.w + i] = true;
                    }
                }
            }
        }
        let mut blocks = vec![0u16; self.bw * self.bh];
        for j in 0..self.h {
            for i in 0..self.w {
                if bits[j * self.w + i] {
                    blocks[(j / BLOCK) * self.bw + i / BLOCK] += 1;
                }
            }
        }
        blocks
    }
}

/// Silhouette of a result against the source's, both as covered texels per block and view: the
/// largest share of the source's coverage the result adds (fill: per block, what it covers beyond
/// the source) and the largest share it loses (loss) over the views (0 for an empty source).
pub(crate) fn coverage(source: &[Vec<u16>], result: &[Vec<u16>]) -> (f32, f32) {
    let mut fill = 0.0f32;
    let mut loss = 0.0f32;
    for (s, r) in source.iter().zip(result) {
        let n: u32 = s.iter().map(|&v| u32::from(v)).sum();
        if n == 0 {
            continue;
        }
        let added: u32 = s.iter().zip(r).map(|(&a, &b)| u32::from(b.saturating_sub(a))).sum();
        let gone: u32 = s.iter().zip(r).map(|(&a, &b)| u32::from(a.saturating_sub(b))).sum();
        fill = fill.max(added as f32 / n as f32);
        loss = loss.max(gone as f32 / n as f32);
    }
    (fill, loss)
}
