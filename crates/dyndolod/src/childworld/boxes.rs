//! Box and surface geometry of placed references: the placed transform, a base's OBND as a
//! placed box, and where a LOD surface crosses a vertical line.

use lodforge_esp::Placement;
use lodforge_objlod::transform::{Mat3, Xform};

use crate::bases::Base;

/// The placed transform of a reference (`T R S`, as the export's reference lines).
pub fn placed(p: &Placement) -> Xform {
    Xform::reference(p.position, p.rotation.map(f32::to_degrees), if p.has_scale && p.scale > 0.0 { p.scale } else { 1.0 })
}

/// The triangles of a loaded LOD model in model space (every part, as `mesh::import` bakes them).
pub fn mesh_triangles(m: &lodforge_objlod::mesh::LodMesh) -> Vec<[[f32; 3]; 3]> {
    m.parts.iter().flat_map(|p| p.triangles.iter().filter_map(|t| Some([*p.positions.get(usize::from(t[0]))?, *p.positions.get(usize::from(t[1]))?, *p.positions.get(usize::from(t[2]))?]))).collect()
}

/// The heights at which the surface of `triangles` (model space) placed by `xf` crosses the
/// vertical line through world (x, y): one per triangle whose XY projection holds the point.
pub fn surface_crossings(triangles: &[[[f32; 3]; 3]], xf: &Xform, x: f32, y: f32) -> Vec<f32> {
    let mut out = Vec::new();
    for t in triangles {
        let [a, b, c] = t.map(|v| xf.apply(v));
        let d = (b[1] - c[1]) * (a[0] - c[0]) + (c[0] - b[0]) * (a[1] - c[1]);
        if d.abs() < 1e-9 {
            continue;
        }
        let l0 = ((b[1] - c[1]) * (x - c[0]) + (c[0] - b[0]) * (y - c[1])) / d;
        let l1 = ((c[1] - a[1]) * (x - c[0]) + (a[0] - c[0]) * (y - c[1])) / d;
        let l2 = 1.0 - l0 - l1;
        const EPS: f32 = -1e-4;
        if l0 >= EPS && l1 >= EPS && l2 >= EPS {
            out.push(l0 * a[2] + l1 * b[2] + l2 * c[2]);
        }
    }
    out
}

/// A base's OBND placed by a reference: the world hull of the rotated box and the inverse
/// transform for tests in the box's own frame.
#[derive(Clone)]
pub(super) struct PlacedBox {
    pub(super) bounds: [f32; 6],
    pub(super) scale: f32,
    pub(super) world_min: [f32; 3],
    pub(super) world_max: [f32; 3],
    /// world -> local: `v = R^T (v' - t) / s`.
    pub(super) inv: Mat3,
    pub(super) t: [f32; 3],
}

impl PlacedBox {
    /// `None` for a base without OBND (nothing to measure).
    pub(super) fn new(p: &Placement, b: &Base) -> Option<PlacedBox> {
        if b.bounds.iter().all(|&v| v == 0) {
            return None;
        }
        let bounds = b.bounds.map(f32::from);
        let scale = if p.has_scale && p.scale > 0.0 { p.scale } else { 1.0 };
        let xf = placed(p);
        let (mut world_min, mut world_max) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for i in 0..8 {
            let c = xf.apply([bounds[if i & 1 == 0 { 0 } else { 3 }], bounds[if i & 2 == 0 { 1 } else { 4 }], bounds[if i & 4 == 0 { 2 } else { 5 }]]);
            for k in 0..3 {
                world_min[k] = world_min[k].min(c[k]);
                world_max[k] = world_max[k].max(c[k]);
            }
        }
        let r = xf.rotation_only().0;
        let inv = Mat3([[r[0][0], r[1][0], r[2][0]], [r[0][1], r[1][1], r[2][1]], [r[0][2], r[1][2], r[2][2]]]).scaled(1.0 / scale);
        Some(PlacedBox { bounds, scale, world_min, world_max, inv, t: p.position })
    }

    /// Largest scaled extent on any axis.
    pub(super) fn extent(&self) -> f32 {
        (0..3).map(|k| (self.bounds[k + 3] - self.bounds[k]) * self.scale).fold(0.0, f32::max)
    }

    /// Where the model stands: the middle of its world hull at its lowest point.
    pub(super) fn foot(&self) -> [f32; 3] {
        [(self.world_min[0] + self.world_max[0]) * 0.5, (self.world_min[1] + self.world_max[1]) * 0.5, self.world_min[2]]
    }

    /// Whether world point `w` lies inside the box widened by `margin` world units.
    pub(super) fn holds(&self, w: [f32; 3], margin: f32) -> bool {
        let l = self.inv.apply([w[0] - self.t[0], w[1] - self.t[1], w[2] - self.t[2]]);
        let m = margin / self.scale;
        (0..3).all(|k| l[k] >= self.bounds[k] - m && l[k] <= self.bounds[k + 3] + m)
    }

    /// The cells the world hull covers.
    pub(super) fn cells(&self) -> impl Iterator<Item = (i32, i32)> {
        let c = |v: f32| (v / 4096.0).floor() as i32;
        let (x0, x1, y0, y1) = (c(self.world_min[0]), c(self.world_max[0]), c(self.world_min[1]), c(self.world_max[1]));
        (x0..=x1).flat_map(move |x| (y0..=y1).map(move |y| (x, y)))
    }
}
