//! The bounding volume hierarchy the bake rays are traced against.

use super::*;

#[derive(Clone, Copy)]
pub(crate) struct BNode {
    pub(crate) min: Vec3,
    pub(crate) max: Vec3,
    /// Leaf: first triangle in `order`; inner: the right child (the left one follows the node).
    pub(crate) index: u32,
    /// Triangles in a leaf; 0 for inner nodes.
    pub(crate) count: u32,
}

pub(crate) struct Bvh {
    pub(crate) nodes: Vec<BNode>,
    pub(crate) order: Vec<u32>,
    pub(crate) tris: Vec<[Vec3; 3]>,
}

#[derive(Clone, Copy)]
pub(crate) struct Hit {
    pub(crate) t: f32,
    pub(crate) tri: u32,
    pub(crate) u: f32,
    pub(crate) v: f32,
}

impl Bvh {
    pub(crate) fn new(tris: Vec<[Vec3; 3]>) -> Bvh {
        let mut order: Vec<u32> = (0..tris.len() as u32).collect();
        let cent: Vec<Vec3> = tris.iter().map(|t| (t[0] + t[1] + t[2]) / 3.0).collect();
        let mut nodes = Vec::with_capacity(tris.len() * 2);
        if !tris.is_empty() {
            Self::build(&tris, &cent, &mut order, 0, tris.len(), &mut nodes);
        }
        Bvh { nodes, order, tris }
    }

    pub(crate) fn build(tris: &[[Vec3; 3]], cent: &[Vec3], order: &mut [u32], lo: usize, hi: usize, nodes: &mut Vec<BNode>) -> usize {
        let (mut mn, mut mx) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for &i in &order[lo..hi] {
            for p in tris[i as usize] {
                mn = mn.min(p);
                mx = mx.max(p);
            }
        }
        let me = nodes.len();
        nodes.push(BNode { min: mn, max: mx, index: lo as u32, count: (hi - lo) as u32 });
        if hi - lo <= 4 {
            return me;
        }
        let (mut cmn, mut cmx) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for &i in &order[lo..hi] {
            cmn = cmn.min(cent[i as usize]);
            cmx = cmx.max(cent[i as usize]);
        }
        let ext = cmx - cmn;
        let axis = if ext.x >= ext.y && ext.x >= ext.z { 0 } else if ext.y >= ext.z { 1 } else { 2 };
        let mid = (lo + hi) / 2;
        order[lo..hi].select_nth_unstable_by(mid - lo, |a, b| cent[*a as usize][axis].total_cmp(&cent[*b as usize][axis]));
        Self::build(tris, cent, order, lo, mid, nodes);
        let right = Self::build(tris, cent, order, mid, hi, nodes);
        nodes[me].index = right as u32;
        nodes[me].count = 0;
        me
    }

    pub(crate) fn slab(n: &BNode, o: Vec3, inv: Vec3, tmax: f32) -> bool {
        let t0 = (n.min - o) * inv;
        let t1 = (n.max - o) * inv;
        let near = t0.min(t1).max_element();
        let far = t0.max(t1).min_element();
        near <= far && far >= 0.0 && near <= tmax
    }

    pub(crate) fn tri_hit(t: &[Vec3; 3], o: Vec3, d: Vec3) -> Option<(f32, f32, f32)> {
        let e1 = t[1] - t[0];
        let e2 = t[2] - t[0];
        let p = d.cross(e2);
        let det = e1.dot(p);
        if det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        let s = o - t[0];
        let u = s.dot(p) * inv;
        if !(-1e-6..=1.0 + 1e-6).contains(&u) {
            return None;
        }
        let q = s.cross(e1);
        let v = d.dot(q) * inv;
        if v < -1e-6 || u + v > 1.0 + 1e-6 {
            return None;
        }
        Some((e2.dot(q) * inv, u, v))
    }

    /// Closest hit with `tmin <= t <= tmax` (both faces); `any` stops at the first.
    pub(crate) fn trace(&self, o: Vec3, d: Vec3, tmin: f32, tmax: f32, any: bool) -> Option<Hit> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = Vec3::ONE / d;
        let mut best: Option<Hit> = None;
        let mut limit = tmax;
        let mut stack = [0u32; 64];
        let mut sp = 1;
        while sp > 0 {
            sp -= 1;
            let ni = stack[sp];
            let n = &self.nodes[ni as usize];
            if !Self::slab(n, o, inv, limit) {
                continue;
            }
            if n.count > 0 {
                for k in 0..n.count {
                    let ti = self.order[(n.index + k) as usize];
                    if let Some((t, u, v)) = Self::tri_hit(&self.tris[ti as usize], o, d)
                        && t >= tmin
                        && t <= limit
                    {
                        best = Some(Hit { t, tri: ti, u, v });
                        limit = t;
                        if any {
                            return best;
                        }
                    }
                }
            } else if sp + 2 <= stack.len() {
                stack[sp] = n.index;
                stack[sp + 1] = ni + 1;
                sp += 2;
            }
        }
        best
    }
}
