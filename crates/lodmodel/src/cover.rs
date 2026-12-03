// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! Cover check: where the whole model shows a surface from its front in the source and the back
//! of one in the result, in the silhouette frames ([`Frames`]).
//!
//! The silhouette and shading checks look at one group at a time, so neither sees what a group
//! does for its neighbours: a ship's hull is planked in panels that do not touch, and the ribs (a
//! part of their own) lie over the seams. Ribs narrowed by the collapse lose little of their own
//! outline, but the seams open and the hull shows the water through them, since the engine does
//! not draw back faces. Here the model is rasterized whole with the facing of the nearest surface
//! per texel, from both sides of each view; a texel that showed a front face in the source and
//! shows a back face in the result counts against the group whose triangle was nearest in the
//! source, the one that covered it.

use super::{Frame, Frames, cross3, dot3};

const EMPTY: u8 = 0;
const FRONT: u8 = 1;
const BACK: u8 = 2;

/// One view side: per texel what the nearest surface shows and which group it belongs to.
pub(crate) struct FacingSide {
    state: Vec<u8>,
    owner: Vec<u32>,
    w: usize,
    texel: f32,
}

impl FacingSide {
    /// Per texel, whether it and everything within `reach` units of it (city-block distance)
    /// shows a front face. A collapse moves an outline by up to its error limit, and on an open
    /// shell (a roof without an underside) the back of the far side shows where the near side's
    /// outline drew in: that band along the edge of the front faces is the silhouette check's
    /// business, a hole is inside them.
    fn inside(&self, reach: f32) -> Vec<bool> {
        let (w, h) = (self.w, self.state.len() / self.w.max(1));
        let far = (w + h) as u32;
        let mut d: Vec<u32> = self.state.iter().map(|&s| if s == FRONT { far } else { 0 }).collect();
        for j in 0..h {
            for i in 0..w {
                let k = j * w + i;
                let left = if i > 0 { d[k - 1] } else { 0 };
                let up = if j > 0 { d[k - w] } else { 0 };
                d[k] = d[k].min(left + 1).min(up + 1);
            }
        }
        for j in (0..h).rev() {
            for i in (0..w).rev() {
                let k = j * w + i;
                let right = if i + 1 < w { d[k + 1] } else { 0 };
                let down = if j + 1 < h { d[k + w] } else { 0 };
                d[k] = d[k].min(right + 1).min(down + 1);
            }
        }
        let need = (reach / self.texel).ceil().max(2.0) as u32;
        d.iter().map(|&v| v > need).collect()
    }
}

impl Frames {
    /// Two [`FacingSide`]s per view (seen along `right` x `up`, and against it). `groups` are
    /// index lists; a triangle's owner is its list's position.
    pub(crate) fn facing(&self, positions: &[[f32; 3]], groups: &[&[u32]]) -> Vec<FacingSide> {
        self.views.iter().flat_map(|f| f.facing(positions, groups)).collect()
    }
}

impl Frame {
    /// Interiors at texel centres only: an edge has no facing. Surfaces within half a texel of the
    /// nearest count as the same surface, and a front face among them wins (a two-sided sheet
    /// modelled as two coincident triangles shows its front from either side).
    fn facing(&self, positions: &[[f32; 3]], groups: &[&[u32]]) -> [FacingSide; 2] {
        let toward = cross3(self.right, self.up);
        let n = self.w * self.h;
        let tie = self.texel * 0.5;
        let mut depth = [vec![f32::MAX; n], vec![f32::MAX; n]];
        let mut sides = [FacingSide { state: vec![EMPTY; n], owner: vec![0; n], w: self.w, texel: self.texel }, FacingSide { state: vec![EMPTY; n], owner: vec![0; n], w: self.w, texel: self.texel }];
        let proj = |p: [f32; 3]| [(dot3(p, self.right) - self.x0) / self.texel, (dot3(p, self.up) - self.z0) / self.texel, dot3(p, toward)];
        for (owner, indices) in groups.iter().enumerate() {
            for t in indices.chunks_exact(3) {
                let w = [positions[t[0] as usize], positions[t[1] as usize], positions[t[2] as usize]];
                let normal = cross3([w[1][0] - w[0][0], w[1][1] - w[0][1], w[1][2] - w[0][2]], [w[2][0] - w[0][0], w[2][1] - w[0][1], w[2][2] - w[0][2]]);
                let along = dot3(normal, toward);
                let [a, b, c] = [proj(w[0]), proj(w[1]), proj(w[2])];
                let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                let i0 = a[0].min(b[0]).min(c[0]).floor().max(0.0) as usize;
                let i1 = a[0].max(b[0]).max(c[0]).ceil().min(self.w as f32) as usize;
                let j0 = a[1].min(b[1]).min(c[1]).floor().max(0.0) as usize;
                let j1 = a[1].max(b[1]).max(c[1]).ceil().min(self.h as f32) as usize;
                if i0 >= i1 || j0 >= j1 || area.abs() < 1e-12 || along == 0.0 {
                    continue;
                }
                let inv = 1.0 / area;
                for j in j0..j1 {
                    let py = j as f32 + 0.5;
                    for i in i0..i1 {
                        let px = i as f32 + 0.5;
                        let wc = ((b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0])) * inv;
                        let wa = ((c[0] - b[0]) * (py - b[1]) - (c[1] - b[1]) * (px - b[0])) * inv;
                        let wb = ((a[0] - c[0]) * (py - c[1]) - (a[1] - c[1]) * (px - c[0])) * inv;
                        if wa < 0.0 || wb < 0.0 || wc < 0.0 {
                            continue;
                        }
                        let d = a[2] * wa + b[2] * wb + c[2] * wc;
                        let k = j * self.w + i;
                        // Side 0 looks along `toward` (nearest = smallest depth) and sees the
                        // front of a triangle whose normal points against it; side 1 is the mirror.
                        for (s, (dist, front)) in [(d, along < 0.0), (-d, along > 0.0)].into_iter().enumerate() {
                            let state = if front { FRONT } else { BACK };
                            if dist < depth[s][k] - tie {
                                depth[s][k] = dist;
                                sides[s].state[k] = state;
                                sides[s].owner[k] = owner as u32;
                            } else if dist <= depth[s][k] + tie && front && sides[s].state[k] != FRONT {
                                depth[s][k] = depth[s][k].min(dist);
                                sides[s].state[k] = FRONT;
                                sides[s].owner[k] = owner as u32;
                            }
                        }
                    }
                }
            }
        }
        sides
    }
}

/// The texels of each source view side that count ([`FacingSide::inside`]).
pub(crate) fn inside(source: &[FacingSide], reach: f32) -> Vec<Vec<bool>> {
    source.iter().map(|s| s.inside(reach)).collect()
}

/// Per source group: the texels it showed from the front (`inside` ones only) that show a back
/// face in the result, in the view side where that is most, and the texels it showed there.
pub(crate) fn see_through(source: &[FacingSide], inside: &[Vec<bool>], result: &[FacingSide], groups: usize) -> Vec<(u32, u32)> {
    let mut worst = vec![(0u32, 0u32); groups];
    for ((s, inside), r) in source.iter().zip(inside).zip(result) {
        let mut here = vec![(0u32, 0u32); groups];
        for k in 0..s.state.len() {
            if inside[k] {
                let g = &mut here[s.owner[k] as usize];
                g.1 += 1;
                g.0 += u32::from(r.state[k] == BACK);
            }
        }
        for (w, h) in worst.iter_mut().zip(here) {
            if h.0 > w.0 {
                *w = h;
            }
        }
    }
    worst
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quad in the plane y = `y` over x0..x1, z 0..100, facing -y (`front`) or +y.
    fn wall(pos: &mut Vec<[f32; 3]>, x0: f32, x1: f32, y: f32, front: bool) -> Vec<u32> {
        let b = pos.len() as u32;
        pos.extend([[x0, y, 0.0], [x1, y, 0.0], [x1, y, 100.0], [x0, y, 100.0]]);
        if front { vec![b, b + 1, b + 2, b, b + 2, b + 3] } else { vec![b, b + 2, b + 1, b, b + 3, b + 2] }
    }

    /// Two hull panels with a seam between them, a rib over the seam and the inside of the far
    /// hull behind: the rib narrowed to less than the seam counts against the rib, by about the
    /// seam's open texels; the same result with the rib whole counts nothing, and neither does a
    /// panel whose outer edge drew in by less than the reach.
    #[test]
    fn open_seam_counts_against_its_cover() {
        let mut pos = Vec::new();
        let panels = [wall(&mut pos, 0.0, 95.0, 0.0, true), wall(&mut pos, 105.0, 200.0, 0.0, true)].concat();
        let rib = wall(&mut pos, 90.0, 110.0, -2.0, true);
        let far = wall(&mut pos, -50.0, 250.0, 60.0, false);
        let thin_rib = wall(&mut pos, 99.0, 101.0, -2.0, true);
        let short_panels = [wall(&mut pos, 6.0, 95.0, 0.0, true), wall(&mut pos, 105.0, 200.0, 0.0, true)].concat();
        let all: Vec<u32> = [&panels[..], &rib, &far].concat();
        let frames = Frames::new(&pos, &all, 1.0);
        let source = frames.facing(&pos, &[&panels, &rib, &far]);
        let inside = inside(&source, 8.0);
        let same = see_through(&source, &inside, &frames.facing(&pos, &[&panels, &rib, &far]), 3);
        assert_eq!(same.iter().map(|g| g.0).sum::<u32>(), 0, "{same:?}");
        let open = see_through(&source, &inside, &frames.facing(&pos, &[&panels, &thin_rib, &far]), 3);
        // The seam is 10 wide and 100 high, the thin rib covers 2 of it, and the 8 units along the
        // top and bottom edges do not count.
        assert!(open[0].0 == 0 && open[2].0 == 0 && (600..=800).contains(&open[1].0), "{open:?}");
        let drawn_in = see_through(&source, &inside, &frames.facing(&pos, &[&short_panels, &rib, &far]), 3);
        assert_eq!(drawn_in.iter().map(|g| g.0).sum::<u32>(), 0, "{drawn_in:?}");
    }
}
