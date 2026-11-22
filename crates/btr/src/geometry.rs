//! Shared grid geometry of the LOD crates: the grid constants and LOD levels (one definition,
//! re-exported here), cell and block arithmetic, the triangle-over-grid rasteriser and the
//! point-in-triangle height sampler.
//!
//! The rasteriser and the sampler take their tolerances as parameters and leave the tie rule
//! (first, last or highest triangle wins) to the caller, so every user keeps the numbers it had
//! with its own copy. Users: [`crate::fill`] and [`crate::compare`] (heights of a shipped mesh
//! at grid points), [`crate::mesh`] (shore statistics), `lodforge_objlod::hidden` (terrain
//! height under a point), `lodforge_objlod::grid` (cells and blocks).

pub use crate::input::{CELL_STEPS, CELL_UNITS, GRID, STEP_UNITS};
pub use crate::settings::{LEVELS, level_index_checked};

/// Cell of a world position (floor division, so negative coordinates land in the right cell).
pub fn cell_of(x: f32, y: f32) -> (i32, i32) {
    ((x / CELL_UNITS).floor() as i32, (y / CELL_UNITS).floor() as i32)
}

/// World position of a cell's south-west corner.
pub fn cell_origin(cx: i32, cy: i32) -> [f32; 2] {
    [cx as f32 * CELL_UNITS, cy as f32 * CELL_UNITS]
}

/// South-west cell of the level-`level` block (LOD quad) of the lattice starting at
/// `south_west` that holds `cell`: `sw + floor((c - sw) / level) * level` per axis.
pub fn block_origin(cell: (i32, i32), south_west: (i32, i32), level: i32) -> (i32, i32) {
    (
        south_west.0 + (cell.0 - south_west.0).div_euclid(level) * level,
        south_west.1 + (cell.1 - south_west.1).div_euclid(level) * level,
    )
}

/// Visits every integer grid point of the inclusive `window` (`(min x, min y)`, `(max x, max
/// y)`) that the triangle (a, b, c) covers in the plane, rows from the south, with the point's
/// barycentric weights of a, b and c. A point counts as covered when every weight is at least
/// `-eps` (so points on a shared edge belong to both triangles; the caller's `visit` decides
/// which one it keeps). A triangle whose doubled area is below `min_area` in magnitude covers
/// nothing (skirts are vertical).
pub fn rasterize_triangle(
    a: (f64, f64),
    b: (f64, f64),
    c: (f64, f64),
    window: ((i32, i32), (i32, i32)),
    eps: f64,
    min_area: f64,
    mut visit: impl FnMut(i32, i32, [f64; 3]),
) {
    let ((x0, y0), (x1, y1)) = window;
    let (xmin, ymin, xmax, ymax) = (x0 as f64, y0 as f64, x1 as f64, y1 as f64);
    let d = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
    if d.abs() < min_area {
        return;
    }
    let bx0 = a.0.min(b.0).min(c.0).max(xmin).ceil() as i32;
    let bx1 = a.0.max(b.0).max(c.0).min(xmax).floor() as i32;
    let by0 = a.1.min(b.1).min(c.1).max(ymin).ceil() as i32;
    let by1 = a.1.max(b.1).max(c.1).min(ymax).floor() as i32;
    for gy in by0..=by1 {
        for gx in bx0..=bx1 {
            let (px, py) = (gx as f64, gy as f64);
            let l0 = ((b.0 - px) * (c.1 - py) - (b.1 - py) * (c.0 - px)) / d;
            let l1 = ((c.0 - px) * (a.1 - py) - (c.1 - py) * (a.0 - px)) / d;
            let l2 = 1.0 - l0 - l1;
            if l0 >= -eps && l1 >= -eps && l2 >= -eps {
                visit(gx, gy, [l0, l1, l2]);
            }
        }
    }
}

/// Height of the triangle `t` (world x, y, z per corner) over the point (x, y): `None` when the
/// point is outside it by more than `tolerance` (in barycentric units) or the triangle has no
/// area in the plane (doubled area below `min_area`).
pub fn triangle_height_at(t: &[[f32; 3]; 3], x: f32, y: f32, tolerance: f32, min_area: f32) -> Option<f32> {
    let (ax, ay) = (t[0][0], t[0][1]);
    let (v0x, v0y) = (t[1][0] - ax, t[1][1] - ay);
    let (v1x, v1y) = (t[2][0] - ax, t[2][1] - ay);
    let (v2x, v2y) = (x - ax, y - ay);
    let den = v0x * v1y - v1x * v0y;
    if den.abs() < min_area {
        return None;
    }
    let u = (v2x * v1y - v1x * v2y) / den;
    let v = (v0x * v2y - v2x * v0y) / den;
    let eps = -tolerance;
    if u >= eps && v >= eps && u + v <= 1.0 - eps {
        Some(t[0][2] + u * (t[1][2] - t[0][2]) + v * (t[2][2] - t[0][2]))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_and_blocks() {
        assert_eq!(cell_of(22176.36, -45866.68), (5, -12));
        assert_eq!(cell_of(-0.5, 4096.0), (-1, 1));
        assert_eq!(cell_origin(-2, 3), [-8192.0, 12288.0]);
        assert_eq!(block_origin((5, -12), (-96, -96), 4), (4, -12));
        assert_eq!(block_origin((5, -12), (-96, -96), 16), (0, -16));
        assert_eq!(block_origin((-97, 0), (-96, -96), 4), (-100, 0));
        assert_eq!(level_index_checked(16), Some(2));
    }

    #[test]
    fn rasteriser_and_sampler() {
        // The triangle (0,0) (4,0) (0,4): the 15 grid points with x + y <= 4, edges included.
        let mut seen = Vec::new();
        rasterize_triangle((0.0, 0.0), (4.0, 0.0), (0.0, 4.0), ((-2, -2), (8, 8)), 1e-6, 1e-9, |x, y, w| {
            assert!((w[0] + w[1] + w[2] - 1.0).abs() < 1e-12);
            seen.push((x, y));
        });
        assert_eq!(seen.len(), 15);
        assert_eq!((seen[0], seen[5], seen[14]), ((0, 0), (0, 1), (0, 4)));
        // The window clips; a degenerate triangle covers nothing.
        let mut n = 0;
        rasterize_triangle((0.0, 0.0), (4.0, 0.0), (0.0, 4.0), ((1, 1), (8, 8)), 1e-6, 1e-9, |_, _, _| n += 1);
        assert_eq!(n, 6);
        rasterize_triangle((0.0, 0.0), (4.0, 0.0), (8.0, 0.0), ((0, 0), (8, 8)), 1e-6, 1e-9, |_, _, _| panic!());
        let t = [[0.0, 0.0, 10.0], [4.0, 0.0, 50.0], [0.0, 4.0, 10.0]];
        assert_eq!(triangle_height_at(&t, 2.0, 1.0, 1e-4, 1e-6), Some(30.0));
        assert_eq!(triangle_height_at(&t, 0.0, 4.0, 1e-4, 1e-6), Some(10.0));
        assert_eq!(triangle_height_at(&t, 3.0, 3.0, 1e-4, 1e-6), None);
        assert_eq!(triangle_height_at(&[t[0], t[1], [8.0, 0.0, 0.0]], 1.0, 0.0, 1e-4, 1e-6), None);
    }
}
