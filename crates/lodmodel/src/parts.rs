//! Connected parts of the merged meshes: the weld and union-find they are found by, small-part
//! removal, the extent locks and bounding boxes.

use super::*;

/// Weld grid of the part tests: positions within 1 / this of a game unit are one point.
pub(crate) const WELD_PER_UNIT: f64 = 100.0;

/// The welded points of a vertex buffer: positions on the same cell of the weld grid are one
/// point, numbered in the order the vertices first reach them. Made once for a model; every part
/// test joins the points of its own triangle list over it ([`Parts::join`]), so parts split only
/// by UV or normal seams or material borders count as one.
pub(crate) struct Parts {
    /// Point of each vertex.
    pub(crate) id: Vec<u32>,
    /// Number of points.
    pub(crate) points: usize,
}

impl Parts {
    pub(crate) fn new(positions: &[[f32; 3]]) -> Parts {
        let key = |p: &[f32; 3]| p.map(|v| (f64::from(v) * WELD_PER_UNIT).round() as i64);
        let mut weld: HashMap<[i64; 3], u32> = HashMap::new();
        let id: Vec<u32> = positions
            .iter()
            .map(|p| {
                let n = weld.len() as u32;
                *weld.entry(key(p)).or_insert(n)
            })
            .collect();
        Parts { id, points: weld.len() }
    }

    /// The union-find table of the points after joining the corners of every triangle of
    /// `indices`: [`find`] gives a point's part (the id of one of its points).
    pub(crate) fn join(&self, indices: &[u32]) -> Vec<u32> {
        let id = &self.id;
        let mut parent: Vec<u32> = (0..self.points as u32).collect();
        for t in indices.chunks_exact(3) {
            let a = find(&mut parent, id[t[0] as usize]);
            for &v in &t[1..] {
                let b = find(&mut parent, id[v as usize]);
                if a != b {
                    parent[b as usize] = a;
                }
            }
        }
        parent
    }
}

/// The part of point `x` (with path halving).
pub(crate) fn find(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        parent[x as usize] = parent[parent[x as usize] as usize];
        x = parent[x as usize];
    }
    x
}

/// Connected parts (triangles joined through shared or coincident positions, 0.01-unit grid):
/// the part id of each vertex, u32::MAX for one no triangle uses.
pub(crate) fn connected_parts(parts: &Parts, positions: &[[f32; 3]], indices: &[u32]) -> Vec<u32> {
    let id = &parts.id;
    let mut parent = parts.join(indices);
    let mut used = vec![false; positions.len()];
    for &v in indices {
        used[v as usize] = true;
    }
    (0..positions.len()).map(|v| if used[v] { find(&mut parent, id[v]) } else { u32::MAX }).collect()
}

/// Largest share of the model's area [`drop_small_parts`] removes.
pub(crate) const MAX_DROPPED_AREA: f64 = 0.2;

/// Removes connected parts (triangles joined through shared or coincident vertices) whose
/// bounding box diagonal is below `min_size`: they are too small to see at the level's distance.
/// The largest part always stays, and so does what many small parts add up to: they go smallest
/// first only while the area gone stays under a fifth of the model's (the planks of a deck or the
/// posts of a fence are each small and together the whole object; dropping them all left one).
pub(crate) fn drop_small_parts(parts: &Parts, positions: &[[f32; 3]], indices: &[u32], min_size: f32) -> Vec<u32> {
    let id = &parts.id;
    let mut parent = parts.join(indices);
    let mut boxes: HashMap<u32, ([f32; 3], [f32; 3])> = HashMap::new();
    for &v in indices {
        let r = find(&mut parent, id[v as usize]);
        let p = positions[v as usize];
        let e = boxes.entry(r).or_insert((p, p));
        for k in 0..3 {
            e.0[k] = e.0[k].min(p[k]);
            e.1[k] = e.1[k].max(p[k]);
        }
    }
    let mut area: HashMap<u32, f64> = HashMap::new();
    let mut total = 0.0f64;
    for t in indices.chunks_exact(3) {
        let [a, b, c] = [positions[t[0] as usize], positions[t[1] as usize], positions[t[2] as usize]];
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let cr = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        let s = 0.5 * f64::from((cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt());
        *area.entry(find(&mut parent, id[t[0] as usize])).or_default() += s;
        total += s;
    }
    let diag = |b: &([f32; 3], [f32; 3])| ((b.1[0] - b.0[0]).powi(2) + (b.1[1] - b.0[1]).powi(2) + (b.1[2] - b.0[2]).powi(2)).sqrt();
    // Equal diagonals (mirrored parts): the lowest part id, so the choice does not follow the
    // map's iteration order.
    let largest = boxes.iter().max_by(|a, b| diag(a.1).total_cmp(&diag(b.1)).then(b.0.cmp(a.0))).map(|(r, _)| *r);
    let mut small: Vec<(f32, u32)> = boxes.iter().filter(|(r, b)| Some(**r) != largest && diag(b) < min_size).map(|(r, b)| (diag(b), *r)).collect();
    small.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    // The model's own box must survive: a part at an end of a deck or a fence goes only when
    // what stays still reaches within half `min_size` of the model's extent on every axis.
    let model = boxes.values().fold(([f32::MAX; 3], [f32::MIN; 3]), |m, b| ([m.0[0].min(b.0[0]), m.0[1].min(b.0[1]), m.0[2].min(b.0[2])], [m.1[0].max(b.1[0]), m.1[1].max(b.1[1]), m.1[2].max(b.1[2])]));
    let mut dropped: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut gone = 0.0f64;
    // The box of what stays without one more part, per side: the parts ordered by how far they
    // reach on that side (lowest minimum / highest maximum first), with a cursor that moves past
    // the dropped ones, so each query looks at the first part or two instead of at every part.
    let sides: Vec<Vec<u32>> = (0..6)
        .map(|side| {
            let (k, high) = (side / 2, side % 2 == 1);
            let reach = |r: &u32| if high { boxes[r].1[k] } else { boxes[r].0[k] };
            let mut ids: Vec<u32> = boxes.keys().copied().collect();
            ids.sort_by(|a, b| if high { reach(b).total_cmp(&reach(a)) } else { reach(a).total_cmp(&reach(b)) }.then(a.cmp(b)));
            ids
        })
        .collect();
    let mut cursor = [0usize; 6];
    for (_, r) in small {
        let a = area.get(&r).copied().unwrap_or(0.0);
        if gone + a > MAX_DROPPED_AREA * total {
            break;
        }
        let mut rest = ([f32::MAX; 3], [f32::MIN; 3]);
        for (side, ids) in sides.iter().enumerate() {
            let (k, high) = (side / 2, side % 2 == 1);
            while cursor[side] < ids.len() && dropped.contains(&ids[cursor[side]]) {
                cursor[side] += 1;
            }
            if let Some(first) = ids[cursor[side]..].iter().find(|id| **id != r && !dropped.contains(id)) {
                if high { rest.1[k] = boxes[first].1[k] } else { rest.0[k] = boxes[first].0[k] }
            }
        }
        if (0..3).any(|k| rest.0[k] - model.0[k] > 0.5 * min_size || model.1[k] - rest.1[k] > 0.5 * min_size) {
            continue;
        }
        gone += a;
        dropped.insert(r);
    }
    indices.chunks_exact(3).filter(|t| !dropped.contains(&find(&mut parent, id[t[0] as usize]))).flatten().copied().collect()
}

/// Vertices that pin each connected part's extent: for every part (triangles joined through
/// shared or coincident positions) the vertex nearest to each corner of its bounding box, with
/// an axis thinner than `thin` and a tenth of the part's diagonal folded to its middle (a plank
/// keeps its four footprint corners, a rope its two ends, a block all eight). Every vertex at a chosen position is marked, so a seam
/// cannot free a copy. Locked, the corners stop a thin closed part from collapsing flat and then
/// away: a plank's top face onto its bottom face costs its thickness in quadric error, the
/// degenerate box then has no border edges, and the rest goes for nothing.
pub(crate) fn extent_locks(parts: &Parts, positions: &[[f32; 3]], indices: &[u32], thin: f32) -> Vec<bool> {
    let id = &parts.id;
    let mut parent = parts.join(indices);
    let mut used = vec![false; positions.len()];
    let mut boxes: HashMap<u32, ([f32; 3], [f32; 3])> = HashMap::new();
    for &v in indices {
        used[v as usize] = true;
        let r = find(&mut parent, id[v as usize]);
        let p = positions[v as usize];
        let e = boxes.entry(r).or_insert((p, p));
        for k in 0..3 {
            e.0[k] = e.0[k].min(p[k]);
            e.1[k] = e.1[k].max(p[k]);
        }
    }
    // Per part and corner: the nearest welded position.
    let mut best: HashMap<u32, [(f32, u32); 8]> = HashMap::new();
    for (v, p) in positions.iter().enumerate() {
        if !used[v] {
            continue;
        }
        let r = find(&mut parent, id[v as usize]);
        let b = boxes[&r];
        // An axis folds (its two corners become one) when the part is thin along it: a tenth of
        // the part's diagonal at most, so a plank folds its thickness but keeps its width.
        let fold = (0.1 * ((b.1[0] - b.0[0]).powi(2) + (b.1[1] - b.0[1]).powi(2) + (b.1[2] - b.0[2]).powi(2)).sqrt()).min(thin);
        let e = best.entry(r).or_insert([(f32::MAX, u32::MAX); 8]);
        for (c, slot) in e.iter_mut().enumerate() {
            let mut d = 0.0f32;
            for k in 0..3 {
                let target = if b.1[k] - b.0[k] < fold { 0.5 * (b.0[k] + b.1[k]) } else if c & (1 << k) != 0 { b.1[k] } else { b.0[k] };
                d += (p[k] - target) * (p[k] - target);
            }
            if d < slot.0 {
                *slot = (d, id[v]);
            }
        }
    }
    let chosen: std::collections::HashSet<u32> = best.values().flatten().map(|&(_, w)| w).filter(|&w| w != u32::MAX).collect();
    id.iter().enumerate().map(|(v, w)| used[v] && chosen.contains(w)).collect()
}

/// Bounding box of the vertices the triangles reference: (min, max).
pub(crate) fn extent_of(positions: &[[f32; 3]], indices: &[u32]) -> ([f32; 3], [f32; 3]) {
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for &i in indices {
        let p = positions[i as usize];
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

/// Whether `out` falls short of `full` by more than `tol` on any side of any axis.
pub(crate) fn extent_lost(full: &([f32; 3], [f32; 3]), out: &([f32; 3], [f32; 3]), tol: f32) -> bool {
    (0..3).any(|k| out.0[k] > full.0[k] + tol || out.1[k] < full.1[k] - tol)
}
