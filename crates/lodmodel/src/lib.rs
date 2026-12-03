// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! LOD models generated from full models: LODForge's own replacement for the hand-made LOD meshes
//! of DynDOLOD Resources (docs/re/own-lod-resources.md). Nothing here reads or derives from those
//! assets; the only input is the full model the load order uses.
//!
//! A level is made in four steps:
//! 1. **Collect.** Every visible, non-skinned BSTriShape (or LE NiTriShape) under the root, with
//!    its node transforms applied, so the result has one flat level of shapes. The root's own
//!    transform is left out: the engine replaces a loaded model's root transform with the
//!    reference's placement, so a model whose root carries one (a Blender export with its
//!    origin moved, every shape translated back) draws without it. Skipped: hidden
//!    nodes, editor markers, all but the first child of switch nodes, effect-shader shapes (water,
//!    mist, fire: those belong to dynamic LOD), decals, alpha-blended (not alpha-tested) shapes,
//!    shapes without a lighting shader.
//! 2. **Merge.** Shapes with the same shader, textures and alpha property become one mesh.
//! 3. **Simplify.** All merged meshes together through meshoptimizer's attribute-aware edge
//!    collapse (positions, normals, UVs), with an absolute error limit per level and connected
//!    parts smaller than twice that limit removed first (smallest first, never more than a fifth
//!    of the model's area: a deck's planks are each small and together the deck); a second,
//!    triangle-count pass caps levels that stay too dense.
//!    Each part keeps the vertices nearest its bounding box corners locked (thin axes folded):
//!    a closed thin box (plank, beam, rope segment) collapses flat and then away at almost no
//!    quadric error, so without them bridge decks, walkways and scaffolds shrank to a fragment
//!    at the far levels. Locks pin vertices, not the extent (neighbours may still collapse into
//!    a locked corner until no triangle is left there), so a level whose result falls short of
//!    the box by more than the error limit on any side is redone with a doubled triangle goal
//!    until it holds.
//!    The quadric error does not see area: with an error limit above a wheel's rim radius the
//!    ring folds into the axle and the wagon floats, and with one above the spacing of a gate's
//!    bars they merge into triangles that fill the open lattice. So each result's silhouette is
//!    compared with the source's from five directions ([`coverage`]: the covered share of each
//!    block of a quarter of the error limit, so a lattice's gaps filled in count as coverage
//!    added, while a surface shifted within the block does not), for each connected part that
//!    is a visible share of the model on its own (a wheel is a small share of a wagon's outline
//!    but all of its own) and for the rest together: where a result covers more than `fill_tol`
//!    extra or loses more than `loss_tol` of the source, that group is redone with the error
//!    limit halved, down to `min_error`.
//!    Collapses keep a subset of the original vertices, so UVs, normals, tangents and vertex
//!    colours are the source's values; UV seams and material borders stay where they were.
//! 4. **Write.** One BSTriShape per material with the source's shader and texture set (UVs are
//!    unchanged, so the object LOD atlas and tiling rules treat it like the full model), under a
//!    BSFadeNode root with identity transforms.
//!
//! An animated object can be generated in a chosen state: a [`Pose`] (the end of a controller
//! sequence, [`open_pose`] for a door's `Open`) replaces the transforms of the nodes it controls
//! while collecting, so a gate a reference flags open by default gets an open LOD model.

mod collect;
mod cover;
mod fit;
mod parts;
mod shade;
mod silhouette;
mod simplify;
mod write;

pub use collect::{MAX_SANE_UV, repair_uvs};

use collect::*;
use cover::*;
use fit::*;
use parts::*;
use silhouette::*;
use simplify::*;
use write::*;

use std::collections::{BTreeMap, HashMap};

use lodforge_nif::anim::{EndPose, Sequence};
use lodforge_nif::{AvObject, Block, LightingShader, Nif, Node, ObjectNet, Transform, TriShape, VertexDesc, Xf};

/// How far one level may simplify.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LevelParams {
    /// Largest geometric error in game units (world-space, unscaled model).
    pub max_error: f32,
    /// Triangle cap as a share of the source (applied after the error pass).
    pub max_ratio: f32,
    /// Never go below this many triangles through the ratio cap.
    pub min_triangles: usize,
    /// Weight of normals relative to positions (positions are normalised to the model's extent).
    pub normal_weight: f32,
    /// Weight of UVs.
    pub uv_weight: f32,
    /// Allow collapses across UV / normal seams and material borders (smears texture
    /// coordinates along the seam; fine at a distance).
    pub permissive: bool,
    /// Silhouette tolerance ([`coverage`]): the share of the source's silhouette (the model's,
    /// or any connected part's) the result may add (`fill_tol`, bars merged into a wall) or lose
    /// (`loss_tol`, wheels gone) from any of the five directions before the level is redone with
    /// a smaller error limit; 1 or more turns the check off.
    pub fill_tol: f32,
    pub loss_tol: f32,
    /// The error limit is halved down to this when the silhouette check fails.
    pub min_error: f32,
    /// Push the simplified surface back out to the source ([`fit_outward`]): edge collapse keeps
    /// a subset of the source vertices, so convex parts (peaks, ridges, corners) lose volume.
    pub fit_outward: bool,
    /// Shading tolerance ([`shade`]): how far the lit surface of the result (the model's, or any
    /// connected part's) may differ from the source's, as the mean difference of the visible
    /// normals per screen-pixel-sized block from any of the five directions and either side,
    /// before the level is redone with a smaller error limit. Not finite turns the check off.
    pub shade_tol: f32,
    /// The triangle cap (`max_ratio`) gives way to the silhouette and shading checks: the cap
    /// pass has no error limit, so a capped result that fails a check is redone with the cap
    /// doubled (up to what the error pass left) before the error limit is lowered. Without it
    /// the cap wins and a failing capped result stays.
    pub checked_cap: bool,
    /// Shapes with a glow shader or glow map (window panes that light up at night) are kept:
    /// they are not removed as small parts, have no triangle cap and simplify only within
    /// `min_error`. Each pane is a part of its own and far below the size limit, so without
    /// this a house loses every lit window.
    pub keep_glow: bool,
    /// Cover tolerance ([`cover`]): the share of the texels a group showed from its front that
    /// may show the back of a surface in the result (a seam it covered now open) before the group
    /// is redone with a smaller error limit; 1 or more turns the check off.
    pub cover_tol: f32,
}

/// Defaults for model levels 0, 1, 2 (object LOD 4, 8, 16). LOD4 starts around 5 cells away
/// (fBlockLevel0Distance), where one pixel at 1080p covers roughly 10..20 units; each further
/// level doubles the distance. The runtime shows LOD4 from the edge of the loaded cells, about
/// half that distance, so its silhouette tolerances are the tightest.
/// Level 2 has no shading check: rock has noisy normals, so the check drove mountains to their
/// smallest error limit (`mountainpeak01.nif` 391 -> 3,150 triangles) for detail that does not
/// show at that distance.
pub const LEVELS: [LevelParams; 3] = [
    LevelParams { max_error: 32.0, max_ratio: 0.3, min_triangles: 12, normal_weight: 0.5, uv_weight: 0.05, permissive: true, fill_tol: 0.2, loss_tol: 0.03, min_error: 4.0, fit_outward: true, shade_tol: 0.15, checked_cap: true, keep_glow: true, cover_tol: 0.002 },
    LevelParams { max_error: 56.0, max_ratio: 0.15, min_triangles: 8, normal_weight: 0.25, uv_weight: 0.02, permissive: true, fill_tol: 0.25, loss_tol: 0.06, min_error: 8.0, fit_outward: true, shade_tol: 0.15, checked_cap: true, keep_glow: true, cover_tol: 0.002 },
    LevelParams { max_error: 140.0, max_ratio: 0.08, min_triangles: 4, normal_weight: 0.1, uv_weight: 0.01, permissive: true, fill_tol: 0.4, loss_tol: 0.10, min_error: 20.0, fit_outward: true, shade_tol: f32::INFINITY, checked_cap: true, keep_glow: true, cover_tol: 0.004 },
];

/// Bumped whenever generation changes the output for the same input (cache key). 2: broken
/// source UVs repaired ([`repair_uvs`]). 3: parts keep their extent ([`extent_locks`]). 4: a
/// level that lost an end is redone with a larger goal ([`extent_lost`]). 5: the root node's own
/// transform is ignored, as the engine does ([`collect`]). 6: the silhouette check ([`coverage`])
/// lowers the error limit where the result fills or loses too much. 7: the simplified surface is
/// pushed back out to the source ([`fit_outward`]), and the silhouette loss tolerances are 0.03 /
/// 0.06 / 0.10 instead of 0.2 / 0.25 / 0.4. 8: the silhouette check keeps halving the error
/// limit when a pass repeats the last one (the goal stopped it below the limit), instead of
/// giving up with the silhouette still failing. 9: the triangle cap gives way to the checks
/// (`checked_cap`), the shading check ([`shade`], tolerance 0.15 at levels 0 and 1) and glow shapes kept
/// (`keep_glow`). 10: the root is written as the BSFadeNode it was meant to be, a mesh beyond
/// 65,535 vertices or triangles goes on in a further shape instead of losing triangles, equal
/// largest parts are told apart by id, and triangles with a non-finite vertex are left out.
/// 11: refraction shapes (heat haze, distortion) are left out. 12: the cover check ([`cover`]).
pub const GENERATOR_VERSION: u32 = 12;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Stats {
    pub source_triangles: usize,
    pub triangles: usize,
    pub source_shapes: usize,
    pub shapes: usize,
    /// Shapes left out (skinned, effect, decal, blended, hidden, no shader).
    pub skipped_shapes: usize,
    /// Geometric error of the error pass (game units).
    pub error: f32,
    /// Error limit the level ended with (the level's, or less after silhouette retries).
    pub error_limit: f32,
    /// Silhouette of the result against the source's ([`coverage`]): the largest share added and
    /// the largest share lost over the five directions.
    pub fill: f32,
    pub loss: f32,
    /// Shading of the result against the source's ([`shade`]); 0 when the check is off.
    pub shade: f32,
}

/// Why a model produced nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skip {
    Parse(String),
    /// No shape survived collection.
    NoGeometry,
}

/// Node transforms of an animation state, by node (or shape) name: what a controller sequence
/// leaves each controlled node with when it ends. A component the sequence does not animate keeps
/// the node's own value.
#[derive(Debug, Clone, Default)]
pub struct Pose {
    nodes: HashMap<String, EndPose>,
}

impl Pose {
    pub fn from_sequence(s: &Sequence) -> Pose {
        Pose::from_channels(s.channels.iter().cloned())
    }

    pub fn from_channels(channels: impl IntoIterator<Item = EndPose>) -> Pose {
        Pose { nodes: channels.into_iter().map(|c| (c.node.to_ascii_lowercase(), c)).collect() }
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn get(&self, name: Option<&str>) -> Option<&EndPose> {
        self.nodes.get(&name?.to_ascii_lowercase())
    }
}

/// The state a door, gate or container is in once its `Open` sequence has played to the end: the
/// pose of a reference flagged open by default. None for a model without an `Open` sequence that
/// moves anything.
pub fn open_pose(nif: &Nif) -> Option<Pose> {
    let seqs = lodforge_nif::anim::sequences(nif);
    let s = seqs.iter().find(|s| s.name.eq_ignore_ascii_case("open"))?;
    let p = Pose::from_sequence(s);
    (!p.is_empty()).then_some(p)
}

/// A node's or shape's local transform in the pose (its own one when the pose does not name it).
fn posed(t: &Transform, name: Option<&str>, pose: Option<&Pose>) -> Transform {
    let Some(e) = pose.and_then(|p| p.get(name)) else { return t.clone() };
    Transform { translation: e.translation.unwrap_or(t.translation), rotation: e.rotation.unwrap_or(t.rotation), scale: e.scale.unwrap_or(t.scale) }
}

/// Builds a LOD model from a full model's bytes.
/// [generate], but every output shape keeps the name of the first source shape merged into it
/// (so per-reference side files keyed by shape name, such as DynDOLOD's AltTextures, apply to
/// the generated model as to its source).
pub fn generate_keep_names(source: &[u8], p: &LevelParams, name: &str) -> Result<(Vec<u8>, Stats), Skip> {
    let nif = lodforge_nif::parse(source).map_err(|e| Skip::Parse(e.to_string()))?;
    let (nif, st) = generate_impl(&nif, p, name, true, None)?;
    let bytes = nif.to_bytes().map_err(|e| Skip::Parse(e.to_string()))?;
    Ok((bytes, st))
}

pub fn generate(full: &[u8], p: &LevelParams, name: &str) -> Result<(Vec<u8>, Stats), Skip> {
    let nif = lodforge_nif::parse(full).map_err(|e| Skip::Parse(e.to_string()))?;
    let (nif, st) = generate_nif(&nif, p, name)?;
    let bytes = nif.to_bytes().map_err(|e| Skip::Parse(e.to_string()))?;
    Ok((bytes, st))
}

pub fn generate_nif(nif: &Nif, p: &LevelParams, name: &str) -> Result<(Nif, Stats), Skip> {
    generate_impl(nif, p, name, false, None)
}

/// [`generate_nif`] with the model in `pose` (its nodes' own transforms where the pose is None).
pub fn generate_nif_posed(nif: &Nif, p: &LevelParams, name: &str, pose: Option<&Pose>) -> Result<(Nif, Stats), Skip> {
    generate_impl(nif, p, name, false, pose)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Broken source UVs (infinite, NaN, 56,352) take their triangle neighbours' mean; good ones
    /// are kept, an isolated broken one becomes 0, 0.
    #[test]
    fn broken_uvs_are_repaired() {
        let mut uvs = [[0.0, 0.0], [1.0, 0.0], [f32::INFINITY, 0.5], [0.0, 56352.0], [f32::NAN, 1.0], [3.0, 2.0]];
        let tris = [[0, 1, 2], [1, 2, 3], [0, 1, 5]];
        assert_eq!(repair_uvs(&mut uvs, &tris), 3);
        // 2 shares triangles with 0 and 1 (valid) and 3 (broken): mean of 0, 1, 1 -> (2/3, 0).
        assert!((uvs[2][0] - 2.0 / 3.0).abs() < 1e-6 && uvs[2][1] == 0.0, "{:?}", uvs[2]);
        // 3 only touches 1 and 2; 2 was broken when the means were taken.
        assert_eq!(uvs[3], [1.0, 0.0]);
        assert_eq!(uvs[4], [0.0, 0.0]);
        assert_eq!(uvs[5], [3.0, 2.0]);
        assert!(uvs.iter().all(|uv| uv[0].is_finite() && uv[1].is_finite()));
        assert_eq!(repair_uvs(&mut uvs, &tris), 0);
    }

    /// A subdivided flat grid with one shader collapses to a few triangles and round-trips.
    #[test]
    fn grid_simplifies() {
        let n = 20usize;
        let mut s = TriShape::default();
        for y in 0..=n {
            for x in 0..=n {
                s.positions.push([x as f32 * 10.0, y as f32 * 10.0, 0.0]);
                s.uvs.push([x as f32 / n as f32, y as f32 / n as f32]);
                s.normals.push([0.0, 0.0, 1.0]);
            }
        }
        let w = (n + 1) as u16;
        for y in 0..n {
            for x in 0..n {
                let i = (y * (n + 1) + x) as u16;
                s.triangles.push([i, i + 1, i + w]);
                s.triangles.push([i + 1, i + w + 1, i + w]);
            }
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        let (out, st) = generate_nif(&nif, &LEVELS[0], "t").unwrap();
        assert_eq!(st.source_triangles, 800);
        assert!(st.triangles <= 96 && st.triangles >= 2, "{st:?}");
        let bytes = out.to_bytes().unwrap();
        let back = lodforge_nif::parse(&bytes).unwrap();
        let tris: usize = back.blocks.iter().map(|b| if let Block::TriShape(s) = b { s.triangles.len() } else { 0 }).sum();
        assert_eq!(tris, st.triangles);
    }

    /// Extent of every shape's vertices of a generated model: (min, max).
    fn extent(nif: &Nif) -> ([f32; 3], [f32; 3]) {
        let mut lo = [f32::MAX; 3];
        let mut hi = [f32::MIN; 3];
        for b in &nif.blocks {
            if let Block::TriShape(s) = b {
                for p in &s.positions {
                    for k in 0..3 {
                        lo[k] = lo[k].min(p[k]);
                        hi[k] = hi[k].max(p[k]);
                    }
                }
            }
        }
        (lo, hi)
    }

    /// A bumpy sphere (a boulder): the simplified surface cuts inside the bumps; the outward fit
    /// pushes it back, so the share of the source outside the result drops.
    #[test]
    fn outward_fit_keeps_volume() {
        let mut s = TriShape::default();
        let (segs, rings, r) = (48u16, 24u16, 300.0f32);
        for j in 0..=rings {
            let t = f32::from(j) / f32::from(rings) * std::f32::consts::PI;
            for i in 0..=segs {
                let a = f32::from(i) / f32::from(segs) * std::f32::consts::TAU;
                // Ridges: radius varies with both angles.
                let rr = r + 40.0 * ((a * 7.0).sin() * (t * 5.0).sin()).abs();
                let n = [t.sin() * a.cos(), t.sin() * a.sin(), t.cos()];
                s.positions.push(n.map(|x| x * rr));
                s.normals.push(n);
                s.uvs.push([f32::from(i) / f32::from(segs), f32::from(j) / f32::from(rings)]);
            }
        }
        let w = segs + 1;
        for j in 0..rings {
            for i in 0..segs {
                let p = j * w + i;
                s.triangles.push([p, p + w, p + 1]);
                s.triangles.push([p + 1, p + w, p + w + 1]);
            }
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let src = s.clone();
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        // Mean distance of source vertices outside the result (nearest triangle, signed).
        let outside = |out: &Nif| -> f32 {
            let t = out.blocks.iter().find_map(|b| if let Block::TriShape(t) = b { Some(t.clone()) } else { None }).unwrap();
            let mut sum = 0.0;
            for p in &src.positions {
                let mut best = (f32::MAX, 0.0f32);
                for tri in &t.triangles {
                    let q = tri.map(|i| t.positions[i as usize]);
                    let (cp, _) = closest_on_triangle(*p, q[0], q[1], q[2]);
                    let d = [p[0] - cp[0], p[1] - cp[1], p[2] - cp[2]];
                    let dist = dot3(d, d).sqrt();
                    if dist < best.0 {
                        let e1 = [q[1][0] - q[0][0], q[1][1] - q[0][1], q[1][2] - q[0][2]];
                        let e2 = [q[2][0] - q[0][0], q[2][1] - q[0][1], q[2][2] - q[0][2]];
                        let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                        best = (dist, if dot3(d, n) > 0.0 { dist } else { 0.0 });
                    }
                }
                sum += best.1;
            }
            sum / src.positions.len() as f32
        };
        // Without the cover check: it lowers the error limit of both to where little is cut off.
        let fit = LevelParams { cover_tol: 1.0, ..LEVELS[0] };
        let no_fit = LevelParams { fit_outward: false, ..fit };
        let (a, _) = generate_nif(&nif, &no_fit, "t").unwrap();
        let (b, st) = generate_nif(&nif, &fit, "t").unwrap();
        let (oa, ob) = (outside(&a), outside(&b));
        assert!(ob < 0.6 * oa, "outside without fit {oa:.2}, with fit {ob:.2} ({st:?})");
    }

    /// A deck of thin closed planks (a stockade bridge, a walkway) keeps its length at every
    /// level instead of collapsing from the ends into a fragment.
    #[test]
    fn plank_deck_keeps_its_extent() {
        let mut s = TriShape::default();
        let plank = |s: &mut TriShape, x0: f32, x1: f32, y0: f32, y1: f32, z0: f32, z1: f32| {
            let base = s.positions.len() as u16;
            for z in [z0, z1] {
                for (x, y) in [(x0, y0), (x1, y0), (x1, y1), (x0, y1)] {
                    s.positions.push([x, y, z]);
                    s.uvs.push([(x - x0) / (x1 - x0), (y - y0) / (y1 - y0)]);
                    s.normals.push([0.0, 0.0, if z == z1 { 1.0 } else { -1.0 }]);
                }
            }
            // top, bottom, four sides
            let quads: [[u16; 4]; 6] = [[4, 5, 6, 7], [0, 3, 2, 1], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]];
            for q in quads {
                s.triangles.push([base + q[0], base + q[1], base + q[2]]);
                s.triangles.push([base + q[0], base + q[2], base + q[3]]);
            }
        };
        // 20 planks across a 1200-unit span, 56 wide, 4 thick: the stockade bridge deck's shape.
        for i in 0..20 {
            let x0 = -600.0 + 60.0 * i as f32;
            plank(&mut s, x0, x0 + 56.0, -120.0, 120.0, -2.0, 2.0);
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        for (k, p) in LEVELS.iter().enumerate() {
            let (out, st) = generate_nif(&nif, p, "t").unwrap();
            let (lo, hi) = extent(&out);
            // The deck spans 1196 x 240; a level may lose at most its error limit at each end.
            let e = 2.0 * p.max_error;
            assert!(hi[0] - lo[0] >= 1196.0 - e && hi[1] - lo[1] >= 240.0 - e, "level {k}: extent {lo:?}..{hi:?} {st:?}");
            assert!(st.triangles <= 240, "level {k}: {st:?}");
        }
    }

    /// A model whose root is translated and whose shape translates back (a Blender export with
    /// its origin moved: Northern Roads' Whiterun bridge) keeps the shape's own translation only,
    /// as the engine does; the root's is the reference's placement there.
    #[test]
    fn root_transform_is_ignored() {
        let mut s = TriShape::default();
        for z in [-2.0f32, 2.0] {
            for (x, y) in [(-50.0f32, -20.0f32), (50.0, -20.0), (50.0, 20.0), (-50.0, 20.0)] {
                s.positions.push([x, y, z]);
                s.uvs.push([(x + 50.0) / 100.0, (y + 20.0) / 40.0]);
                s.normals.push([0.0, 0.0, if z > 0.0 { 1.0 } else { -1.0 }]);
            }
        }
        let quads: [[u16; 4]; 6] = [[4, 5, 6, 7], [0, 3, 2, 1], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]];
        for q in quads {
            s.triangles.push([q[0], q[1], q[2]]);
            s.triangles.push([q[0], q[2], q[3]]);
        }
        s.av.transform.translation = [0.0, 759.6, 0.0];
        let mut root = Node::default();
        root.av.transform.translation = [0.0, -759.6, 0.0];
        let mut nif = Nif::new();
        nif.add_block(Block::Node(root));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        let (out, st) = generate_nif(&nif, &LEVELS[0], "t").unwrap();
        let (lo, hi) = extent(&out);
        assert!(lo[1] > 700.0 && hi[1] < 820.0 && lo[0] < -40.0 && hi[0] > 40.0, "extent {lo:?}..{hi:?} {st:?}");
    }

    /// A wheel (a ring of thin segments on an axle box) keeps its ring at level 0 and 1 instead of
    /// folding into the axle: the loss check lowers the error limit below the rim radius.
    #[test]
    fn wheel_keeps_its_ring() {
        let mut s = TriShape::default();
        // Rim: 24 segments of a torus-like ring, radius 60, tube 4, in the XZ plane at y = 0.
        let (segs, sides, r, tube) = (24u16, 6u16, 60.0f32, 4.0f32);
        for i in 0..segs {
            let a = f32::from(i) / f32::from(segs) * std::f32::consts::TAU;
            for j in 0..sides {
                let b = f32::from(j) / f32::from(sides) * std::f32::consts::TAU;
                let rr = r + tube * b.cos();
                s.positions.push([rr * a.cos(), tube * b.sin(), rr * a.sin()]);
                s.uvs.push([f32::from(i) / f32::from(segs), f32::from(j) / f32::from(sides)]);
                s.normals.push(normalize([b.cos() * a.cos(), b.sin(), b.cos() * a.sin()]));
            }
        }
        for i in 0..segs {
            let n = (i + 1) % segs;
            for j in 0..sides {
                let m = (j + 1) % sides;
                let (p0, p1, p2, p3) = (i * sides + j, n * sides + j, n * sides + m, i * sides + m);
                s.triangles.push([p0, p1, p2]);
                s.triangles.push([p0, p2, p3]);
            }
        }
        // Axle box joined to the rim's inner side (a long bar the ring sits on).
        let base = s.positions.len() as u16;
        for z in [-6.0f32, 6.0] {
            for (x, y) in [(-70.0f32, -3.0f32), (70.0, -3.0), (70.0, 3.0), (-70.0, 3.0)] {
                s.positions.push([x, y, z]);
                s.uvs.push([(x + 70.0) / 140.0, (y + 3.0) / 6.0]);
                s.normals.push([0.0, 0.0, if z > 0.0 { 1.0 } else { -1.0 }]);
            }
        }
        let quads: [[u16; 4]; 6] = [[4, 5, 6, 7], [0, 3, 2, 1], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]];
        for q in quads {
            s.triangles.push([base + q[0], base + q[1], base + q[2]]);
            s.triangles.push([base + q[0], base + q[2], base + q[3]]);
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        for (k, p) in LEVELS.iter().take(2).enumerate() {
            let (out, st) = generate_nif(&nif, p, "t").unwrap();
            let (lo, hi) = extent(&out);
            // The ring's top and bottom (z = +-64) survive and the silhouette stays within tolerance.
            assert!(hi[2] >= 56.0 && lo[2] <= -56.0, "level {k}: extent {lo:?}..{hi:?} {st:?}");
            // The tube (radius 4) flattens at the smallest limit, which halves it from one side.
            assert!((st.loss <= p.loss_tol && st.fill <= p.fill_tol) || st.error_limit <= p.min_error, "level {k}: {st:?}");
            assert!(st.error_limit < p.max_error, "level {k}: the check had to lower the limit, {st:?}");
            let no_check = LevelParams { fill_tol: 1.0, loss_tol: 1.0, ..*p };
            let (_, st0) = generate_nif(&nif, &no_check, "t").unwrap();
            assert!(st0.triangles <= st.triangles, "level {k}: unchecked {st0:?} vs checked {st:?}");
        }
    }

    /// A tall block with a steep ridge across its top (24 high, 24 wide: below level 0's error
    /// limit and under 3% of the side silhouette). From above the outline is the same with or
    /// without the ridge, so only the shading check sees it go.
    fn ridge_block() -> Nif {
        let mut s = TriShape::default();
        let quad = |s: &mut TriShape, c: [[f32; 3]; 4]| {
            let n = normalize(cross3(sub3(c[1], c[0]), sub3(c[3], c[0])));
            let b = s.positions.len() as u16;
            for p in c {
                s.positions.push(p);
                s.uvs.push([p[0] / 400.0 + p[2] / 1000.0, p[1] / 400.0]);
                s.normals.push(n);
            }
            s.triangles.push([b, b + 1, b + 2]);
            s.triangles.push([b, b + 2, b + 3]);
        };
        let xs = [0.0f32, 50.0, 100.0, 150.0, 188.0, 200.0, 212.0, 250.0, 300.0, 350.0, 400.0];
        let z = |x: f32| if x == 200.0 { 1024.0 } else { 1000.0 };
        for w in xs.windows(2) {
            for j in 0..8 {
                let (y0, y1) = (j as f32 * 50.0, (j + 1) as f32 * 50.0);
                quad(&mut s, [[w[0], y0, z(w[0])], [w[1], y0, z(w[1])], [w[1], y1, z(w[1])], [w[0], y1, z(w[0])]]);
            }
        }
        quad(&mut s, [[0.0, 0.0, 0.0], [400.0, 0.0, 0.0], [400.0, 0.0, 1000.0], [0.0, 0.0, 1000.0]]);
        quad(&mut s, [[400.0, 400.0, 0.0], [0.0, 400.0, 0.0], [0.0, 400.0, 1000.0], [400.0, 400.0, 1000.0]]);
        quad(&mut s, [[0.0, 400.0, 0.0], [0.0, 0.0, 0.0], [0.0, 0.0, 1000.0], [0.0, 400.0, 1000.0]]);
        quad(&mut s, [[400.0, 0.0, 0.0], [400.0, 400.0, 0.0], [400.0, 400.0, 1000.0], [400.0, 0.0, 1000.0]]);
        quad(&mut s, [[0.0, 400.0, 0.0], [400.0, 400.0, 0.0], [400.0, 0.0, 0.0], [0.0, 0.0, 0.0]]);
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        nif
    }

    /// The shading check keeps what the silhouette check lets go: without it the ridge is
    /// flattened, with it the level is redone at a smaller error limit and the ridge stays.
    #[test]
    fn shading_check_keeps_a_ridge() {
        let nif = ridge_block();
        // Measured only (a tolerance nothing exceeds).
        let measure = LevelParams { shade_tol: 1e6, checked_cap: false, ..LEVELS[0] };
        let (_, st0) = generate_nif(&nif, &measure, "t").unwrap();
        assert!(st0.shade > 0.02 && st0.loss <= LEVELS[0].loss_tol && st0.error_limit == LEVELS[0].max_error, "the silhouette check should pass a result with changed shading: {st0:?}");
        let checked = LevelParams { shade_tol: 0.02, checked_cap: false, ..LEVELS[0] };
        let (out1, st1) = generate_nif(&nif, &checked, "t").unwrap();
        assert!(extent(&out1).1[2] >= 1020.0, "the ridge should stay: {st1:?}");
        assert!(st1.shade <= 0.02 && st1.error_limit < LEVELS[0].max_error && st1.triangles > st0.triangles, "{st1:?} vs unchecked {st0:?}");
        // Off: nothing measured, same result as before the check existed.
        let (_, off) = generate_nif(&nif, &LevelParams { shade_tol: f32::INFINITY, checked_cap: false, ..LEVELS[0] }, "t").unwrap();
        assert_eq!((off.shade, off.triangles), (0.0, st0.triangles));
    }

    /// Window panes with a glow shader, each a part of its own far below the size limit, stay at
    /// every level with `keep_glow` and are removed as small parts without it.
    #[test]
    fn glow_panes_are_kept() {
        let quad = |s: &mut TriShape, c: [[f32; 3]; 4]| {
            let b = s.positions.len() as u16;
            for p in c {
                s.positions.push(p);
                s.uvs.push([p[0] / 400.0, p[2] / 400.0]);
                s.normals.push([0.0, -1.0, 0.0]);
            }
            s.triangles.push([b, b + 1, b + 2]);
            s.triangles.push([b, b + 2, b + 3]);
        };
        let mut wall = TriShape::default();
        quad(&mut wall, [[0.0, 0.0, 0.0], [400.0, 0.0, 0.0], [400.0, 0.0, 400.0], [0.0, 0.0, 400.0]]);
        let mut panes = TriShape::default();
        for x in [60.0f32, 180.0, 300.0] {
            quad(&mut panes, [[x, -1.0, 200.0], [x + 40.0, -1.0, 200.0], [x + 40.0, -1.0, 240.0], [x, -1.0, 240.0]]);
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let mut children = Vec::new();
        for (mut s, shader_type, tex) in [(wall, 0u32, "textures\\wall.dds"), (panes, 2, "textures\\window.dds")] {
            let ts = nif.add_block(Block::TextureSet(vec![tex.into()]));
            let sh = nif.add_block(Block::LightingShader(LightingShader { shader_type, texture_set: Some(ts), ..Default::default() }));
            s.shader_property = Some(sh);
            s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
            children.push(Some(nif.add_block(Block::TriShape(s))));
        }
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = children;
        }
        for (k, p) in LEVELS.iter().enumerate() {
            let (_, st) = generate_nif(&nif, p, "t").unwrap();
            assert_eq!((st.shapes, st.triangles), (2, 8), "level {k}: {st:?}");
            let (_, off) = generate_nif(&nif, &LevelParams { keep_glow: false, ..*p }, "t").unwrap();
            assert_eq!((off.shapes, off.triangles), (1, 2), "level {k} without keep_glow: {off:?}");
        }
    }

    /// A gate leaf under a hinge node, generated in the pose at the end of an `Open` sequence that
    /// turns the hinge 90 degrees about Z, swings from +X to +Y; without the pose it stays at +X.
    #[test]
    fn posed_hinge_swings_the_leaf() {
        let mut s = TriShape::default();
        for z in [0.0f32, 100.0] {
            for (x, y) in [(0.0f32, -2.0f32), (120.0, -2.0), (120.0, 2.0), (0.0, 2.0)] {
                s.positions.push([x, y, z]);
                s.uvs.push([x / 120.0, z / 100.0]);
                s.normals.push([0.0, if y > 0.0 { 1.0 } else { -1.0 }, 0.0]);
            }
        }
        let quads: [[u16; 4]; 6] = [[4, 5, 6, 7], [0, 3, 2, 1], [0, 1, 5, 4], [1, 2, 6, 5], [2, 3, 7, 6], [3, 0, 4, 7]];
        for q in quads {
            s.triangles.push([q[0], q[1], q[2]]);
            s.triangles.push([q[0], q[2], q[3]]);
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let mut hinge = Node::default();
        hinge.av.net.name = Some("Gate".into());
        hinge.av.transform.translation = [50.0, 0.0, 0.0];
        let hi = nif.add_block(Block::Node(hinge));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(h) = &mut nif.blocks[hi as usize] {
            h.children = vec![Some(si)];
        }
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(hi)];
        }
        let (closed, _) = generate_nif(&nif, &LEVELS[0], "t").unwrap();
        let (lo, hi_) = extent(&closed);
        assert!(lo[0] >= 49.0 && hi_[0] <= 171.0 && hi_[1] <= 3.0, "closed extent {lo:?}..{hi_:?}");
        let pose = Pose::from_channels([EndPose { node: "gate".into(), rotation: Some(lodforge_nif::anim::euler_matrix([0.0, 0.0, std::f32::consts::FRAC_PI_2])), ..Default::default() }]);
        let (open, _) = generate_nif_posed(&nif, &LEVELS[0], "t", Some(&pose)).unwrap();
        let (lo, hi_) = extent(&open);
        assert!(lo[1] >= -3.0 && hi_[1] >= 119.0 && hi_[0] <= 53.0 && lo[0] >= 47.0, "open extent {lo:?}..{hi_:?}");
        assert!(open_pose(&nif).is_none(), "no sequences in a file without a controller manager");
    }

    /// A long thin rope (one closed sagging tube) keeps its length at every level. Locked end
    /// vertices alone do not guarantee that: meshoptimizer may collapse an end's neighbours into
    /// the locked vertex until no triangle is left at that end, for almost no quadric error.
    #[test]
    fn rope_keeps_its_length() {
        let mut s = TriShape::default();
        let rings = 10usize;
        let sides = 6u16;
        for r in 0..rings {
            let t = r as f32 / (rings - 1) as f32;
            let x = -300.0 + 600.0 * t;
            let sag = -40.0 * (std::f32::consts::PI * t).sin();
            for v in 0..sides {
                let a = v as f32 / sides as f32 * std::f32::consts::TAU;
                s.positions.push([x, 1.5 * a.cos(), sag + 1.5 * a.sin()]);
                s.uvs.push([t, v as f32 / sides as f32]);
                s.normals.push([0.0, a.cos(), a.sin()]);
            }
        }
        for r in 0..rings - 1 {
            let b0 = (r as u16) * sides;
            let b1 = b0 + sides;
            for v in 0..sides {
                let w = (v + 1) % sides;
                s.triangles.push([b0 + v, b1 + v, b1 + w]);
                s.triangles.push([b0 + v, b1 + w, b0 + w]);
            }
        }
        let last = ((rings - 1) as u16) * sides;
        for v in 1..sides - 1 {
            s.triangles.push([0, v + 1, v]);
            s.triangles.push([last, last + v, last + v + 1]);
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node::default()));
        let ts = nif.add_block(Block::TextureSet(vec!["textures\\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        s.vertex_desc = VertexDesc::with_attributes(true, true, true, false, false).0;
        let si = nif.add_block(Block::TriShape(s));
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(si)];
        }
        for (k, p) in LEVELS.iter().enumerate() {
            let (out, st) = generate_nif(&nif, p, "t").unwrap();
            let (lo, hi) = extent(&out);
            assert!(hi[0] - lo[0] >= 600.0 - 2.0 * p.max_error, "level {k}: extent {lo:?}..{hi:?} {st:?}");
            // The checks hold a rope thinner than a block to most of its triangles (`checked_cap`
            // lets the cap follow the lowered error limit); before version 9 the cap cut it to 35.
            assert!(st.triangles <= 100, "level {k}: {st:?}");
        }
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    /// A fan of `n` separate triangles as one shape under a root node.
    fn model(n: usize) -> Nif {
        let mut s = TriShape::default();
        for i in 0..n {
            let x = i as f32 * 300.0;
            s.positions.extend([[x, 0.0, 0.0], [x + 200.0, 0.0, 0.0], [x, 0.0, 200.0]]);
            s.uvs.extend([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]]);
            s.normals.extend([[0.0, -1.0, 0.0]; 3]);
            let b = (i * 3) as u16;
            s.triangles.push([b, b + 1, b + 2]);
        }
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node { children: vec![Some(3)], ..Default::default() }));
        let ts = nif.add_block(Block::TextureSet(vec![r"textures\a.dds".into()]));
        let sh = nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), ..Default::default() }));
        s.shader_property = Some(sh);
        nif.add_block(Block::TriShape(s));
        nif
    }

    #[test]
    fn the_root_is_written_as_a_fade_node() {
        let (out, _) = generate_nif(&model(4), &LEVELS[0], "m").unwrap();
        let back = lodforge_nif::parse(&out.to_bytes().unwrap()).unwrap();
        assert_eq!(back.block_type(0), "BSFadeNode");
        assert!(back.blocks.iter().any(|b| matches!(b, Block::TriShape(_))));
    }

    /// Past the vertex or triangle limit the mesh goes on in a further shape: no triangle is lost
    /// and every shape stays within the limit.
    #[test]
    fn meshes_over_the_limit_split_into_further_shapes() {
        // 10 triangles over 12 shared vertices, limit 6: three vertices at a time.
        let idx: Vec<u32> = (0..10u32).flat_map(|t| [t, t + 1, t + 2]).collect();
        let whole = split_shapes(&idx, SHAPE_LIMIT);
        assert_eq!(whole.len(), 1);
        assert_eq!((whole[0].0.len(), whole[0].1.len()), (12, 10));
        assert_eq!(whole[0].1[1], [1, 2, 3]);
        let parts = split_shapes(&idx, 6);
        assert!(parts.len() > 1);
        let mut seen = Vec::new();
        for (order, tris) in &parts {
            assert!(order.len() <= 6 && tris.len() <= 6 && !tris.is_empty());
            for t in tris {
                seen.extend(t.map(|v| order[usize::from(v)] as u32));
            }
        }
        assert_eq!(seen, idx, "every triangle, in order, with its own vertices");
        // The triangle count alone splits too.
        let fan: Vec<u32> = (0..8).flat_map(|_| [0u32, 1, 2]).collect();
        assert_eq!(split_shapes(&fan, 6).iter().map(|p| p.1.len()).collect::<Vec<_>>(), [6, 2]);
        assert!(split_shapes(&[], 6).is_empty());
    }

    #[test]
    fn cyclic_nodes_and_broken_positions_do_not_stop_generation() {
        // The root's child list names the root again and a block that does not exist.
        let mut nif = model(4);
        if let Block::Node(r) = &mut nif.blocks[0] {
            r.children = vec![Some(0), Some(3), Some(77)];
        }
        // One vertex is not a number: its triangle goes, the rest stays.
        if let Block::TriShape(s) = &mut nif.blocks[3] {
            s.positions[0][0] = f32::NAN;
        }
        let p = LevelParams { max_error: 1.0, min_error: 1.0, max_ratio: 1.0, ..LEVELS[0] };
        let (out, st) = generate_nif(&nif, &p, "m").unwrap();
        assert_eq!(st.triangles, 3);
        for b in &out.blocks {
            if let Block::TriShape(s) = b {
                assert!(s.positions.iter().flatten().all(|c| c.is_finite()));
            }
        }
    }

    /// Two mirrored parts of exactly the same size: the same one is dropped on every run (the
    /// choice used to follow a hash map's iteration order).
    #[test]
    fn equal_parts_are_told_apart_by_id() {
        let mut positions = Vec::new();
        let mut indices = Vec::new();
        for i in 0..6u32 {
            let x = i as f32 * 1000.0;
            positions.extend([[x, 0.0, 0.0], [x + 8.0, 0.0, 0.0], [x, 0.0, 8.0]]);
            indices.extend([i * 3, i * 3 + 1, i * 3 + 2]);
        }
        let first = drop_small_parts(&Parts::new(&positions), &positions, &indices, 64.0);
        for _ in 0..20 {
            assert_eq!(drop_small_parts(&Parts::new(&positions), &positions, &indices, 64.0), first);
        }
    }
}
