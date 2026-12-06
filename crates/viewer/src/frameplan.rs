// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! What a frame draws, kept between frames. The window draws the same scene from nearly the
//! same camera many times a second, so the parts of a frame that do not follow every camera
//! move are worked out once and reused until what they depend on changes:
//!
//! - **the visible blocks** (the level arrangement around the camera): until the scene, the
//!   level settings or the grid change, or the camera has moved further than the distance within
//!   which no block can switch level ([`crate::lodselect::visible_with_margin`]);
//! - **the draw list** (the shapes of those blocks that the layers show, in drawing order, and
//!   the classic tree blocks): until the visible blocks or the layers change. Each frame only
//!   drops what lies outside the view;
//! - **the runtime mesh packs' instances**: until the camera or the distance rules change. The
//!   trees and statics are kept in cells, and a cell outside the view or the distance band is
//!   skipped whole.
//!
//! The frame is the one [`crate::viewstate::build_frame`] builds from scratch (the tests compare
//! the two); `build_frame` stays the reference and draws the headless renderer's single frame.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ops::Range;

use glam::{Vec3, Vec4};

use lodforge_instances::meshpack;

use crate::camera::{ViewParams, aabb_in_frustum};
use crate::lodselect::{self, LodDistances, LodMode};
use crate::mesh::FileKind;
use crate::pick::Hit;
use crate::render::{Frame, GlobalsGpu, PACK_STATICS, PACK_TREES};
use crate::runtime::{self, PackFrame, PackInstance, PackMesh, RANK_MESH, Static, Tree};
use crate::scene::Scene;
use crate::viewstate::{self, FrameStats, Layers, ViewSettings};
use crate::world::{CELL_UNITS, QuadId, WorldFiles};

/// Slack (game units) on every test that skips work for a whole group: the camera's validity
/// distance and the cells' view and distance tests. It covers the rounding of the distances
/// compared, so a skipped group never holds something the exact test would have kept.
const SLACK: f32 = 16.0;

/// What the visible blocks were worked out for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct VisibleKey {
    generation: u64,
    mode: LodMode,
    distances: LodDistances,
    grid: (i32, i32),
    /// Camera (x, y) of the calculation and how far it may move before it must be redone.
    anchor: [f32; 2],
    reach: f32,
}

/// What the draw list was worked out for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct DrawKey {
    visible: u64,
    generation: u64,
    layers: Layers,
}

/// What a pack's instances were worked out for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PackKey {
    generation: u64,
    eye: Vec3,
    planes: [Vec4; 5],
    /// The level shown alone (`None`: the game's arrangement).
    single: Option<i32>,
    /// Trees: mesh tier end, hand-over band. Statics: the three switch distances, the band.
    distances: [f32; 4],
    large_refs_only: bool,
}

/// One pack's instances of the last frame it was drawn in.
#[derive(Default)]
struct PackSlot {
    key: Option<PackKey>,
    frame: PackFrame,
    /// Changes with `frame.instances` (the renderer uploads them once per revision).
    revision: u64,
    /// Drawn in the current frame.
    active: bool,
}

/// A tree that has a mesh-tier model, with what its selection needs each frame.
struct MeshTree {
    /// Position in the scene's tree list (the order the instances are drawn in).
    index: u32,
    mesh: u32,
    hash: u32,
    /// The point the runtime measures the distance to.
    point: Vec3,
    /// Bounding sphere.
    center: Vec3,
    radius: f32,
    rows: [[f32; 4]; 3],
}

/// The members of one cell (and, for statics, one level), with the box of their bounding
/// spheres' centres, the largest radius and the box of the points their distance is measured to.
struct Cell {
    members: Vec<u32>,
    level: u8,
    center_min: Vec3,
    center_max: Vec3,
    radius: f32,
    point_min: Vec3,
    point_max: Vec3,
}

impl Cell {
    fn new(level: u8) -> Cell {
        Cell { members: Vec::new(), level, center_min: Vec3::INFINITY, center_max: Vec3::NEG_INFINITY, radius: 0.0, point_min: Vec3::INFINITY, point_max: Vec3::NEG_INFINITY }
    }

    fn add(&mut self, member: u32, center: Vec3, radius: f32, point: Vec3) {
        self.members.push(member);
        self.center_min = self.center_min.min(center);
        self.center_max = self.center_max.max(center);
        self.radius = self.radius.max(radius);
        self.point_min = self.point_min.min(point);
        self.point_max = self.point_max.max(point);
    }

    /// Whether a member's sphere can pass [`runtime::sphere_visible`]: for each plane, the
    /// corner of the centres' box furthest along it, against the largest radius.
    fn may_be_in_view(&self, planes: &[Vec4; 5]) -> bool {
        planes.iter().all(|p| {
            let n = p.truncate();
            let v = Vec3::new(
                if n.x >= 0.0 { self.center_max.x } else { self.center_min.x },
                if n.y >= 0.0 { self.center_max.y } else { self.center_min.y },
                if n.z >= 0.0 { self.center_max.z } else { self.center_min.z },
            );
            n.dot(v) + p.w >= -(self.radius + SLACK * (1.0 + n.abs().element_sum()))
        })
    }

    /// The smallest and largest distance a member's point can have from `p`.
    fn distance_range(&self, p: Vec3) -> (f32, f32) {
        let near = (self.point_min - p).max(p - self.point_max).max(Vec3::ZERO);
        let far = (p - self.point_min).abs().max((p - self.point_max).abs());
        (near.length(), far.length())
    }
}

fn cell_of(p: Vec3) -> (i32, i32) {
    ((p.x / CELL_UNITS).floor() as i32, (p.y / CELL_UNITS).floor() as i32)
}

/// The runtime trees and statics of a scene, in cells.
#[derive(Default)]
struct RuntimeCells {
    /// The scene's `runtime_generation` the cells were built from.
    generation: Option<u64>,
    trees: Vec<MeshTree>,
    tree_cells: Vec<Cell>,
    static_cells: Vec<Cell>,
}

impl RuntimeCells {
    /// `tree_bounds`: the model-space boxes of the tree pack's meshes (`None`: no mesh tier).
    fn build(trees: &[Tree], tree_bounds: Option<&[[f32; 6]]>, statics: &[Static], generation: u64) -> RuntimeCells {
        let mut out = RuntimeCells { generation: Some(generation), ..Default::default() };
        if let Some(mesh_bounds) = tree_bounds {
            let mut cells: HashMap<(i32, i32), Cell> = HashMap::new();
            for (index, t) in trees.iter().enumerate() {
                if t.mesh == meshpack::NO_MESH {
                    continue;
                }
                let Some(bounds) = mesh_bounds.get(t.mesh as usize) else { continue };
                let rows = t.rows();
                let (center, radius) = runtime::sphere(&rows, bounds);
                let tree = MeshTree { index: index as u32, mesh: t.mesh, hash: t.hash, point: t.distance_point(), center: Vec3::from(center), radius, rows };
                cells.entry(cell_of(tree.point)).or_insert_with(|| Cell::new(0)).add(out.trees.len() as u32, tree.center, radius, tree.point);
                out.trees.push(tree);
            }
            out.tree_cells = cells.into_values().collect();
        }
        let mut cells: HashMap<(u8, i32, i32), Cell> = HashMap::new();
        for (index, s) in statics.iter().enumerate() {
            let center = Vec3::from(s.center);
            let (x, y) = cell_of(center);
            cells.entry((s.level, x, y)).or_insert_with(|| Cell::new(s.level)).add(index as u32, center, s.radius, center);
        }
        out.static_cells = cells.into_values().collect();
        out
    }

    /// [`runtime::select_tree_meshes`] over the cells: the same trees, in the same order.
    fn select_tree_meshes(&self, meshes: &[PackMesh], cam: Vec3, planes: &[Vec4; 5], end: f32, band: f32) -> PackFrame {
        if end <= 0.0 {
            return PackFrame::default();
        }
        let mut picked: Vec<(u32, u32, PackInstance)> = Vec::new();
        for cell in &self.tree_cells {
            if cell.distance_range(cam).0 > end + SLACK || !cell.may_be_in_view(planes) {
                continue;
            }
            for &m in &cell.members {
                let t = &self.trees[m as usize];
                let dist = t.point.distance(cam);
                if dist >= end {
                    continue;
                }
                let mesh_t = ((dist - (end - band)) / band.max(1.0)).clamp(0.0, 1.0);
                if runtime::rank(t.hash, RANK_MESH) < mesh_t {
                    continue;
                }
                if runtime::sphere_visible(planes, t.center, t.radius) {
                    picked.push((t.index, t.mesh, PackInstance { rows: t.rows }));
                }
            }
        }
        in_scene_order(picked, meshes)
    }

    /// [`runtime::select_statics`] over the cells: the same records, in the same order.
    #[allow(clippy::too_many_arguments)]
    fn select_statics(&self, st: &[Static], meshes: &[PackMesh], cam: Vec3, planes: &[Vec4; 5], mode: LodMode, d: &LodDistances, band: f32, large_refs_only: bool) -> PackFrame {
        let ends = |mult: f32| [d.level0 * mult, d.level1 * mult, d.maximum * mult, f32::INFINITY];
        let mut picked: Vec<(u32, u32, PackInstance)> = Vec::new();
        for cell in &self.static_cells {
            let li = usize::from(cell.level);
            let in_band = match mode {
                LodMode::Single(level) => i32::from(4u8 << cell.level) == level,
                LodMode::Game { distance_mult } => {
                    // A record is drawn from (at the nearest) one band before its level's start
                    // to its level's end.
                    let e = ends(distance_mult);
                    let (near, far) = cell.distance_range(cam);
                    let slack = band.abs() + SLACK;
                    !(li > 0 && far < e[li - 1] - slack) && near <= e[li] + slack
                }
            };
            if !in_band || !cell.may_be_in_view(planes) {
                continue;
            }
            for &m in &cell.members {
                let s = &st[m as usize];
                let level_shows = match mode {
                    LodMode::Single(level) => i32::from(4u8 << s.level) == level,
                    LodMode::Game { distance_mult } => {
                        let e = ends(distance_mult);
                        let dist = Vec3::from(s.center).distance(cam);
                        let rk = runtime::rank(s.hash, RANK_MESH);
                        let switch = |edge: f32| edge - band + band * rk;
                        !(li > 0 && dist < switch(e[li - 1])) && dist < switch(e[li])
                    }
                };
                if (s.large_ref || !large_refs_only) && level_shows && runtime::sphere_visible(planes, Vec3::from(s.center), s.radius) {
                    picked.push((m, s.mesh, PackInstance { rows: s.rows }));
                }
            }
        }
        in_scene_order(picked, meshes)
    }
}

/// The picked instances as a pack frame, in the order of the scene's list (the cells are in no
/// order), which is the order the per-frame selection hands them over in.
fn in_scene_order(mut picked: Vec<(u32, u32, PackInstance)>, meshes: &[PackMesh]) -> PackFrame {
    picked.sort_unstable_by_key(|p| p.0);
    PackFrame::from_pairs(picked.into_iter().map(|p| (p.1, p.2)).collect(), meshes)
}

/// The retained parts of a frame; see the module.
#[derive(Default)]
pub struct FramePlan {
    visible_key: Option<VisibleKey>,
    visible: Vec<usize>,
    /// Counts the changes of `visible`.
    visible_revision: u64,
    draw_key: Option<DrawKey>,
    /// (quad, shape) of every shape the layers show in the visible blocks, in drawing order.
    shapes: Vec<(u32, u32)>,
    /// Instance ranges of the classic tree blocks drawn (those of visible LOD4 blocks).
    tree_ranges: Vec<Range<u32>>,
    /// Per scene quad: inside the view this frame (set for the visible ones).
    quad_in_view: Vec<bool>,
    cells: RuntimeCells,
    packs: [PackSlot; 2],
}

/// A pack revision no plan has used: the renderer keeps its instance buffers (and the revision
/// each holds) across a world or season switch, where the plan is made anew, so the numbers of
/// two plans must not meet.
fn next_revision() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

impl FramePlan {
    pub fn new() -> FramePlan {
        FramePlan::default()
    }

    /// Scene quad indices to draw for the camera's (x, y): what
    /// [`viewstate::visible_quads`] returns, worked out again only when it can have changed.
    pub fn visible(&mut self, scene: &Scene, world: &WorldFiles, mode: LodMode, distances: &LodDistances, cam_xy: [f32; 2]) -> &[usize] {
        let grid = world.grid_origin();
        let current = self.visible_key.is_some_and(|k| {
            let moved = ((cam_xy[0] - k.anchor[0]).powi(2) + (cam_xy[1] - k.anchor[1]).powi(2)).sqrt();
            k.generation == scene.generation && k.mode == mode && k.distances == *distances && k.grid == grid && moved < k.reach
        });
        if !current {
            let mut margin = f32::INFINITY;
            self.visible.clear();
            for (present, kind) in [(&scene.present_terrain, FileKind::Terrain), (&scene.present_objects, FileKind::Objects)] {
                if present.is_empty() {
                    continue;
                }
                let top = present.iter().map(|q| q.level).max().unwrap_or(32);
                let (quads, m) = lodselect::visible_with_margin(mode, distances, cam_xy, present, grid, top);
                margin = margin.min(m);
                self.visible.extend(quads.iter().filter_map(|q| scene.by_id.get(&(*q, kind)).copied()));
            }
            self.visible_revision += 1;
            self.visible_key = Some(VisibleKey { generation: scene.generation, mode, distances: *distances, grid, anchor: cam_xy, reach: margin - SLACK });
        }
        &self.visible
    }

    /// The shapes and classic tree blocks of the visible quads that the layers show.
    fn update_draw_list(&mut self, scene: &Scene, layers: &Layers) {
        let key = DrawKey { visible: self.visible_revision, generation: scene.generation, layers: *layers };
        if self.draw_key == Some(key) {
            return;
        }
        self.draw_key = Some(key);
        let mut keyed: Vec<((bool, bool, usize, usize), (u32, u32))> = Vec::new();
        for &qi in &self.visible {
            let q = &scene.quads[qi];
            for (si, sh) in q.shapes.iter().enumerate() {
                if layers.shows(sh.kind, sh.large_ref) && sh.triangles != 0 {
                    keyed.push((viewstate::draw_order(&viewstate::draw_shape(q, sh)), (qi as u32, si as u32)));
                }
            }
        }
        // Stable, as the per-frame sort: shapes that group alike keep the order of the blocks.
        keyed.sort_by_key(|k| k.0);
        self.shapes.clear();
        self.shapes.extend(keyed.into_iter().map(|k| k.1));
        self.tree_ranges.clear();
        if layers.trees && !layers.large_refs_only {
            if let Some(t) = &scene.trees {
                // The game draws tree LOD (`.btt`) only with the LOD4 blocks: where a block shows
                // LOD8 or coarser, its trees are gone (they live in object LOD there, if anywhere).
                let lod4: HashSet<QuadId> = self.visible.iter().map(|&i| scene.quads[i].data.quad).filter(|q| q.level == 4).collect();
                self.tree_ranges.extend(t.blocks.iter().filter(|(q, r)| !r.is_empty() && lod4.contains(q)).map(|(_, r)| r.clone()));
            }
        }
    }

    /// The mesh packs' instances for the camera, selected again only when the camera or the
    /// distance rules changed.
    fn update_packs(&mut self, scene: &Scene, s: &ViewSettings, view: &ViewParams, planes: &[Vec4; 5]) {
        self.packs[PACK_TREES].active = false;
        self.packs[PACK_STATICS].active = false;
        let Some(rt) = scene.runtime.as_ref().filter(|_| s.lod_source.runtime(true)) else { return };
        if self.cells.generation != Some(scene.runtime_generation) {
            self.cells = RuntimeCells::build(&rt.trees, rt.tree_pack.as_ref().map(|p| p.bounds.as_slice()), &rt.statics, scene.runtime_generation);
        }
        let mult = viewstate::distance_mult(s);
        let key = PackKey { generation: scene.runtime_generation, eye: view.eye, planes: *planes, single: None, distances: [0.0; 4], large_refs_only: false };
        if let (true, Some(p)) = (s.layers.tree_meshes && !view.ortho, &rt.tree_pack) {
            let (end, band) = (s.runtime.mesh_end(&s.lod_distances, mult), s.runtime.mesh_tier_band);
            let key = PackKey { distances: [end, band, 0.0, 0.0], ..key };
            let slot = &mut self.packs[PACK_TREES];
            slot.active = true;
            if slot.key != Some(key) {
                slot.frame = self.cells.select_tree_meshes(&p.meshes, view.eye, planes, end, band);
                slot.key = Some(key);
                slot.revision = next_revision();
            }
        }
        if let (true, Some(p)) = (s.layers.statics && s.layers.objects, &rt.static_pack) {
            let d = &s.lod_distances;
            let (single, ends) = match s.mode {
                LodMode::Single(level) => (Some(level), [0.0; 3]),
                LodMode::Game { distance_mult } => (None, [d.level0 * distance_mult, d.level1 * distance_mult, d.maximum * distance_mult]),
            };
            let key = PackKey { single, distances: [ends[0], ends[1], ends[2], s.runtime.static_band], large_refs_only: s.layers.large_refs_only, ..key };
            let slot = &mut self.packs[PACK_STATICS];
            slot.active = true;
            if slot.key != Some(key) {
                slot.frame = self.cells.select_statics(&rt.statics, &p.meshes, view.eye, planes, s.mode, d, s.runtime.static_band, s.layers.large_refs_only);
                slot.key = Some(key);
                slot.revision = next_revision();
            }
        }
    }

    /// The frame for a camera: frustum-culled shapes of the visible quads, the tree instances,
    /// grid and selection overlays, and the shader constants, as [`viewstate::build_frame`]
    /// builds them. `cam_xy` is the point the level arrangement is centred on.
    pub fn frame<'a>(&'a mut self, scene: &'a Scene, world: &WorldFiles, s: &ViewSettings, view: &ViewParams, cam_xy: [f32; 2], selection: Option<Hit>) -> (Frame<'a>, GlobalsGpu, FrameStats) {
        let planes = view.frustum();
        self.visible(scene, world, s.mode, &s.lod_distances, cam_xy);
        self.update_draw_list(scene, &s.layers);
        self.update_packs(scene, s, view, &planes);
        let mut frame = viewstate::empty_frame(s, view);
        let mut stats = FrameStats::default();
        self.quad_in_view.resize(scene.quads.len(), false);
        for &qi in &self.visible {
            let q = &scene.quads[qi];
            let in_view = aabb_in_frustum(&planes, q.aabb.min, q.aabb.max);
            self.quad_in_view[qi] = in_view;
            if !in_view {
                continue;
            }
            stats.quads += 1;
            if s.grid && !q.aabb.is_empty() {
                viewstate::grid_outline(q, &mut frame.overlay);
            }
        }
        // From here on the plan is only read: the frame borrows from it.
        let plan: &'a FramePlan = self;
        for &(qi, si) in &plan.shapes {
            if !plan.quad_in_view[qi as usize] {
                continue;
            }
            let q = &scene.quads[qi as usize];
            let sh = &q.shapes[si as usize];
            if !aabb_in_frustum(&planes, sh.aabb.min, sh.aabb.max) {
                continue;
            }
            stats.shapes += 1;
            stats.triangles += sh.triangles as usize;
            frame.shapes.push(viewstate::draw_shape(q, sh));
        }
        if let (Some(t), false) = (&scene.trees, plan.tree_ranges.is_empty()) {
            stats.trees = plan.tree_ranges.iter().map(|r| r.end - r.start).sum();
            frame.trees = Some((&t.buffer, plan.tree_ranges.clone(), &t.atlas.bind_group));
        }
        let runtime_on = s.lod_source.runtime(scene.runtime.is_some());
        if let (true, Some(rt)) = (runtime_on, &scene.runtime) {
            if s.layers.impostors && !s.layers.large_refs_only {
                if let Some(t) = &rt.impostors {
                    if t.count > 0 {
                        frame.impostors = Some((&t.buffer, t.pages.iter().map(|(r, bg)| (r.clone(), &bg.bind_group)).collect()));
                        stats.trees += t.count;
                    }
                }
            }
            if let (true, Some(p)) = (plan.packs[PACK_TREES].active, &rt.tree_pack) {
                let slot = &plan.packs[PACK_TREES];
                stats.tree_meshes = slot.frame.instances.len() as u32;
                stats.triangles += slot.frame.triangles as usize;
                frame.packs.push(viewstate::pack_draw(p, Cow::Borrowed(&slot.frame), PACK_TREES, Some(slot.revision)));
            }
            if let (true, Some(p)) = (plan.packs[PACK_STATICS].active, &rt.static_pack) {
                let slot = &plan.packs[PACK_STATICS];
                stats.statics = slot.frame.instances.len() as u32;
                stats.triangles += slot.frame.triangles as usize;
                frame.packs.push(viewstate::pack_draw(p, Cow::Borrowed(&slot.frame), PACK_STATICS, Some(slot.revision)));
            }
        }
        viewstate::selection_overlay(scene, s, selection, &mut frame);
        (frame, viewstate::globals(scene, s, view), stats)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::camera::{FreeCam, Overview};
    use crate::checks::{LoadedQuad, TreeData};
    use crate::mesh::{Aabb, ShapeKind};
    use crate::render::{DrawShape, Layouts, MaterialGpu, PackDraw, TextureBindGroup};
    use crate::runtime::LodSource;
    use crate::scene::{GpuPack, GpuQuad, GpuRuntime, GpuShape, GpuTrees, LoadEvent};
    use crate::world::LodSettings;

    /// A small deterministic generator for the synthetic scenes.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) as u32
        }

        /// In [0, 1).
        fn unit(&mut self) -> f32 {
            (self.next() % 100_000) as f32 / 100_000.0
        }

        fn below(&mut self, n: u32) -> u32 {
            self.next() % n
        }
    }

    /// Cells along an edge of the synthetic world.
    const WORLD_CELLS: i32 = 64;
    const WORLD_UNITS: f32 = WORLD_CELLS as f32 * CELL_UNITS;

    fn pack_meshes() -> (Vec<PackMesh>, Vec<[f32; 6]>) {
        let meshes = (0..3u32).map(|i| PackMesh { ranges: vec![(0, i * 192..(i + 1) * 192), (1, 600 + i * 192..792 + i * 192)], triangles: 10 + i }).collect();
        let bounds = vec![[-150.0, -150.0, 0.0, 150.0, 150.0, 900.0], [-400.0, -300.0, -20.0, 400.0, 300.0, 2500.0], [-60.0, -60.0, 0.0, 60.0, 60.0, 300.0]];
        (meshes, bounds)
    }

    fn trees(rng: &mut Rng, n: usize) -> Vec<Tree> {
        (0..n)
            .map(|_| Tree {
                pos: [rng.unit() * WORLD_UNITS, rng.unit() * WORLD_UNITS, rng.unit() * 6000.0 - 1000.0],
                yaw: rng.unit() * std::f32::consts::TAU,
                scale: 0.6 + rng.unit(),
                type_: rng.below(40) as u16,
                hash: rng.next().wrapping_mul(2654435761),
                // Some types have no mesh, and one names a mesh the pack lacks.
                mesh: match rng.below(8) {
                    0 | 1 => meshpack::NO_MESH,
                    2 => 7,
                    k => k % 3,
                },
                center_z: 200.0 + rng.unit() * 600.0,
            })
            .collect()
    }

    fn statics(rng: &mut Rng, n: usize) -> Vec<Static> {
        (0..n)
            .map(|_| {
                let center = [rng.unit() * WORLD_UNITS, rng.unit() * WORLD_UNITS, rng.unit() * 5000.0];
                Static {
                    rows: [[1.0, 0.0, 0.0, center[0]], [0.0, 1.0, 0.0, center[1]], [0.0, 0.0, 1.0, center[2]]],
                    center,
                    radius: 50.0 + rng.unit() * 3000.0,
                    mesh: rng.below(3),
                    level: rng.below(4) as u8,
                    hash: rng.next().wrapping_mul(2654435761),
                    large_ref: rng.below(5) == 0,
                }
            })
            .collect()
    }

    /// Cameras over and around the world: looking across it, down on it, away from it.
    fn cameras(rng: &mut Rng, n: usize) -> Vec<ViewParams> {
        (0..n)
            .map(|_| {
                let c = FreeCam {
                    pos: [rng.unit() * WORLD_UNITS * 1.4 - WORLD_UNITS * 0.2, rng.unit() * WORLD_UNITS * 1.4 - WORLD_UNITS * 0.2, rng.unit() * 30000.0],
                    yaw: rng.unit() * 360.0,
                    pitch: rng.unit() * 120.0 - 80.0,
                    fov: 40.0 + rng.unit() * 60.0,
                };
                ViewParams::free(&c, 1.6)
            })
            .collect()
    }

    /// The selection over the cells is the per-frame selection over the whole list: the same
    /// instances in the same order, and the same draws (no GPU needed).
    #[test]
    fn cells_select_what_the_full_scan_selects() {
        let mut rng = Rng(7);
        let (meshes, bounds) = pack_meshes();
        let (trees, statics) = (trees(&mut rng, 6000), statics(&mut rng, 5000));
        let cells = RuntimeCells::build(&trees, Some(&bounds), &statics, 1);
        assert!(cells.tree_cells.len() > 100 && cells.static_cells.len() > 100);
        let d = LodDistances { level0: 30000.0, level1: 70000.0, maximum: 160000.0 };
        let (mut tree_instances, mut static_instances, mut cells_skipped) = (0, 0, 0);
        for view in cameras(&mut rng, 60) {
            let planes = view.frustum();
            for (end, band) in [(30000.0, 4096.0), (9000.0, 12000.0), (120000.0, 0.0), (0.0, 4096.0)] {
                let base = runtime::select_tree_meshes(&trees, &meshes, &bounds, view.eye, &planes, end, band);
                let ours = cells.select_tree_meshes(&meshes, view.eye, &planes, end, band);
                assert_eq!(ours.instances, base.instances, "trees, end {end} band {band}");
                assert_eq!((&ours.draws, ours.triangles), (&base.draws, base.triangles));
                tree_instances += base.instances.len();
            }
            cells_skipped += cells.tree_cells.iter().filter(|c| !c.may_be_in_view(&planes)).count();
            for mode in [LodMode::Game { distance_mult: 1.0 }, LodMode::Game { distance_mult: 0.3 }, LodMode::Single(4), LodMode::Single(32)] {
                for (band, large) in [(2048.0, false), (20000.0, false), (2048.0, true)] {
                    let base = runtime::select_statics(&statics, &meshes, view.eye, &planes, mode, &d, band, large);
                    let ours = cells.select_statics(&statics, &meshes, view.eye, &planes, mode, &d, band, large);
                    assert_eq!(ours.instances, base.instances, "statics, {mode:?} band {band} large {large}");
                    assert_eq!((&ours.draws, ours.triangles), (&base.draws, base.triangles));
                    static_instances += base.instances.len();
                }
            }
        }
        // The cameras see things, and whole cells are skipped.
        assert!(tree_instances > 1000 && static_instances > 1000, "{tree_instances} {static_instances}");
        assert!(cells_skipped > 1000, "{cells_skipped}");
    }

    fn ptr<T>(t: &T) -> usize {
        t as *const T as usize
    }

    type ShapeId = (usize, usize, usize, usize, Range<u32>, u32, bool, bool);

    fn shape_ids(shapes: &[DrawShape<'_>]) -> Vec<ShapeId> {
        shapes.iter().map(|d| (ptr(d.vbuf), ptr(d.ibuf), ptr(d.materials), ptr(d.textures), d.indices.clone(), d.material_index, d.blend, d.double_sided)).collect()
    }

    fn pack_ids<'f>(packs: &'f [PackDraw<'_>]) -> Vec<(usize, usize, usize, Vec<usize>, usize, &'f PackFrame)> {
        packs.iter().map(|p| (ptr(p.vbuf), ptr(p.ibuf), ptr(p.materials), p.pages.iter().map(|b| ptr(*b)).collect(), p.slot, p.frame.as_ref())).collect()
    }

    /// Everything the renderer reads of a frame, as comparable values.
    fn assert_same_frame(ours: &(Frame<'_>, GlobalsGpu, FrameStats), base: &(Frame<'_>, GlobalsGpu, FrameStats), what: &str) {
        let (a, b) = (&ours.0, &base.0);
        assert_eq!(shape_ids(&a.shapes), shape_ids(&b.shapes), "{what}: shapes");
        assert_eq!(shape_ids(&a.wire), shape_ids(&b.wire), "{what}: wire");
        let trees = |f: &Frame<'_>| f.trees.as_ref().map(|(buf, ranges, atlas)| (ptr(*buf), ranges.clone(), ptr(*atlas)));
        assert_eq!(trees(a), trees(b), "{what}: classic trees");
        let impostors = |f: &Frame<'_>| f.impostors.as_ref().map(|(buf, pages)| (ptr(*buf), pages.iter().map(|(r, bg)| (r.clone(), ptr(*bg))).collect::<Vec<_>>()));
        assert_eq!(impostors(a), impostors(b), "{what}: impostors");
        let (pa, pb) = (pack_ids(&a.packs), pack_ids(&b.packs));
        assert_eq!(pa.len(), pb.len(), "{what}: packs");
        for (x, y) in pa.iter().zip(&pb) {
            assert_eq!((x.0, x.1, x.2, &x.3, x.4), (y.0, y.1, y.2, &y.3, y.4), "{what}: pack buffers");
            assert_eq!(x.5.instances, y.5.instances, "{what}: pack instances");
            assert_eq!((&x.5.draws, x.5.triangles), (&y.5.draws, y.5.triangles), "{what}: pack draws");
        }
        assert_eq!(bytemuck::cast_slice::<_, u8>(&a.lines), bytemuck::cast_slice::<_, u8>(&b.lines), "{what}: lines");
        assert_eq!(bytemuck::cast_slice::<_, u8>(&a.overlay), bytemuck::cast_slice::<_, u8>(&b.overlay), "{what}: overlay");
        assert_eq!((a.clear, a.sky), (b.clear, b.sky), "{what}: clear");
        assert_eq!(bytemuck::bytes_of(&ours.1), bytemuck::bytes_of(&base.1), "{what}: shader constants");
        let stats = |s: &FrameStats| (s.quads, s.shapes, s.triangles, s.trees, s.tree_meshes, s.statics);
        assert_eq!(stats(&ours.2), stats(&base.2), "{what}: statistics");
    }

    struct Synthetic {
        scene: Scene,
        world: WorldFiles,
        device: wgpu::Device,
        layouts: Layouts,
        textures: Vec<Arc<TextureBindGroup>>,
        rng: Rng,
    }

    impl Synthetic {
        fn buffer(&self, usage: wgpu::BufferUsages) -> wgpu::Buffer {
            self.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 64, usage, mapped_at_creation: false })
        }

        /// A block file with a few shapes of every sort somewhere inside the block.
        fn quad(&mut self, id: QuadId, kind: FileKind) -> GpuQuad {
            let [x0, y0, x1, y1] = id.rect();
            let mut shapes = Vec::new();
            let mut aabb = Aabb::EMPTY;
            for i in 0..2 + self.rng.below(3) as usize {
                let size = (x1 - x0) * (0.1 + 0.4 * self.rng.unit());
                let min = [x0 + self.rng.unit() * (x1 - x0 - size), y0 + self.rng.unit() * (y1 - y0 - size), self.rng.unit() * 3000.0];
                let bounds = Aabb { min, max: [min[0] + size, min[1] + size, min[2] + 200.0 + self.rng.unit() * 4000.0] };
                let shape_kind = match (kind, i) {
                    (FileKind::Terrain, 0) => ShapeKind::Terrain,
                    (FileKind::Terrain, _) => ShapeKind::Water,
                    (_, i) => [ShapeKind::Object, ShapeKind::TreeBillboard, ShapeKind::Grass, ShapeKind::Object][i % 4],
                };
                shapes.push(GpuShape {
                    cpu: i,
                    kind: shape_kind,
                    indices: i as u32 * 3..i as u32 * 3 + 3,
                    material_index: i as u32,
                    textures: self.textures[self.rng.below(self.textures.len() as u32) as usize].clone(),
                    aabb: bounds,
                    blend: shape_kind == ShapeKind::Water || self.rng.below(9) == 0,
                    double_sided: self.rng.below(3) == 0,
                    large_ref: self.rng.below(4) == 0,
                    triangles: if self.rng.below(11) == 0 { 0 } else { 1 + self.rng.below(50) },
                });
                aabb = aabb.union(&bounds);
            }
            let materials = vec![MaterialGpu::default(); shapes.len()];
            let materials_buf = self.buffer(wgpu::BufferUsages::STORAGE);
            GpuQuad {
                data: Arc::new(LoadedQuad { quad: id, path: format!("w.{}.{}.{}", id.level, id.x, id.y), kind, shapes: Vec::new(), error: None }),
                vbuf: self.buffer(wgpu::BufferUsages::VERTEX),
                ibuf: self.buffer(wgpu::BufferUsages::INDEX),
                materials,
                materials_bg: self.layouts.materials_bind_group(&self.device, &materials_buf),
                materials_buf,
                shapes,
                aabb,
            }
        }

        fn pack(&self, meshes: Vec<PackMesh>, bounds: Vec<[f32; 6]>) -> GpuPack {
            let materials_buf = self.buffer(wgpu::BufferUsages::STORAGE);
            GpuPack {
                vbuf: self.buffer(wgpu::BufferUsages::VERTEX),
                ibuf: self.buffer(wgpu::BufferUsages::INDEX),
                materials_bg: self.layouts.materials_bind_group(&self.device, &materials_buf),
                pages: self.textures[..2].to_vec(),
                meshes,
                bounds,
            }
        }

        /// Terrain on every level and objects on LOD4 to LOD16 over the world, classic trees on
        /// some LOD4 blocks, and runtime trees and statics with their packs.
        fn new(gpu: &lodforge_gpu::Gpu) -> Synthetic {
            let layouts = Layouts::new(&gpu.device, &gpu.queue);
            let textures = (0..4).map(|_| Arc::new(layouts.texture_bind_group(&gpu.device, None, None, false))).collect();
            let world = WorldFiles { world: "w".into(), lodsettings: Some(LodSettings { south_west: (0, 0), min_level: 4, max_level: 32 }), ..Default::default() };
            let mut s = Synthetic { scene: Scene::new(0), world, device: gpu.device.clone(), layouts, textures, rng: Rng(42) };
            let mut blocks = Vec::new();
            let mut tree_count = 0u32;
            for (kind, levels) in [(FileKind::Terrain, &[32, 16, 8, 4][..]), (FileKind::Objects, &[16, 8, 4][..])] {
                for &level in levels {
                    for x in (0..WORLD_CELLS).step_by(level as usize) {
                        for y in (0..WORLD_CELLS).step_by(level as usize) {
                            // A few object blocks are missing, as in real output.
                            if kind == FileKind::Objects && s.rng.below(12) == 0 {
                                continue;
                            }
                            let id = QuadId { level, x, y };
                            let q = s.quad(id, kind);
                            s.scene.apply(LoadEvent::Quad(Box::new(q)));
                            if kind == FileKind::Terrain && level == 4 && s.rng.below(3) != 0 {
                                let n = s.rng.below(40);
                                blocks.push((id, tree_count..tree_count + n));
                                tree_count += n;
                            }
                        }
                    }
                }
            }
            let trees = GpuTrees { buffer: s.buffer(wgpu::BufferUsages::VERTEX), atlas: s.textures[3].clone(), data: TreeData::default(), blocks };
            s.scene.apply(LoadEvent::Trees(Box::new(trees)));
            let (meshes, bounds) = pack_meshes();
            let mut rng = Rng(99);
            let runtime = GpuRuntime {
                trees: super::tests::trees(&mut rng, 4000),
                impostors: None,
                tree_pack: Some(s.pack(meshes.clone(), bounds.clone())),
                statics: statics(&mut rng, 3000),
                static_pack: Some(s.pack(meshes, bounds)),
            };
            s.scene.apply(LoadEvent::Runtime(Box::new(runtime)));
            s
        }
    }

    /// The level arrangement point of a free camera.
    fn xy(c: &FreeCam) -> [f32; 2] {
        [c.pos[0], c.pos[1]]
    }

    /// One frame from the plan against the frame built from scratch. In the game's arrangement
    /// the visible blocks come out in one order both ways; with one level shown the per-frame
    /// code lists them in the hash order of a set it rebuilds every frame, so only the set is
    /// compared and the from-scratch frame is built over the plan's order.
    fn check(plan: &mut FramePlan, syn: &Synthetic, s: &ViewSettings, view: &ViewParams, cam_xy: [f32; 2], selection: Option<Hit>, what: &str) -> Vec<usize> {
        let visible = plan.visible(&syn.scene, &syn.world, s.mode, &s.lod_distances, cam_xy).to_vec();
        let mut base_visible = viewstate::visible_quads(&syn.scene, &syn.world, s.mode, &s.lod_distances, cam_xy);
        if let LodMode::Game { .. } = s.mode {
            assert_eq!(visible, base_visible, "{what}: visible blocks");
        } else {
            let mut sorted = visible.clone();
            sorted.sort_unstable();
            base_visible.sort_unstable();
            assert_eq!(sorted, base_visible, "{what}: visible blocks");
        }
        let base = viewstate::build_frame(&syn.scene, &visible, s, view, selection);
        let ours = plan.frame(&syn.scene, &syn.world, s, view, cam_xy, selection);
        assert_same_frame(&ours, &base, what);
        assert!(!base.0.shapes.is_empty() || view.ortho || what.contains("away"), "{what}: nothing drawn");
        visible
    }

    /// The retained plan draws what the per-frame functions draw: for cameras that stay inside
    /// a block, cross block boundaries, turn, and for every setting the plan is keyed on. Needs
    /// a GPU for the scene's buffers and bind groups (skipped without one).
    #[test]
    fn plan_matches_the_per_frame_functions() {
        let Ok(gpu) = lodforge_gpu::Gpu::new() else {
            eprintln!("no GPU adapter: plan_matches_the_per_frame_functions skipped");
            return;
        };
        let mut syn = Synthetic::new(&gpu);
        let mut plan = FramePlan::new();
        // Distances that put every level into the 64-cell world.
        let mut s = ViewSettings { lod_distances: LodDistances { level0: 30000.0, level1: 70000.0, maximum: 150000.0 }, ..Default::default() };
        let mut cam = FreeCam { pos: [101000.0, 99000.0, 9000.0], yaw: 40.0, pitch: -15.0, fov: 70.0 };
        let view = |c: &FreeCam| ViewParams::free(c, 1.6);

        // The first frame, and the same frame again: nothing is worked out twice.
        check(&mut plan, &syn, &s, &view(&cam), xy(&cam), None, "first frame");
        let (visible_rev, pack_revs) = (plan.visible_revision, [plan.packs[0].revision, plan.packs[1].revision]);
        assert!(plan.packs[0].frame.instances.len() > 10 && plan.packs[1].frame.instances.len() > 10);
        check(&mut plan, &syn, &s, &view(&cam), xy(&cam), None, "same frame");
        assert_eq!((plan.visible_revision, [plan.packs[0].revision, plan.packs[1].revision]), (visible_rev, pack_revs));

        // A move that crosses no switch distance: the visible blocks are kept, the packs follow.
        let reach = plan.visible_key.unwrap().reach;
        assert!(reach > 8.0, "the start camera sits on a switch distance ({reach})");
        cam.pos[0] += reach * 0.5;
        check(&mut plan, &syn, &s, &view(&cam), xy(&cam), None, "move inside the reach");
        assert_eq!(plan.visible_revision, visible_rev);
        assert_ne!(plan.packs[0].revision, pack_revs[0]);

        // Turning keeps the visible blocks and the draw list.
        let draw_key = plan.draw_key;
        for yaw in [130.0, 220.0, 310.0] {
            cam.yaw = yaw;
            check(&mut plan, &syn, &s, &view(&cam), xy(&cam), None, "turn");
        }
        cam.pitch = -80.0;
        check(&mut plan, &syn, &s, &view(&cam), xy(&cam), None, "look down");
        assert_eq!((plan.visible_revision, plan.draw_key), (visible_rev, draw_key));

        // A flight across the world: block boundaries and switch distances are crossed.
        cam.pitch = -20.0;
        let mut arrangements = std::collections::HashSet::new();
        for step in 0..60 {
            cam.pos[0] = 20000.0 + step as f32 * 3700.0;
            cam.pos[1] = 30000.0 + step as f32 * 2900.0;
            cam.yaw = (step * 37 % 360) as f32;
            arrangements.insert(check(&mut plan, &syn, &s, &view(&cam), xy(&cam), None, "flight"));
        }
        assert!(arrangements.len() > 20, "the flight changed the arrangement {} times", arrangements.len());
        assert!(plan.visible_revision > visible_rev + 20);

        // Every setting the plan is keyed on, then back.
        let mut selection = None;
        let changes: [(&str, fn(&mut ViewSettings)); 14] = [
            ("objects off", |s| s.layers.objects = false),
            ("large refs only", |s| s.layers.large_refs_only = true),
            ("layers back, terrain off", |s| {
                s.layers = Layers { terrain: false, ..Layers::default() };
            }),
            ("no classic trees", |s| s.layers = Layers { trees: false, ..Layers::default() }),
            ("no tree meshes, no statics", |s| s.layers = Layers { tree_meshes: false, statics: false, ..Layers::default() }),
            ("block outlines", |s| {
                s.layers = Layers::default();
                s.grid = true;
            }),
            ("switch distances doubled", |s| s.mode = LodMode::Game { distance_mult: 2.0 }),
            ("other switch distances", |s| s.lod_distances = LodDistances { level0: 20000.0, level1: 50000.0, maximum: 90000.0 }),
            ("LOD8 alone", |s| s.mode = LodMode::Single(8)),
            ("LOD4 alone", |s| s.mode = LodMode::Single(4)),
            ("game arrangement again", |s| s.mode = LodMode::Game { distance_mult: 1.0 }),
            ("classic LOD source", |s| s.lod_source = LodSource::Classic),
            ("runtime LOD source, mesh tier further out", |s| {
                s.lod_source = LodSource::Runtime;
                s.runtime.mesh_tier_end = 60000.0;
            }),
            ("statics band", |s| s.runtime.static_band = 9000.0),
        ];
        for (what, change) in changes {
            change(&mut s);
            if what == "block outlines" {
                // A selected shape draws its wireframe and bounds.
                selection = Some(Hit { quad: 5, shape: 0, triangle: 0, point: [0.0; 3], distance: 0.0 });
            }
            for c in [cam, FreeCam { pos: [90000.0, 140000.0, 4000.0], yaw: 200.0, pitch: -10.0, fov: 55.0 }] {
                check(&mut plan, &syn, &s, &view(&c), xy(&c), selection, what);
            }
        }

        // Looking away from the world, and the top-down overview (levels around its centre).
        let away = FreeCam { pos: [-50000.0, -50000.0, 5000.0], yaw: 225.0, pitch: 10.0, fov: 70.0 };
        check(&mut plan, &syn, &s, &view(&away), xy(&away), selection, "away");
        let over = Overview { center: [130000.0, 120000.0], half_height: 90000.0, top_z: 30000.0, bottom_z: -5000.0 };
        check(&mut plan, &syn, &s, &ViewParams::overview(&over, 1.6), over.center, selection, "overview");

        // A file that arrives later is drawn in the next frame.
        let late = syn.quad(QuadId { level: 4, x: WORLD_CELLS, y: 0 }, FileKind::Terrain);
        syn.scene.apply(LoadEvent::Quad(Box::new(late)));
        let c = FreeCam { pos: [WORLD_UNITS - 3000.0, 9000.0, 6000.0], yaw: 90.0, pitch: -20.0, fov: 70.0 };
        let visible = check(&mut plan, &syn, &s, &view(&c), xy(&c), selection, "a file arrives");
        assert!(visible.contains(&(syn.scene.quads.len() - 1)));
    }
}
