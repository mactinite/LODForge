// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! From a loaded scene and the viewing choices (levels, layers, shading, camera) to the draw
//! list of one frame; shared by the window and the headless renderer.

use std::borrow::Cow;
use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::camera::{ViewParams, aabb_in_frustum};
use crate::lodselect::{self, LodDistances, LodMode};
use crate::mesh::{FileKind, ShapeKind};
use crate::pick::Hit;
use crate::render::{
    DrawShape, Frame, GlobalsGpu, KIND_COLORS, LEVEL_COLORS, LineVertex, PACK_STATICS, PACK_TREES,
    Shading, box_lines,
};
use crate::scene::Scene;
use crate::tunables;
use crate::world::{QuadId, WorldFiles};

/// Which kinds of LOD are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Layers {
    pub terrain: bool,
    pub water: bool,
    pub objects: bool,
    pub tree_billboards: bool,
    pub grass: bool,
    /// Classic tree LOD (`.btt`).
    pub trees: bool,
    /// LODForge Runtime tree impostors (runtime mode).
    #[serde(default = "yes")]
    pub impostors: bool,
    /// LODForge Runtime near-tier tree meshes (runtime mode).
    #[serde(default = "yes")]
    pub tree_meshes: bool,
    /// LODForge Runtime repeated statics (instanced object LOD, runtime mode).
    #[serde(default = "yes")]
    pub statics: bool,
    /// Only shapes flagged as large references.
    pub large_refs_only: bool,
}

impl Default for Layers {
    fn default() -> Self {
        Layers {
            terrain: true,
            water: true,
            objects: true,
            tree_billboards: true,
            grass: true,
            trees: true,
            impostors: true,
            tree_meshes: true,
            statics: true,
            large_refs_only: false,
        }
    }
}

impl Layers {
    pub fn shows(&self, kind: ShapeKind, large_ref: bool) -> bool {
        if self.large_refs_only && !large_ref {
            return false;
        }
        match kind {
            ShapeKind::Terrain => self.terrain,
            ShapeKind::Water => self.water,
            ShapeKind::Object => self.objects,
            ShapeKind::TreeBillboard => self.tree_billboards,
            ShapeKind::Grass => self.grass,
        }
    }

    /// `terrain,objects,trees,...` (names of the fields; `all`). A name that is no layer is an
    /// error: a misspelt layer would otherwise just not be drawn.
    pub fn parse(s: &str) -> Result<Layers, String> {
        let mut l = Layers {
            terrain: false,
            water: false,
            objects: false,
            tree_billboards: false,
            grass: false,
            trees: false,
            impostors: false,
            tree_meshes: false,
            statics: false,
            large_refs_only: false,
        };
        for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            match part.to_ascii_lowercase().as_str() {
                "all" => l = Layers::default(),
                "terrain" => l.terrain = true,
                "water" => l.water = true,
                "objects" => l.objects = true,
                "tree_billboards" | "tree-billboards" | "billboards" => l.tree_billboards = true,
                "grass" => l.grass = true,
                "trees" => l.trees = true,
                "impostors" => l.impostors = true,
                "tree_meshes" | "tree-meshes" => l.tree_meshes = true,
                "statics" => l.statics = true,
                "runtime" => {
                    l.impostors = true;
                    l.tree_meshes = true;
                    l.statics = true;
                }
                "large_refs" | "large-refs" | "largerefs" => l.large_refs_only = true,
                other => return Err(format!("unknown layer {other}: expected all, terrain, water, objects, tree_billboards, grass, trees, impostors, tree_meshes, statics, runtime or large_refs")),
            }
        }
        Ok(l)
    }
}

/// Viewing choices.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewSettings {
    pub mode: LodMode,
    /// Switch distances for the game arrangement (from the profile's SkyrimPrefs.ini when known).
    pub lod_distances: LodDistances,
    pub layers: Layers,
    pub shading: Shading,
    pub normal_maps: bool,
    /// Alpha test threshold forced on every shape (`None`: as the material says).
    pub alpha_override: Option<f32>,
    /// Sun heading (degrees clockwise from north) and elevation above the horizon.
    pub sun_azimuth: f32,
    pub sun_elevation: f32,
    pub ambient: f32,
    /// Outline every drawn block, coloured by level.
    pub grid: bool,
    /// Draw the selected shape's stored bounds.
    pub bounds: bool,
    pub sky: [f32; 3],
    /// Snow / ash LOD materials projected as in game.
    pub snow: bool,
    pub snow_materials: crate::snow::SnowMaterials,
    /// Sky, distance fog, sun / ambient light and water colours of a weather (free camera).
    pub atmosphere: bool,
    pub atmosphere_data: crate::atmosphere::Atmosphere,
    /// Runtime or classic tree / repeated-static LOD (auto: runtime when the output has it).
    #[serde(default)]
    pub lod_source: crate::runtime::LodSource,
    /// The runtime's distance rules (its INI defaults).
    #[serde(default)]
    pub runtime: crate::runtime::RuntimeParams,
}

impl Default for ViewSettings {
    fn default() -> Self {
        ViewSettings {
            mode: LodMode::default(),
            lod_distances: LodDistances::default(),
            layers: Layers::default(),
            shading: Shading::Textured,
            normal_maps: true,
            alpha_override: None,
            sun_azimuth: tunables::SUN_AZIMUTH,
            sun_elevation: tunables::SUN_ELEVATION,
            ambient: tunables::AMBIENT,
            grid: false,
            bounds: true,
            sky: tunables::SKY_COLOR,
            snow: true,
            snow_materials: crate::snow::SnowMaterials::default(),
            atmosphere: true,
            atmosphere_data: crate::atmosphere::Atmosphere::default(),
            lod_source: crate::runtime::LodSource::Auto,
            runtime: crate::runtime::RuntimeParams::default(),
        }
    }
}

fn yes() -> bool {
    true
}

/// A runtime mesh pack's draw. `slot` names the pack ([`crate::render::PACK_TREES`] /
/// [`crate::render::PACK_STATICS`]); `revision` says when the instances last changed (`None`:
/// unknown, upload them every frame).
pub(crate) fn pack_draw<'a>(p: &'a crate::scene::GpuPack, frame: std::borrow::Cow<'a, crate::runtime::PackFrame>, slot: usize, revision: Option<u64>) -> crate::render::PackDraw<'a> {
    crate::render::PackDraw { vbuf: &p.vbuf, ibuf: &p.ibuf, materials: &p.materials_bg, pages: p.pages.iter().map(|t| &t.bind_group).collect(), frame, slot, revision }
}

/// The frame without draws: clear colour and whether the weather's sky is drawn.
pub(crate) fn empty_frame<'a>(s: &ViewSettings, view: &ViewParams) -> Frame<'a> {
    Frame {
        clear: [
            f64::from(s.sky[0]),
            f64::from(s.sky[1]),
            f64::from(s.sky[2]),
            1.0,
        ],
        sky: s.atmosphere && !view.ortho,
        ..Default::default()
    }
}

/// Outline of a drawn block, coloured by its level ("block outlines").
pub(crate) fn grid_outline(q: &crate::scene::GpuQuad, out: &mut Vec<LineVertex>) {
    let [x0, y0, x1, y1] = q.data.quad.rect();
    let z = q.aabb.max[2] + 2.0;
    let c = level_color(q.data.quad.level);
    let p = |x: f32, y: f32| LineVertex {
        pos: [x, y, z],
        color: c,
    };
    out.extend([
        p(x0, y0),
        p(x1, y0),
        p(x1, y0),
        p(x1, y1),
        p(x1, y1),
        p(x0, y1),
        p(x0, y1),
        p(x0, y0),
    ]);
}

/// One shape of a quad as a draw.
pub(crate) fn draw_shape<'a>(q: &'a crate::scene::GpuQuad, sh: &'a crate::scene::GpuShape) -> DrawShape<'a> {
    DrawShape {
        vbuf: &q.vbuf,
        ibuf: &q.ibuf,
        materials: &q.materials_bg,
        textures: &sh.textures.bind_group,
        indices: sh.indices.clone(),
        material_index: sh.material_index,
        blend: sh.blend,
        double_sided: sh.double_sided,
    }
}

/// What groups the draws: blended last, double-sided after single-sided, then by texture bind
/// group and vertex buffer (fewer rebinds).
pub(crate) fn draw_order(d: &DrawShape<'_>) -> (bool, bool, usize, usize) {
    (
        d.blend,
        d.double_sided,
        d.textures as *const _ as usize,
        d.vbuf as *const _ as usize,
    )
}

/// The distance slider scales the runtime's distances as it scales the level switches.
pub(crate) fn distance_mult(s: &ViewSettings) -> f32 {
    match s.mode {
        LodMode::Game { distance_mult } => distance_mult,
        LodMode::Single(_) => 1.0,
    }
}

/// The selected shape as a wireframe, with its stored bounds as boxes.
pub(crate) fn selection_overlay<'a>(scene: &'a Scene, s: &ViewSettings, selection: Option<Hit>, frame: &mut Frame<'a>) {
    if let Some(h) = selection {
        if let Some(q) = scene.quads.get(h.quad) {
            if let Some(sh) = q.shapes.get(h.shape) {
                frame.wire.push(DrawShape {
                    vbuf: &q.vbuf,
                    ibuf: &q.ibuf,
                    materials: &q.materials_bg,
                    textures: &sh.textures.bind_group,
                    indices: sh.indices.clone(),
                    material_index: sh.material_index,
                    blend: false,
                    double_sided: true,
                });
                if s.bounds {
                    box_lines(
                        sh.aabb.min,
                        sh.aabb.max,
                        tunables::BOUNDS_COLOR,
                        &mut frame.overlay,
                    );
                    if let Some(mb) = q.data.shapes.get(sh.cpu).and_then(|c| c.multibound) {
                        box_lines(mb.min, mb.max, tunables::MULTIBOUND_COLOR, &mut frame.overlay);
                    }
                }
            }
        }
    }
}

/// The shader constants of a frame.
pub(crate) fn globals(scene: &Scene, s: &ViewSettings, view: &ViewParams) -> GlobalsGpu {
    let mult = distance_mult(s);
    let (sa, ca) = s.sun_azimuth.to_radians().sin_cos();
    let (se, ce) = s.sun_elevation.to_radians().sin_cos();
    GlobalsGpu {
        view_proj: view.view_proj().to_cols_array_2d(),
        cam_pos: [
            view.eye.x,
            view.eye.y,
            view.eye.z,
            if view.ortho { 1.0 } else { 0.0 },
        ],
        sun_dir: [sa * ce, ca * ce, se, s.ambient],
        params: [
            s.shading.index(),
            if s.normal_maps { 1.0 } else { 0.0 },
            s.alpha_override.unwrap_or(-1.0),
            if s.snow { 1.0 } else { 0.0 },
        ],
        level_colors: LEVEL_COLORS,
        kind_colors: KIND_COLORS,
        snow: s.snow_materials.gpu(),
        inv_view_proj: view.view_proj().inverse().to_cols_array_2d(),
        atmo: s.atmosphere_data.gpu(),
        atmo_on: [if s.atmosphere && !view.ortho { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
        rt: s.runtime.gpu(
            &s.lod_distances,
            mult,
            scene.runtime.as_ref().is_some_and(|r| r.tree_pack.is_some()),
            !view.ortho,
        ),
    }
}

/// Scene quad indices to draw for the camera's (x, y): terrain and object blocks of the levels
/// the mode selects.
pub fn visible_quads(
    scene: &Scene,
    world: &WorldFiles,
    mode: LodMode,
    distances: &LodDistances,
    cam_xy: [f32; 2],
) -> Vec<usize> {
    let sw = world.grid_origin();
    let mut out = Vec::new();
    for (present, kind) in [
        (&scene.present_terrain, FileKind::Terrain),
        (&scene.present_objects, FileKind::Objects),
    ] {
        if present.is_empty() {
            continue;
        }
        let top = present.iter().map(|q| q.level).max().unwrap_or(32);
        let all: HashSet<QuadId> = present.iter().copied().collect();
        for q in lodselect::visible(mode, distances, cam_xy, &all, sw, top) {
            if let Some(&i) = scene.by_id.get(&(q, kind)) {
                out.push(i);
            }
        }
    }
    out
}

/// Draw statistics of a frame.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameStats {
    pub quads: usize,
    pub shapes: usize,
    pub triangles: usize,
    pub trees: u32,
    /// Runtime: mesh-tier trees and repeated statics drawn this frame.
    pub tree_meshes: u32,
    pub statics: u32,
}

fn level_color(level: i32) -> [u8; 4] {
    let c = LEVEL_COLORS[match level {
        4 => 0,
        8 => 1,
        16 => 2,
        _ => 3,
    }];
    [
        (c[0] * 255.0) as u8,
        (c[1] * 255.0) as u8,
        (c[2] * 255.0) as u8,
        tunables::GRID_ALPHA,
    ]
}

/// Builds the frame: frustum-culled shapes of the visible quads, the tree instances, grid and
/// selection overlays, and the shader constants. Everything is worked out anew on each call:
/// the headless renderer draws one frame this way, and the window's retained
/// [`crate::frameplan::FramePlan`] is tested to produce the same frame.
pub fn build_frame<'a>(
    scene: &'a Scene,
    visible: &[usize],
    s: &ViewSettings,
    view: &ViewParams,
    selection: Option<Hit>,
) -> (Frame<'a>, GlobalsGpu, FrameStats) {
    let planes = view.frustum();
    let mut frame = empty_frame(s, view);
    let mut stats = FrameStats::default();
    for &qi in visible {
        let q = &scene.quads[qi];
        if !aabb_in_frustum(&planes, q.aabb.min, q.aabb.max) {
            continue;
        }
        stats.quads += 1;
        if s.grid && !q.aabb.is_empty() {
            grid_outline(q, &mut frame.overlay);
        }
        for sh in &q.shapes {
            if !s.layers.shows(sh.kind, sh.large_ref)
                || sh.triangles == 0
                || !aabb_in_frustum(&planes, sh.aabb.min, sh.aabb.max)
            {
                continue;
            }
            stats.shapes += 1;
            stats.triangles += sh.triangles as usize;
            frame.shapes.push(draw_shape(q, sh));
        }
    }
    // Fewer texture rebinds: group by texture bind group.
    frame.shapes.sort_by_key(draw_order);
    if s.layers.trees && !s.layers.large_refs_only {
        if let Some(t) = &scene.trees {
            // The game draws tree LOD (`.btt`) only with the LOD4 blocks: where a block shows
            // LOD8 or coarser, its trees are gone (they live in object LOD there, if anywhere).
            let lod4: HashSet<QuadId> = visible.iter().map(|&i| scene.quads[i].data.quad).filter(|q| q.level == 4).collect();
            let ranges: Vec<std::ops::Range<u32>> = t.blocks.iter().filter(|(q, r)| !r.is_empty() && lod4.contains(q)).map(|(_, r)| r.clone()).collect();
            if !ranges.is_empty() {
                stats.trees = ranges.iter().map(|r| r.end - r.start).sum();
                frame.trees = Some((&t.buffer, ranges, &t.atlas.bind_group));
            }
        }
    }
    let mult = distance_mult(s);
    let runtime_on = s.lod_source.runtime(scene.runtime.is_some());
    if let (true, Some(rt)) = (runtime_on, &scene.runtime) {
        let cam = view.eye;
        let mesh_tier = s.layers.tree_meshes && rt.tree_pack.is_some() && !view.ortho;
        if s.layers.impostors && !s.layers.large_refs_only {
            if let Some(t) = &rt.impostors {
                if t.count > 0 {
                    frame.impostors = Some((&t.buffer, t.pages.iter().map(|(r, bg)| (r.clone(), &bg.bind_group)).collect()));
                    stats.trees += t.count;
                }
            }
        }
        if let (true, Some(p)) = (mesh_tier, &rt.tree_pack) {
            let end = s.runtime.mesh_end(&s.lod_distances, mult);
            let f = crate::runtime::select_tree_meshes(&rt.trees, &p.meshes, &p.bounds, cam, &planes, end, s.runtime.mesh_tier_band);
            stats.tree_meshes = f.instances.len() as u32;
            stats.triangles += f.triangles as usize;
            frame.packs.push(pack_draw(p, Cow::Owned(f), PACK_TREES, None));
        }
        if let (true, Some(p)) = (s.layers.statics && s.layers.objects, &rt.static_pack) {
            let f = crate::runtime::select_statics(&rt.statics, &p.meshes, cam, &planes, s.mode, &s.lod_distances, s.runtime.static_band, s.layers.large_refs_only);
            stats.statics = f.instances.len() as u32;
            stats.triangles += f.triangles as usize;
            frame.packs.push(pack_draw(p, Cow::Owned(f), PACK_STATICS, None));
        }
    }
    selection_overlay(scene, s, selection, &mut frame);
    (frame, globals(scene, s, view), stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_parsing() {
        let l = Layers::parse("terrain, trees").unwrap();
        assert!(l.terrain && l.trees && !l.objects);
        assert!(l.shows(ShapeKind::Terrain, false) && !l.shows(ShapeKind::Object, false));
        assert!(Layers::parse("terain").is_err());
        let l = Layers::parse("all,large_refs").unwrap();
        assert!(
            l.large_refs_only
                && l.shows(ShapeKind::Object, true)
                && !l.shows(ShapeKind::Object, false)
        );
    }
}
