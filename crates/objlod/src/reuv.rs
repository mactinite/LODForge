//! ReUV (docs/re/object-lod-spec.md section 5): a shape whose UVs tile beyond 0..1 is re-cut
//! along the integer UV lines so that every piece fits one texture repeat, and each piece's UVs
//! are shifted into 0..1. The rendered texture is unchanged (each piece shows the same part of
//! the repeating texture it showed before); the triangle count grows by the cuts. Afterwards the
//! piece can be remapped into an atlas tile like an untiled shape.
//!
//! Algorithm (ours): every triangle is clipped against the lines `u = k` and `v = k` that cross
//! it (Sutherland-Hodgman against each line, both sides kept), each resulting convex polygon is
//! fan-triangulated and wrapped by the integer cell of its centroid. New vertices interpolate
//! positions, UVs, colours and the direction vectors linearly (directions renormalized).

use std::collections::HashMap;

use crate::mesh::MeshPart;
use crate::transform::normalize;

/// A vertex with every attribute, for interpolation.
#[derive(Clone, Copy)]
struct V {
    p: [f32; 3],
    uv: [f32; 2],
    n: [f32; 3],
    t: [f32; 3],
    b: [f32; 3],
    c: [f32; 4],
}

fn lerp3(a: [f32; 3], b: [f32; 3], s: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * s, a[1] + (b[1] - a[1]) * s, a[2] + (b[2] - a[2]) * s]
}

impl V {
    fn lerp(&self, o: &V, s: f32) -> V {
        V {
            p: lerp3(self.p, o.p, s),
            uv: [self.uv[0] + (o.uv[0] - self.uv[0]) * s, self.uv[1] + (o.uv[1] - self.uv[1]) * s],
            n: normalize(lerp3(self.n, o.n, s), self.n),
            t: normalize(lerp3(self.t, o.t, s), self.t),
            b: normalize(lerp3(self.b, o.b, s), self.b),
            c: [self.c[0] + (o.c[0] - self.c[0]) * s, self.c[1] + (o.c[1] - self.c[1]) * s, self.c[2] + (o.c[2] - self.c[2]) * s, self.c[3] + (o.c[3] - self.c[3]) * s],
        }
    }
}

/// Splits a convex polygon at `coord(uv) = k`, returning the parts on each side (empty when the
/// line misses the polygon). The cut vertex is interpolated along the edge as the polygon walks
/// it; with `canonical`, from the endpoint below the line to the one above it instead, so that
/// both triangles sharing an edge compute the same vertex and the pieces weld (the welded
/// fallback of [`try_recut`] only: the last bits of a cut vertex depend on the direction).
fn split(poly: &[V], axis: usize, k: f32, canonical: bool) -> (Vec<V>, Vec<V>) {
    let mut below = Vec::new();
    let mut above = Vec::new();
    let n = poly.len();
    for i in 0..n {
        let a = &poly[i];
        let b = &poly[(i + 1) % n];
        let (da, db) = (a.uv[axis] - k, b.uv[axis] - k);
        if da <= 0.0 {
            below.push(*a);
        }
        if da >= 0.0 {
            above.push(*a);
        }
        if (da < 0.0 && db > 0.0) || (da > 0.0 && db < 0.0) {
            let (from, to, dfrom, dto) = if canonical && da > 0.0 { (b, a, db, da) } else { (a, b, da, db) };
            let s = dfrom / (dfrom - dto);
            let mut m = from.lerp(to, s);
            m.uv[axis] = k;
            below.push(m);
            above.push(m);
        }
    }
    (below, above)
}

/// Whether the UVs tile beyond one repeat (any UV outside `[-tol, 1 + tol]`).
pub fn needs_recut(uvs: &[[f32; 2]], tol: f32) -> bool {
    uvs.iter().any(|uv| uv[0] < -tol || uv[0] > 1.0 + tol || uv[1] < -tol || uv[1] > 1.0 + tol)
}

/// Most UV cells (repeats) one triangle is cut into; beyond that its UVs are taken as broken.
pub const MAX_CELLS: f32 = 1024.0;

/// Most vertices / triangles of a re-cut part: the limits of one `BSTriShape` (u16 counts).
const MAX_PER_PART: usize = u16::MAX as usize;

/// The bit pattern of every attribute of a vertex: equal vertices are written once.
fn weld_key(v: &V) -> [u32; 18] {
    let mut k = [0u32; 18];
    let all = v.p.iter().chain(&v.uv).chain(&v.n).chain(&v.t).chain(&v.b).chain(&v.c);
    for (slot, x) in k.iter_mut().zip(all) {
        *slot = x.to_bits();
    }
    k
}

/// The vertex count past which the unshared cut used to stop taking triangles.
const UNSHARED_STOP: usize = u16::MAX as usize - 8;

/// The re-cut part: every triangle within one integer UV cell, UVs wrapped into 0..1. When the
/// result would not fit one shape (more than 65,535 vertices or triangles) the part is returned
/// as it was, uncut and with every triangle; callers that must know use [`try_recut`].
pub fn recut(part: &MeshPart) -> MeshPart {
    try_recut(part).unwrap_or_else(|| part.clone())
}

/// [`recut`], or `None` when the re-cut part cannot fit one shape (the caller then keeps the
/// uncut part); no triangle is ever left out.
///
/// Every piece gets vertices of its own (three for an uncut triangle), in triangle order: the
/// layout this cut has always written. Only a part that outgrows the 16-bit limits that way
/// (where the cut used to stop and leave the remaining triangles out) is cut again with
/// vertices of identical attributes shared between the pieces, and `None` is returned when
/// that does not fit either.
pub fn try_recut(part: &MeshPart) -> Option<MeshPart> {
    cut(part, false).or_else(|| cut(part, true))
}

/// The cut with unshared (`weld` false) or shared vertices; `None` when it does not fit one
/// shape. Unshared, that is also where the cut used to stop: past [`UNSHARED_STOP`] vertices
/// with triangles still to come.
fn cut(part: &MeshPart, weld: bool) -> Option<MeshPart> {
    let vert = |i: usize| V {
        p: part.positions[i],
        uv: part.uvs[i],
        n: part.normals[i],
        t: part.tangents[i],
        b: part.bitangents[i],
        c: part.colors.as_ref().map(|c| c[i].map(f32::from)).unwrap_or([255.0; 4]),
    };
    let mut out: Vec<V> = Vec::new();
    let mut tris: Vec<[u16; 3]> = Vec::new();
    // Lookup only: output indices follow first use, so the order does not depend on the map.
    let mut welded: HashMap<[u32; 18], u16> = HashMap::new();
    let mut idx: Vec<u16> = Vec::new();
    // False when the part outgrew one shape.
    let mut push_polygon = |poly: &[V], out: &mut Vec<V>, tris: &mut Vec<[u16; 3]>| -> bool {
        if poly.len() < 3 {
            return true;
        }
        let cu = poly.iter().map(|v| v.uv[0]).sum::<f32>() / poly.len() as f32;
        let cv = poly.iter().map(|v| v.uv[1]).sum::<f32>() / poly.len() as f32;
        let (ou, ov) = (cu.floor(), cv.floor());
        idx.clear();
        if !weld && out.len() + poly.len() > MAX_PER_PART {
            return false;
        }
        for v in poly {
            let mut w = *v;
            w.uv = [(v.uv[0] - ou).clamp(0.0, 1.0), (v.uv[1] - ov).clamp(0.0, 1.0)];
            if !weld {
                idx.push(out.len() as u16);
                out.push(w);
                continue;
            }
            let key = weld_key(&w);
            let i = match welded.get(&key) {
                Some(&i) => i,
                None => {
                    if out.len() >= MAX_PER_PART {
                        return false;
                    }
                    let i = out.len() as u16;
                    welded.insert(key, i);
                    out.push(w);
                    i
                }
            };
            idx.push(i);
        }
        for i in 1..poly.len() - 1 {
            tris.push([idx[0], idx[i], idx[i + 1]]);
        }
        tris.len() <= MAX_PER_PART
    };
    for (ti, tri) in part.triangles.iter().enumerate() {
        let mut poly = vec![vert(tri[0] as usize), vert(tri[1] as usize), vert(tri[2] as usize)];
        // Broken UVs (non-finite, or a triangle over more than MAX_CELLS repeats, e.g. a generated
        // LOD model with UVs up to 56352) are not cut: the triangle stays whole with its UVs
        // squeezed into one repeat. Cutting them would take hours and millions of pieces.
        let span = |a: usize| {
            let lo = poly.iter().map(|v| v.uv[a]).fold(f32::INFINITY, f32::min);
            let hi = poly.iter().map(|v| v.uv[a]).fold(f32::NEG_INFINITY, f32::max);
            hi.floor() - lo.floor() + 1.0
        };
        let cells = span(0) * span(1);
        if !cells.is_finite() || cells > MAX_CELLS {
            for v in &mut poly {
                v.uv = v.uv.map(|x| if x.is_finite() { x.rem_euclid(1.0) } else { 0.0 });
            }
            if !push_polygon(&poly, &mut out, &mut tris) {
                return None;
            }
            continue;
        }
        // Cuts at the integer u lines strictly inside the triangle's u range, then the v lines.
        let mut pieces = vec![poly];
        for axis in 0..2 {
            let mut next = Vec::new();
            for piece in pieces {
                let lo = piece.iter().map(|v| v.uv[axis]).fold(f32::INFINITY, f32::min);
                let hi = piece.iter().map(|v| v.uv[axis]).fold(f32::NEG_INFINITY, f32::max);
                let mut current = vec![piece];
                let (k0, k1) = ((lo.floor() as i64) + 1, hi.ceil() as i64 - 1);
                for k in k0..=k1 {
                    let kf = k as f32;
                    let mut after = Vec::new();
                    for c in current {
                        let (below, above) = split(&c, axis, kf, weld);
                        if below.len() >= 3 {
                            after.push(below);
                        }
                        if above.len() >= 3 {
                            after.push(above);
                        }
                    }
                    current = after;
                }
                next.extend(current);
            }
            pieces = next;
        }
        for piece in &pieces {
            if !push_polygon(piece, &mut out, &mut tris) {
                return None;
            }
        }
        if !weld && out.len() > UNSHARED_STOP && ti + 1 < part.triangles.len() {
            return None;
        }
    }
    Some(MeshPart {
        name: part.name.clone(),
        index: part.index,
        textures: part.textures.clone(),
        shader: part.shader.clone(),
        positions: out.iter().map(|v| v.p).collect(),
        uvs: out.iter().map(|v| v.uv).collect(),
        normals: out.iter().map(|v| v.n).collect(),
        tangents: out.iter().map(|v| v.t).collect(),
        bitangents: out.iter().map(|v| v.b).collect(),
        colors: part.colors.as_ref().map(|_| out.iter().map(|v| v.c.map(|x| x.round().clamp(0.0, 255.0) as u8)).collect()),
        triangles: tris,
        source_normals: part.source_normals,
        source_tangents: part.source_tangents,
        legacy: part.legacy,
        alpha: part.alpha,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mesh::ShaderSource;

    fn quad(uvs: [[f32; 2]; 4]) -> MeshPart {
        MeshPart {
            name: "S".into(),
            index: 0,
            textures: Default::default(),
            shader: ShaderSource::Lighting(Default::default()),
            positions: vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [100.0, 100.0, 0.0], [0.0, 100.0, 0.0]],
            uvs: uvs.to_vec(),
            normals: vec![[0.0, 0.0, 1.0]; 4],
            tangents: vec![[1.0, 0.0, 0.0]; 4],
            bitangents: vec![[0.0, 1.0, 0.0]; 4],
            colors: Some(vec![[0, 0, 0, 255], [255, 255, 255, 255], [255, 255, 255, 255], [0, 0, 0, 255]]),
            triangles: vec![[0, 1, 2], [0, 2, 3]],
            source_normals: true,
            source_tangents: true,
            legacy: false,
            alpha: None,
        }
    }

    #[test]
    fn untiled_quad_is_unchanged() {
        let p = quad([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        assert!(!needs_recut(&p.uvs, 0.2));
        let r = recut(&p);
        assert_eq!(r.triangles.len(), 2);
        assert!(r.uvs.iter().all(|uv| (0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1])));
    }

    #[test]
    fn tiled_quad_is_cut_and_wrapped() {
        // A quad tiled 2 x 2: four pieces of two triangles each, UVs inside 0..1, same area.
        let p = quad([[0.0, 0.0], [2.0, 0.0], [2.0, 2.0], [0.0, 2.0]]);
        assert!(needs_recut(&p.uvs, 0.2));
        let r = recut(&p);
        assert!(r.triangles.len() >= 8);
        assert!(r.uvs.iter().all(|uv| (0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1])));
        let area = |t: &[u16; 3], pos: &[[f32; 3]]| {
            let (a, b, c) = (pos[t[0] as usize], pos[t[1] as usize], pos[t[2] as usize]);
            ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs() / 2.0
        };
        let total: f32 = r.triangles.iter().map(|t| area(t, &r.positions)).sum();
        assert!((total - 10_000.0).abs() < 0.5, "{total}");
        // The cut at x = 50 interpolated the colour.
        assert!(r.colors.as_ref().unwrap().iter().any(|c| c[0] > 100 && c[0] < 160));
        // Interpolated positions sit on the cut lines.
        assert!(r.positions.iter().any(|p| (p[0] - 50.0).abs() < 1e-3));
    }

    /// A flat `n x n` grid of quads whose UVs run 0..`uv_max` over the whole grid.
    fn grid(n: usize, uv_max: f32) -> MeshPart {
        let mut p = quad([[0.0; 2]; 4]);
        let w = n + 1;
        let at = |i: usize| i as f32 / n as f32;
        p.positions = (0..w * w).map(|k| [at(k % w) * 100.0, at(k / w) * 100.0, 0.0]).collect();
        p.uvs = (0..w * w).map(|k| [at(k % w) * uv_max, at(k / w) * uv_max]).collect();
        p.normals = vec![[0.0, 0.0, 1.0]; w * w];
        p.tangents = vec![[1.0, 0.0, 0.0]; w * w];
        p.bitangents = vec![[0.0, 1.0, 0.0]; w * w];
        p.colors = None;
        p.triangles.clear();
        for y in 0..n {
            for x in 0..n {
                let a = (y * w + x) as u16;
                p.triangles.push([a, a + 1, a + w as u16 + 1]);
                p.triangles.push([a, a + w as u16 + 1, a + w as u16]);
            }
        }
        p
    }

    fn area(p: &MeshPart) -> f64 {
        p.triangles
            .iter()
            .map(|t| {
                let (a, b, c) = (p.positions[t[0] as usize], p.positions[t[1] as usize], p.positions[t[2] as usize]);
                f64::from(((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs()) / 2.0
            })
            .sum()
    }

    #[test]
    fn parts_that_fit_keep_the_unshared_layout() {
        // An untiled quad: every triangle gets three vertices of its own, in triangle order.
        let p = quad([[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]);
        let r = try_recut(&p).unwrap();
        assert_eq!(r.triangles, [[0, 1, 2], [3, 4, 5]]);
        assert_eq!(r.positions, [0usize, 1, 2, 0, 2, 3].map(|i| p.positions[i]));
        assert_eq!(r.uvs, [0usize, 1, 2, 0, 2, 3].map(|i| p.uvs[i]));
        // An overshooting quad (UVs to 1.2): every piece is a fan over its own vertices, so the
        // vertex count is the triangles plus two per piece and every index is used in order.
        let r = try_recut(&quad([[0.0, 0.0], [1.2, 0.0], [1.2, 1.2], [0.0, 1.2]])).unwrap();
        let mut next = 0u16;
        let mut pieces = 0;
        for t in &r.triangles {
            if t[0] == next {
                // First triangle of a piece.
                pieces += 1;
                assert_eq!(*t, [next, next + 1, next + 2]);
                next += 3;
            } else {
                // The piece's fan goes on with one new vertex.
                assert_eq!((t[1], t[2]), (next - 1, next));
                next += 1;
            }
        }
        assert_eq!(r.positions.len(), usize::from(next));
        assert_eq!(r.positions.len(), r.triangles.len() + 2 * pieces);
        assert!(pieces >= 6, "{pieces} pieces");
        // A cut vertex is interpolated along the edge as its triangle walks it: the diagonal
        // from (100, 100) at UV 1.2 back to the origin, cut at u = 1.
        let (da, db) = (1.2f32 - 1.0, 0.0f32 - 1.0);
        let x = 100.0 + (0.0 - 100.0) * (da / (da - db));
        assert!(r.positions.iter().any(|p| p[0].to_bits() == x.to_bits() && p[1].to_bits() == x.to_bits()), "{x}");
        // A part of 5,000 untiled triangles: 15,000 vertices, as always.
        let same = try_recut(&grid(50, 1.0)).unwrap();
        assert_eq!((same.positions.len(), same.triangles.len()), (15_000, 5000));
    }

    #[test]
    fn large_parts_keep_every_triangle_and_share_vertices() {
        // 30,258 triangles: unshared vertices (three per triangle) pass the 16-bit limit, where
        // the cut used to stop and leave the rest of the part out. Such a part is cut with
        // shared vertices instead.
        let p = grid(123, 1.2);
        assert!(cut(&p, false).is_none());
        assert!(needs_recut(&p.uvs, 0.002));
        let r = try_recut(&p).expect("fits one shape once welded");
        assert!(r.triangles.len() >= p.triangles.len());
        assert!((area(&r) - 10_000.0).abs() < 1.0, "{}", area(&r));
        // The source vertices, the seam copies and the cut vertices: far below 3 per triangle.
        assert!(r.positions.len() < p.positions.len() + 4 * 124 * 3, "{} vertices", r.positions.len());
        assert!(r.triangles.iter().flatten().all(|&i| (i as usize) < r.positions.len()));
        assert!(r.uvs.iter().all(|uv| (0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1])));
        // Shared, uncut and unwrapped: the same vertices and triangles as the source.
        let same = cut(&grid(50, 1.0), true).unwrap();
        assert_eq!((same.positions.len(), same.triangles.len()), (51 * 51, 5000));
        // Up to the old stopping point the unshared layout stands: 21,842 triangles fit, and one
        // more would have been the first triangle left out.
        let mut fits = grid(105, 1.0);
        fits.triangles.truncate(21_843);
        assert_eq!(cut(&fits, false).unwrap().positions.len(), 65_529);
        fits.triangles.push([0, 1, 2]);
        assert!(cut(&fits, false).is_none());
        assert_eq!(try_recut(&fits).unwrap().triangles.len(), 21_844);
    }

    #[test]
    fn parts_that_outgrow_one_shape_are_not_cut() {
        // 65,522 triangles: the cuts at u = 1 and v = 1 push it past 65,535.
        let p = grid(181, 1.2);
        assert!(try_recut(&p).is_none());
        let r = recut(&p);
        assert_eq!(r.triangles, p.triangles);
        assert_eq!(r.positions, p.positions);
        assert_eq!(r.uvs, p.uvs);
    }

    #[test]
    fn offset_tile_wraps() {
        let p = quad([[3.0, 1.0], [4.0, 1.0], [4.0, 2.0], [3.0, 2.0]]);
        let r = recut(&p);
        assert_eq!(r.triangles.len(), 2);
        assert!(r.uvs.iter().all(|uv| (0.0..=1.0).contains(&uv[0]) && (0.0..=1.0).contains(&uv[1])));
        assert_eq!(r.uvs[1], [1.0, 0.0]);
    }

    #[test]
    fn huge_and_infinite_uvs_are_not_cut() {
        let t = std::time::Instant::now();
        let a = recut(&quad([[0.0, 0.0], [1324.0, 0.0], [1324.0, 56352.0], [0.0, 56352.0]]));
        assert_eq!(a.triangles.len(), 2);
        let b = recut(&quad([[f32::NEG_INFINITY, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]]));
        assert!(b.uvs.iter().all(|v| v[0].is_finite() && v[1].is_finite()));
        assert!(t.elapsed().as_secs_f64() < 1.0);
    }
}
