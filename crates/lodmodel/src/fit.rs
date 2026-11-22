//! Pushing a simplified surface back out to its source ([`fit_outward`]), with the triangle
//! grid and the vector helpers it needs.

use super::*;

/// Triangles in a uniform grid for nearest-triangle queries within a cap distance.
pub(crate) struct TriGrid {
    pub(crate) cell: f32,
    pub(crate) cap: f32,
    pub(crate) tris: Vec<[[f32; 3]; 3]>,
    pub(crate) normals: Vec<[f32; 3]>,
    pub(crate) map: HashMap<[i32; 3], Vec<u32>>,
}

impl TriGrid {
    pub(crate) fn new(tris: Vec<[[f32; 3]; 3]>, cap: f32) -> TriGrid {
        let cell = (cap * 2.0).max(1.0);
        let mut map: HashMap<[i32; 3], Vec<u32>> = HashMap::new();
        let normals = tris
            .iter()
            .map(|q| {
                let n = cross3(sub3(q[1], q[0]), sub3(q[2], q[0]));
                let l = dot3(n, n).sqrt();
                if l > 0.0 { n.map(|x| x / l) } else { [0.0; 3] }
            })
            .collect();
        for (ti, q) in tris.iter().enumerate() {
            let lo = [0, 1, 2].map(|k| ((q[0][k].min(q[1][k]).min(q[2][k]) - cap) / cell).floor() as i32);
            let hi = [0, 1, 2].map(|k| ((q[0][k].max(q[1][k]).max(q[2][k]) + cap) / cell).floor() as i32);
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        map.entry([x, y, z]).or_default().push(ti as u32);
                    }
                }
            }
        }
        TriGrid { cell, cap, tris, normals, map }
    }

    /// The nearest triangle facing like `facing` (unit normal) within the cap: (distance,
    /// triangle, barycentrics, whether `p` lies outside it).
    pub(crate) fn nearest(&self, p: [f32; 3], facing: [f32; 3]) -> Option<(f32, usize, [f32; 3], bool)> {
        let c = p.map(|x| (x / self.cell).floor() as i32);
        let mut best: Option<(f32, usize, [f32; 3], bool)> = None;
        for &ti in self.map.get(&c)? {
            let n = self.normals[ti as usize];
            if dot3(n, facing) < 0.5 {
                continue;
            }
            let q = self.tris[ti as usize];
            let (cp, bary) = closest_on_triangle(p, q[0], q[1], q[2]);
            let d = sub3(p, cp);
            let dist = dot3(d, d).sqrt();
            if dist <= self.cap && best.is_none_or(|b| dist < b.0) {
                best = Some((dist, ti as usize, bary, dot3(d, n) > 0.0));
            }
        }
        best
    }
}

pub(crate) fn sub3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(crate) fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// Points on triangles, about one per `spacing`^2 of area (at least the centroid), each with its
/// triangle's unit normal.
pub(crate) fn surface_samples(tris: &[[[f32; 3]; 3]], spacing: f32) -> Vec<([f32; 3], [f32; 3])> {
    let mut out = Vec::new();
    for q in tris {
        let (a, b, c) = (q[0], q[1], q[2]);
        let n = cross3(sub3(b, a), sub3(c, a));
        let area = 0.5 * dot3(n, n).sqrt();
        if area <= 0.0 {
            continue;
        }
        let n = n.map(|x| x / (2.0 * area));
        let k = ((area / (spacing * spacing)).sqrt().ceil() as usize).clamp(1, 6);
        for i in 0..k {
            for j in 0..k - i {
                let (u, v) = ((i as f32 + 1.0 / 3.0) / k as f32, (j as f32 + 1.0 / 3.0) / k as f32);
                let w = 1.0 - u - v;
                out.push(([a[0] * w + b[0] * u + c[0] * v, a[1] * w + b[1] * u + c[1] * v, a[2] * w + b[2] * u + c[2] * v], n));
            }
        }
    }
    out
}

/// Pushes a simplified surface back out to its source. Edge collapse keeps a subset of the
/// source vertices, so wherever the source is convex (peaks, ridges, corners) the result cuts
/// inside it and the silhouette shrinks. Points sampled on the source triangles (`source`) that
/// lie outside the simplified surface (`lod`, same vertex space) vote, by their distance and the
/// barycentric weight of their nearest point, on the three vertices of the nearest simplified
/// triangle facing the same way (so the far side of a thin part never pushes the near side);
/// each vertex position (coincident vertices together, so seams stay closed) moves along its
/// area-weighted surface normal by the weighted 85th percentile of its votes (points inside vote
/// 0, so one spike cannot inflate a face), at most `max_error`. Two rounds; locked (extent)
/// vertices stay. The result is kept only if the mismatch both ways (source outside the result
/// plus result outside the source, mean distance over surface samples) drops; else `moved` is
/// left as it was. Returns whether it was kept.
/// Quantile of a vertex's votes it moves to: the median balances cutting inside a convex bump
/// against overshooting beside it (tuned on 203 landscape and 40 architecture / clutter models with
/// the `lod_coverage --generated` example: 0.5 / 2 beat 0.7 and 0.85, and weight 1).
pub(crate) const FIT_QUANTILE: f32 = 0.5;
/// Weight of the source sticking out of the result against the result sticking out of the source
/// in [`fit_outward`]'s keep test: a shrunken peak against the sky shows more than a slight bulge.
pub(crate) const FIT_LOSS_WEIGHT: f32 = 2.0;

pub(crate) fn fit_outward(positions: &[[f32; 3]], source: &[u32], lod: &[u32], locked: &[bool], max_error: f32, moved: &mut [[f32; 3]]) -> bool {
    let key = |v: u32| positions[v as usize].map(f32::to_bits);
    let lod_tris: Vec<[u32; 3]> = lod.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect();
    if lod_tris.is_empty() {
        return false;
    }
    let spacing = (max_error * 0.5).max(1.0);
    let src_tris: Vec<[[f32; 3]; 3]> = source.chunks_exact(3).map(|t| [0, 1, 2].map(|k| positions[t[k] as usize])).collect();
    let src_samples = surface_samples(&src_tris, spacing);
    let src_grid = TriGrid::new(src_tris, max_error);
    let lod_pos = |m: &[[f32; 3]]| -> Vec<[[f32; 3]; 3]> { lod_tris.iter().map(|t| t.map(|v| m[v as usize])).collect() };
    // Mean distance of the source outside the result plus of the result outside the source.
    let mismatch = |m: &[[f32; 3]]| -> f32 {
        let grid = TriGrid::new(lod_pos(m), max_error);
        let a = src_samples.iter().filter_map(|&(s, n)| grid.nearest(s, n)).map(|h| if h.3 { h.0 } else { 0.0 }).sum::<f32>() / src_samples.len().max(1) as f32;
        let lod_samples = surface_samples(&lod_pos(m), spacing);
        let b = lod_samples.iter().filter_map(|&(s, n)| src_grid.nearest(s, n)).map(|h| if h.3 { h.0 } else { 0.0 }).sum::<f32>() / lod_samples.len().max(1) as f32;
        FIT_LOSS_WEIGHT * a + b
    };
    let before_err = mismatch(moved);
    let before: Vec<(u32, [f32; 3])> = lod.iter().map(|&v| (v, moved[v as usize])).collect();
    for _round in 0..2 {
        let grid = TriGrid::new(lod_pos(moved), max_error);
        // Votes per position: (distance outside, weight); inside samples vote 0.
        let mut votes: HashMap<[u32; 3], Vec<(f32, f32)>> = HashMap::new();
        for &(s, n) in &src_samples {
            let Some((d, ti, bary, outside)) = grid.nearest(s, n) else { continue };
            for (k, &v) in lod_tris[ti].iter().enumerate() {
                if bary[k] > 0.0 {
                    votes.entry(key(v)).or_default().push((if outside { d } else { 0.0 }, bary[k]));
                }
            }
        }
        // Area-weighted normals per position, from the simplified surface.
        // Per position: summed face normals, summed face normal lengths (how much the faces
        // agree on a direction) and the summed / counted edge lengths around it.
        let mut normals: HashMap<[u32; 3], ([f32; 3], f32, f32, u32)> = HashMap::new();
        for t in &lod_tris {
            let q = t.map(|v| moved[v as usize]);
            let n = cross3(sub3(q[1], q[0]), sub3(q[2], q[0]));
            let nl = dot3(n, n).sqrt();
            for (i, &v) in t.iter().enumerate() {
                let e = normals.entry(key(v)).or_insert(([0.0; 3], 0.0, 0.0, 0));
                for k in 0..3 {
                    e.0[k] += n[k];
                }
                e.1 += nl;
                for j in [(i + 1) % 3, (i + 2) % 3] {
                    let d = sub3(q[j], q[i]);
                    e.2 += dot3(d, d).sqrt();
                    e.3 += 1;
                }
            }
        }
        let mut shift: HashMap<[u32; 3], [f32; 3]> = HashMap::new();
        for (k, mut list) in votes {
            list.sort_by(|a, b| a.0.total_cmp(&b.0));
            let total: f32 = list.iter().map(|x| x.1).sum();
            let (mut acc, mut d) = (0.0, 0.0);
            for (dist, w) in &list {
                acc += w;
                if acc >= FIT_QUANTILE * total {
                    d = *dist;
                    break;
                }
            }
            let Some(&(n, total, edges, count)) = normals.get(&k) else { continue };
            let nl = dot3(n, n).sqrt();
            // Faces that disagree on a direction (a lid meeting the staves, a fold, a seam
            // between parts) give no direction to move along; a vertex never moves more than
            // half its mean edge length, so it cannot become a spike.
            if d > 0.0 && nl > 0.5 * total && count > 0 {
                let d = d.min(max_error).min(0.5 * edges / count as f32);
                shift.insert(k, n.map(|x| x / nl * d));
            }
        }
        if shift.is_empty() {
            break;
        }
        let mut done = std::collections::HashSet::new();
        for &v in lod {
            if locked[v as usize] || !done.insert(v) {
                continue;
            }
            if let Some(s) = shift.get(&key(v)) {
                let p = &mut moved[v as usize];
                for k in 0..3 {
                    p[k] += s[k];
                }
            }
        }
    }
    if mismatch(moved) < before_err * 0.98 {
        true
    } else {
        for (v, q) in before {
            moved[v as usize] = q;
        }
        false
    }
}

/// The point of triangle `abc` closest to `p`, and its barycentric weights (Ericson, Real-Time
/// Collision Detection 5.1.5).
pub(crate) fn closest_on_triangle(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> ([f32; 3], [f32; 3]) {
    let sub = |x: [f32; 3], y: [f32; 3]| [x[0] - y[0], x[1] - y[1], x[2] - y[2]];
    let at = |u: f32, v: f32, w: f32| [a[0] * u + b[0] * v + c[0] * w, a[1] * u + b[1] * v + c[1] * w, a[2] * u + b[2] * v + c[2] * w];
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot3(ab, ap), dot3(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return (a, [1.0, 0.0, 0.0]);
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot3(ab, bp), dot3(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return (b, [0.0, 1.0, 0.0]);
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return (at(1.0 - v, v, 0.0), [1.0 - v, v, 0.0]);
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot3(ab, cp), dot3(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return (c, [0.0, 0.0, 1.0]);
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return (at(1.0 - w, 0.0, w), [1.0 - w, 0.0, w]);
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return (at(0.0, 1.0 - w, w), [0.0, 1.0 - w, w]);
    }
    let denom = 1.0 / (va + vb + vc);
    let (v, w) = (vb * denom, vc * denom);
    (at(1.0 - v - w, v, w), [1.0 - v - w, v, w])
}
