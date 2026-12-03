//! The object LOD builder (docs/re/object-lod-spec.md 2, 3.3): references placed by their
//! transform into block-local, level-scaled coordinates, grouped by [`Material`] into one shape
//! per material, split before 65,535 vertices or triangles, with one triangle range per cell at
//! LOD4 (segments) and a single range above.
//!
//! The chunk accumulation (transform each part, copy only the vertices its surviving triangles
//! use, one index list per cell, split at the index limit) follows AnvilLOD
//! `AnvilLOD.Meshes/BtoBuilder.cs` (Copyright (c) 2026 CageTV, GPL-3.0-only, commit 606eece).
//! Modified: the material key, the shape names and the HD / passthru rules come from
//! [`crate::material`] (AnvilLOD's "HD at LOD4 only" rule and NiAlphaProperty are not used), the
//! export file is the input instead of plugin records, the terrain test and the LOD inset are
//! left out (hidden-face removal is stage B2.3), and the NIF is assembled by [`crate::bto`].

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use lodforge_btr::once_map::OnceMap;
use lodforge_nif::{Nif, Segment};
use rayon::prelude::*;

use crate::atlas_map::AtlasMap;
use crate::export::{Dialect, ExportFile, StaticRef};
use crate::flat::FlatList;
use crate::grid::{LEVELS, LodGrid, Quad};
use crate::hidden::{CornerDepths, HiddenRule, Samples, Terrain, TerrainKind, TerrainView};
use crate::material::{Context, HdRules, Material, MaterialClass, is_passthru_model};
use crate::mesh::{LodMesh, MeshPart, ShaderSource};
use crate::refs::{self, Buckets};
use crate::sidefiles::{AltTextures, VcList, VcVerdict};
use crate::stats::Stats;
use crate::transform::{Mat3, Xform, normalize};

/// Largest vertex / triangle count of one `BSTriShape` (u16 counts and indices).
pub const MAX_PER_SHAPE: usize = u16::MAX as usize;

/// Triangle ranges of a LOD4 shape: one per cell of the 4 x 4 block (spec 3.3).
const LOD4_SEGMENTS: usize = 16;

/// Build options; [`Options::from_export`] derives them from the header keys of a DynDOLOD
/// export and from xLODGen's documented defaults.
#[derive(Clone)]
pub struct Options<'a> {
    pub dialect: Dialect,
    pub hd: HdRules,
    /// `PassThruMeshMask` entries, lower case.
    pub passthru_masks: Vec<String>,
    /// `IgnoreTranslation` LOD meshes, lower case.
    pub ignore_translation: Vec<String>,
    /// Build LOD32 files (`Level32`).
    pub level32: bool,
    /// `RemoveUnseenFaces`: drop the triangles [`Options::hidden_rule`] finds hidden under
    /// [`Options::terrain`]; without a terrain source nothing is removed.
    pub remove_unseen_faces: bool,
    pub hidden_rule: HiddenRule,
    pub terrain: Option<Arc<Terrain<'a>>>,
    pub alt_textures: AltTextures,
    pub vc: VcList,
    pub flat: FlatList,
    /// Grass LOD inputs (LOD4 only); `None` for no grass.
    pub grass: Option<Arc<crate::grass::GrassInputs>>,
    /// Rasterize the LOD4 shapes into the object height map (`CreateHeightMap`).
    pub height_map: bool,
    /// `AtlasTolerance`: a shape is remapped into its atlas tile when every UV lies within
    /// `[-tolerance, 1 + tolerance]` (spec 5).
    pub atlas_tolerance: f32,
    /// Re-cut tiled shapes along integer UV lines so they fit a mini-atlas tile (10-column
    /// rows); shapes named `noreuv` are exempt. Off by default: LODGen leaves such shapes on
    /// their own texture and asks DynDOLOD for a tiled mini atlas instead (`MiniAtlasExport`,
    /// spec 7.4), which `lodforge_dyndolod::sidefiles::mini_atlas_requests` reproduces.
    pub reuv: bool,
    /// A shape remapped into an atlas tile whose UVs leave 0..1 (by up to `atlas_tolerance`) is
    /// re-cut at the tile edges first, so every piece samples its own tile instead of reaching
    /// into the neighbouring tiles on the page. LODGen remaps such shapes as they are.
    pub recut_overshoot: bool,
    /// Instanced object LOD for the LODForge Runtime (`crate::instancing`); `None` merges every
    /// reference as before.
    pub instancing: Option<crate::instancing::Instancing>,
}

/// UV slack a shape may have past its atlas tile without being re-cut (half a texel of a
/// 256-px tile).
pub const ATLAS_UV_SLACK: f32 = 0.002;

impl Default for Options<'_> {
    fn default() -> Self {
        Options {
            dialect: Dialect::default(),
            hd: HdRules::default(),
            passthru_masks: Vec::new(),
            ignore_translation: Vec::new(),
            level32: false,
            remove_unseen_faces: false,
            hidden_rule: DEFAULT_HIDDEN_RULE,
            terrain: None,
            alt_textures: AltTextures::default(),
            vc: VcList::default(),
            flat: FlatList::default(),
            atlas_tolerance: 0.5,
            reuv: false,
            recut_overshoot: true,
            grass: None,
            height_map: false,
            instancing: None,
        }
    }
}

/// The hidden-face rule settled on the golden files (spec section 12.1): the terrain LOD mesh
/// of the quad being built, a triangle is hidden when each of its three corners is below it or
/// outside it, no margin; triangles entirely under the cell water are dropped too.
pub const DEFAULT_HIDDEN_RULE: HiddenRule = HiddenRule { terrain: TerrainKind::Btr, samples: Samples::Vertices, shift: 0.0, water: true, outside_hidden: false };

impl<'a> Options<'a> {
    /// How an instance of `r` with `mesh` (model `model_l`, lower case) at LOD `level` must be
    /// drawn to match its merged `.bto` shapes: the reference's AltTextures per part (diffuse,
    /// normal; `None` without entries) and per part the LOD material class ([`PART_SNOW`] ...,
    /// HD by the same rule as the shape names) with [`PART_WHITEN`] for parts the VC side file
    /// whitens (empty: all plain, colours as stored).
    ///
    /// [`PART_SNOW`]: crate::instancing::PART_SNOW
    /// [`PART_WHITEN`]: crate::instancing::PART_WHITEN
    #[allow(clippy::type_complexity)]
    pub fn instance_variant(&self, r: &StaticRef, level: i32, model_l: &str, mesh: &LodMesh) -> (Option<Vec<(String, String)>>, Vec<u8>) {
        let alt: Vec<Option<&[String]>> = mesh.parts.iter().map(|p| self.alt_textures.textures_for(&r.ref_id, p.index, &p.name)).collect();
        let alt_textures = alt.iter().any(Option::is_some).then(|| {
            mesh.parts
                .iter()
                .zip(&alt)
                .map(|(p, a)| {
                    let t = a.unwrap_or(&p.textures[..]);
                    (t.first().cloned().unwrap_or_default(), t.get(1).cloned().unwrap_or_default())
                })
                .collect()
        });
        let class = MaterialClass::parse(r.material());
        let part_classes: Vec<u8> = if class.is_snow_or_ash() {
            let passthru = is_passthru_model(model_l, &self.passthru_masks);
            let model_hd = self.hd.mesh_masks.iter().any(|m| model_l.contains(m.as_str()));
            let ctx = Context { class: class.clone(), large_ref: r.is_large_ref(), level, passthru, hd: &self.hd, model_hd };
            mesh.parts
                .iter()
                .zip(&alt)
                .map(|(p, a)| {
                    let hd = crate::material::is_hd(&ctx, a.unwrap_or(&p.textures[..]));
                    match (class == MaterialClass::Snow, hd) {
                        (true, false) => crate::instancing::PART_SNOW,
                        (true, true) => crate::instancing::PART_SNOW_HD,
                        (false, false) => crate::instancing::PART_ASH,
                        (false, true) => crate::instancing::PART_ASH_HD,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let whiten: Vec<bool> = mesh.parts.iter().map(|p| p.colors.is_some() && self.vc.verdict(&r.full_model, &p.name) == VcVerdict::White).collect();
        let part_classes = if whiten.iter().any(|&w| w) {
            (0..mesh.parts.len()).map(|i| part_classes.get(i).copied().unwrap_or(crate::instancing::PART_PLAIN) | if whiten[i] { crate::instancing::PART_WHITEN } else { 0 }).collect()
        } else {
            part_classes
        };
        (alt_textures, part_classes)
    }

    pub fn from_export(e: &ExportFile) -> Options<'a> {
        let lower = |v: Vec<&str>| v.into_iter().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect::<Vec<_>>();
        match e.dialect {
            Dialect::XLodgen => Options {
                dialect: e.dialect,
                hd: HdRules { enabled: true, exact: e.hd_textures.iter().filter(|t| !t.ends_with("_n.dds")).cloned().collect(), is_hd: Vec::new(), mesh_masks: Vec::new() },
                passthru_masks: Vec::new(),
                ignore_translation: e.ignore_translation.clone(),
                level32: false,
                remove_unseen_faces: true,
                flat: e.flat_textures.iter().fold(FlatList::default(), |mut l, line| {
                    l.push_line(line);
                    l
                }),
                atlas_tolerance: e.atlas_tolerance,
                reuv: false,
                grass: None,
                height_map: false,
                ..Default::default()
            },
            Dialect::Dyndolod => Options {
                dialect: e.dialect,
                hd: HdRules { enabled: e.flag("UseHDFlag", true), exact: Vec::new(), is_hd: lower(e.settings_all("IsHDTextureMask")), mesh_masks: lower(e.settings_all("IsHDMeshMask")) },
                passthru_masks: lower(e.settings_all("PassThruMeshMask")),
                ignore_translation: e.ignore_translation.clone(),
                level32: e.flag("Level32", false),
                height_map: e.flag("CreateHeightMap", false),
                remove_unseen_faces: e.flag("RemoveUnseenFaces", true),
                // `RemoveUnseenZShift` is the margin of the test (10 in DynDOLOD exports; the
                // DynDOLOD golden keeps 83,000 triangles a zero margin would drop).
                hidden_rule: HiddenRule { shift: e.number("RemoveUnseenZShift").unwrap_or(0.0), ..DEFAULT_HIDDEN_RULE },
                atlas_tolerance: e.atlas_tolerance,
                reuv: false,
                grass: None,
                ..Default::default()
            },
        }
    }

    /// The levels to build: 4, 8, 16 and, with `level32`, 32.
    pub fn levels(&self) -> Vec<i32> {
        LEVELS.iter().copied().filter(|&l| l != 32 || self.level32).collect()
    }
}

/// One built file.
pub struct BuiltQuad {
    pub quad: Quad,
    pub nif: Nif,
    pub shapes: usize,
    pub triangles: usize,
    pub vertices: usize,
    /// The object height map cells this LOD4 quad's shapes raise (`Options::height_map`).
    pub heights: Option<crate::heightmap::Cells>,
    /// Placements left out of the merged shapes for the runtime to draw instanced
    /// ([`Options::instancing`]).
    pub instances: Vec<crate::instancing::Instance>,
}

/// The builder of one worldspace / season.
pub struct ObjectLod<'a> {
    pub export: &'a ExportFile,
    pub atlas: &'a AtlasMap,
    pub opts: Options<'a>,
    pub grid: LodGrid,
    pub stats: Stats,
    pub buckets: Buckets,
    /// Model path (lower case) -> the model, `None` when missing or unreadable.
    meshes: HashMap<String, Option<Arc<LodMesh>>>,
    /// Placement recipes by variant of a model part, worked out once ([`ObjectLod::resolve_part`]).
    recipes: OnceMap<RecipeKey, Arc<Recipe<'a>>>,
    /// Import warnings (one line each) and the paths that could not be read.
    pub warnings: Vec<String>,
    pub missing_models: Vec<String>,
    /// `FlatLODLevelLODFlag`: billboards get `LOD_Objects` from this level index on (1 = LOD4,
    /// 2 = LOD8, 3 = LOD16; 0 = never).
    flat_lod_flag: usize,
    /// `Crown / Trunk / FlatTrunk Brightness R/G/B`: multipliers of the vertex colours of 3D tree
    /// LOD shapes named so (spec 3.2).
    brightness: [[f32; 3]; 3],
}

/// What makes a merged shape coloured (see the vertex-colour note in `ObjectLod::build_quad`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorRule {
    /// Some part has a vertex whose RGB is not white.
    AnyColor,
    /// Some part has a colour array at all.
    AnyArray,
}

impl<'a> ObjectLod<'a> {
    /// Buckets the references and loads every LOD model the built levels name through `read`
    /// (a Data-relative path, lower case, `meshes\...`).
    pub fn new(export: &'a ExportFile, atlas: &'a AtlasMap, opts: Options<'a>, grid: LodGrid, read: &(dyn Fn(&str) -> Option<Vec<u8>> + Sync)) -> ObjectLod<'a> {
        let levels = opts.levels();
        let buckets = refs::bucket(export, &grid, &levels);
        let mut wanted: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for refs in buckets.quads.values() {
            for &i in refs {
                for (k, &level) in LEVELS.iter().enumerate() {
                    if !levels.contains(&level) {
                        continue;
                    }
                    if let Some(m) = export.statics[i].model(k) {
                        let l = m.to_ascii_lowercase().replace('/', "\\");
                        if !l.ends_with(".dds") && seen.insert(l.clone()) {
                            wanted.push(l);
                        }
                    }
                }
            }
        }
        // `IgnoreTranslation` (spec 2.2, open question 7): the listed mesh's own node and shape
        // transforms are ignored (vertices as stored); the reference transform applies as usual.
        // Settled on the golden Solitude quad: the other readings (dropping the reference's
        // translation or its whole transform) put the listed meshes at the world origin.
        let loaded: Vec<(String, Option<Arc<LodMesh>>, Vec<String>, bool)> = wanted
            .par_iter()
            .map(|p| match read(p) {
                Some(bytes) => match crate::mesh::import_with(p, &bytes, !opts.ignore_translation.iter().any(|m| m == p)) {
                    Ok(m) => {
                        let w = m.warnings.clone();
                        (p.clone(), Some(Arc::new(m)), w, false)
                    }
                    Err(e) => (p.clone(), None, vec![format!("{p}: {e}")], true),
                },
                None => (p.clone(), None, Vec::new(), true),
            })
            .collect();
        let mut meshes = HashMap::with_capacity(loaded.len());
        let mut warnings = Vec::new();
        let mut missing_models = Vec::new();
        for (p, m, w, missing) in loaded {
            warnings.extend(w);
            if missing {
                missing_models.push(p.clone());
            }
            meshes.insert(p, m);
        }
        missing_models.sort();
        let flat_lod_flag = export.number("FlatLODLevelLODFlag").unwrap_or(0.0).max(0.0) as usize;
        let brightness = ["Crown", "Trunk", "FlatTrunk"].map(|n| ["R", "G", "B"].map(|c| export.number(&format!("{n}Brightness{c}")).or_else(|| export.number(&format!("{n}Brightness"))).unwrap_or(1.0).clamp(0.0, 1.0)));
        ObjectLod { export, atlas, opts, grid, stats: Stats::default(), buckets, meshes, recipes: OnceMap::new(), warnings, missing_models, flat_lod_flag, brightness }
    }

    pub fn levels(&self) -> Vec<i32> {
        self.opts.levels()
    }

    /// Every quad with at least one reference, in (level, x, y) order.
    pub fn quads(&self) -> Vec<Quad> {
        self.buckets.quads.keys().copied().collect()
    }

    /// Whether a quad of a season export is a copy of the default season (spec 1.4).
    pub fn season_copy(&self, q: &Quad) -> bool {
        refs::is_season_copy(self.export, q)
    }

    pub fn mesh(&self, model: &str) -> Option<&Arc<LodMesh>> {
        self.meshes.get(&model.to_ascii_lowercase().replace('/', "\\")).and_then(|m| m.as_ref())
    }

    /// Builds the given quads in parallel; quads that end up without geometry are left out.
    pub fn build_level(&self, quads: &[Quad]) -> Vec<BuiltQuad> {
        quads.par_iter().filter_map(|q| self.build_quad(q)).collect()
    }

    /// Builds one quad.
    pub fn build_quad(&self, q: &Quad) -> Option<BuiltQuad> {
        let refs = self.buckets.quads.get(q)?;
        let k = crate::grid::level_index(q.level);
        let origin = q.origin();
        let inv = 1.0 / q.level as f32;
        let segments = if q.level == 4 { LOD4_SEGMENTS } else { 1 };
        let mut chunker = Chunker::new(origin, inv, segments);
        // The grass cache is read before any geometry is placed.
        let grass_cells = self.load_grass(q);
        let (mut placed, mut missing, mut billboards, mut billboards_missing, mut alt_used, mut total_tris, mut culled) = (0usize, 0usize, 0usize, 0usize, 0usize, 0usize, 0usize);
        let (mut atlased, mut reuv_parts, mut vc_white, mut overshoot_parts) = (0usize, 0usize, 0usize, 0usize);
        let view = if self.opts.remove_unseen_faces { self.opts.terrain.as_deref().map(|t| t.view(q)) } else { None };
        let rule = self.opts.hidden_rule;
        // Runtime instancing: references the runtime draws leave the merged shapes.
        let routes: Option<Vec<crate::instancing::Route>> = self.opts.instancing.as_ref().map(|inst| {
            let list: Vec<&StaticRef> = refs.iter().map(|&ri| &self.export.statics[ri]).collect();
            inst.plan(&list, k, |r, m| {
                (!inst.alt_textures && self.opts.alt_textures.has_ref(&r.ref_id)) || (!inst.vc_whiten && self.mesh(m).is_some_and(|mesh| mesh.parts.iter().any(|p| p.colors.is_some() && self.opts.vc.verdict(&r.full_model, &p.name) == VcVerdict::White)))
            })
        });
        let mut instances: Vec<crate::instancing::Instance> = Vec::new();
        for (n, &ri) in refs.iter().enumerate() {
            let r: &StaticRef = &self.export.statics[ri];
            let Some(model) = r.model(k) else { continue };
            match routes.as_ref().map(|v| v[n]) {
                Some(crate::instancing::Route::Drop) => {
                    Stats::add(&self.stats.runtime_dropped, 1);
                    continue;
                }
                Some(crate::instancing::Route::Instance) => {
                    let model_l = model.to_ascii_lowercase().replace('/', "\\");
                    // A model that is missing or has no geometry draws nothing either way.
                    if let Some(mesh) = self.mesh(&model_l).filter(|m| !m.parts.is_empty()) {
                        Stats::add(&self.stats.instanced, 1);
                        let runtime_ref = self.opts.instancing.as_ref().is_some_and(|i| i.is_runtime_ref(r));
                        let (alt_textures, part_classes) = self.opts.instance_variant(r, q.level, &model_l, mesh);
                        instances.push(crate::instancing::Instance { ref_id: r.ref_id.clone(), model: model_l, position: [r.x, r.y, r.z], rotation_deg: [r.rot_x, r.rot_y, r.rot_z], scale: r.scale, runtime_ref, large_ref: r.is_large_ref(), alt_textures, part_classes, full_model: r.full_model.clone(), base_edid: r.static_name.clone(), full_alt: self.opts.alt_textures.full_model_entries(&r.ref_id) });
                        placed += 1;
                    } else {
                        missing += 1;
                    }
                    continue;
                }
                _ => {}
            }
            let model_l = model.to_ascii_lowercase().replace('/', "\\");
            if model_l.ends_with(".dds") {
                // A tree billboard (spec 6.1, `billboard`): one shape of two crossed quads.
                match self.opts.flat.get(&model_l) {
                    Some(ft) => {
                        billboards += 1;
                        let seg = if q.level == 4 { q.segment_of(r.cell()) } else { 0 };
                        let lod_flag = self.flat_lod_flag > 0 && crate::grid::level_index(q.level) + 1 >= self.flat_lod_flag;
                        let b = crate::billboard::build(r, ft, &model_l, self.atlas, lod_flag);
                        let key = b.material.key.clone();
                        culled += chunker.add(&key, || b.material, ColorRule::AnyArray, &Geometry::of(&b.part, b.part.colors.as_deref()), &Xform::IDENTITY, &Mat3::IDENTITY, seg, view.as_ref().map(|v| (v, &rule)), None);
                        total_tris += b.part.triangles.len();
                    }
                    None => billboards_missing += 1,
                }
                continue;
            }
            let Some(mesh) = self.mesh(&model_l) else {
                missing += 1;
                continue;
            };
            if mesh.parts.is_empty() {
                continue;
            }
            placed += 1;
            let xform = Xform::reference([r.x, r.y, r.z], [r.rot_x, r.rot_y, r.rot_z], r.scale);
            let rot = xform.rotation_only();
            let class = MaterialClass::parse(r.material());
            let passthru = class == MaterialClass::PassThru || is_passthru_model(&model_l, &self.opts.passthru_masks);
            let model_hd = self.opts.hd.mesh_masks.iter().any(|m| model_l.contains(m.as_str()));
            let ctx = Context { class: class.clone(), large_ref: r.is_large_ref(), level: q.level, passthru, hd: &self.opts.hd, model_hd };
            let seg = if q.level == 4 { q.segment_of(r.cell()) } else { 0 };
            for (pi, part) in mesh.parts.iter().enumerate() {
                let alt = self.opts.alt_textures.textures_for(&r.ref_id, part.index, &part.name);
                if alt.is_some() {
                    alt_used += 1;
                }
                let textures = alt.unwrap_or(&part.textures[..]);
                // Everything about the part that does not depend on where the reference stands
                // (the prepared geometry, the atlas remap, the material, the colours) is worked
                // out once per variant of the part and kept (`resolve_part`).
                let whiten = part.colors.is_some() && self.opts.vc.verdict(&r.full_model, &part.name) == VcVerdict::White;
                let key = RecipeKey { mesh: Arc::as_ptr(mesh) as usize, part: pi, alt: alt.map_or(0, |a| a.as_ptr() as usize), class: class.clone(), large_ref: ctx.large_ref, level: q.level, whiten };
                let recipe = self.recipes.get_or_init(&key, || Arc::new(self.resolve_part(&model_l, part, textures, &ctx, whiten)));
                // From here on `part` is the prepared part (re-cut or shifted) when there is one.
                let part: &MeshPart = recipe.part.as_ref().unwrap_or(part);
                let remap = recipe.remap.as_ref();
                reuv_parts += usize::from(recipe.reuv);
                overshoot_parts += usize::from(recipe.overshoot);
                if recipe.repeat_tiled {
                    Stats::add(&self.stats.repeat_tiled_parts, 1);
                }
                if page_uv_trace()
                    && let Some(m) = remap
                {
                    let out: Vec<[f32; 2]> = part.uvs.iter().map(|uv| m.apply(*uv)).filter(|p| p[0] < -0.001 || p[0] > 1.001 || p[1] < -0.001 || p[1] > 1.001).collect();
                    if !out.is_empty() {
                        let (lo, hi) = part.uvs.iter().fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), p| ([lo[0].min(p[0]), lo[1].min(p[1])], [hi[0].max(p[0]), hi[1].max(p[1])]));
                        eprintln!("page-uv-trace\t{model_l}\t{}\t{}\trows {:?}\tuv {lo:?}..{hi:?}\tout {}", part.name, textures[0], m.rows.iter().map(|r| (&r.key, r.scale)).collect::<Vec<_>>(), out.len());
                    }
                }
                let row = remap.map(|r| r.last());
                if row.is_some() {
                    atlased += 1;
                }
                if let Some(t) = trace_model()
                    && model_l.contains(t)
                {
                    eprintln!(
                        "model-trace	level {}	{}	{model_l}	part {pi} {}	{}	{} tris ({} as loaded)	reuv {} overshoot {} repeat_tiled {}	rows {:?}",
                        q.level,
                        r.ref_id,
                        part.name,
                        textures[0],
                        part.triangles.len(),
                        mesh.parts[pi].triangles.len(),
                        recipe.reuv,
                        recipe.overshoot,
                        recipe.repeat_tiled,
                        remap.map(|m| m.rows.iter().map(|r| (r.key.clone(), r.scale)).collect::<Vec<_>>())
                    );
                }
                vc_white += usize::from(whiten);
                let source: &MeshPart = part;
                let colors: Option<&[[u8; 4]]> = match &recipe.colors {
                    ColorPolicy::Own => part.colors.as_deref(),
                    ColorPolicy::Replaced(c) => Some(c),
                    ColorPolicy::Stripped => None,
                };
                let material = &recipe.material;
                if trace_colors() {
                    // Per part: the source colour array (before whitening), the VC verdict, the
                    // source shader's vertex-colour / vertex-alpha bits, our decision.
                    let src = source.colors.as_ref();
                    let non_white = src.map(|c| c.iter().filter(|c| c[0] != 255 || c[1] != 255 || c[2] != 255).count()).unwrap_or(0);
                    let (amin, amax) = src.map(|c| c.iter().fold((255u8, 0u8), |(lo, hi), v| (lo.min(v[3]), hi.max(v[3])))).unwrap_or((0, 0));
                    let (f1, f2) = match &source.shader {
                        crate::mesh::ShaderSource::Lighting(l) => (l.flags1, l.flags2),
                        crate::mesh::ShaderSource::Effect(e) => (e.flags1, e.flags2),
                    };
                    let n = part.positions.len();
                    let sample = |i: usize| {
                        let i = i.min(n.saturating_sub(1));
                        let w = xform.apply(part.positions[i]);
                        let c = source.colors.as_ref().map_or("-".to_string(), |c| format!("{},{},{},{}", c[i][0], c[i][1], c[i][2], c[i][3]));
                        format!("{:.3},{:.3},{:.3}/{c}", w[0], w[1], w[2])
                    };
                    // With LODFORGE_TRACE_GOLDEN=<objects dir>: the golden's colour kind at every
                    // vertex of the part (none / white / walpha / rgb / miss), majority shape name.
                    let gold = std::env::var_os("LODFORGE_TRACE_GOLDEN").map(|dir| {
                        let map = golden_map(std::path::Path::new(&dir), &format!("{}.{}.{}.{}.bto", self.export.worldspace, q.level, q.x, q.y));
                        let mut counts = [0usize; 5];
                        let mut names: HashMap<&str, usize> = HashMap::new();
                        for p in &part.positions {
                            let w = xform.apply(*p);
                            match golden_lookup(&map, w) {
                                Some((name, c)) => {
                                    *names.entry(name).or_default() += 1;
                                    counts[match c {
                                        None => 0,
                                        Some([255, 255, 255, 255]) => 1,
                                        Some([255, 255, 255, _]) => 2,
                                        Some(_) => 3,
                                    }] += 1;
                                }
                                None => counts[4] += 1,
                            }
                        }
                        let top = names.iter().max_by_key(|(_, n)| **n).map(|(k, _)| k.to_string()).unwrap_or_default();
                        format!("\tgold=none:{},white:{},walpha:{},rgb:{},miss:{}\tgshape={}", counts[0], counts[1], counts[2], counts[3], counts[4], top)
                    });
                    eprintln!(
                        "trace-colors\t{}.{}.{}\t{}\t{}\t{:?}\tlegacy={}\tsrc={}\tnon_white={}/{}\talpha={}..{}\tvc={:?}\tvcol={}\tvalpha={}\tclass={:?}\t{}\tcol={}\ttex={}\tverts={}\ttris={}\tpage={}\tp0={}\tp1={}\tp2={}{}",
                        q.level, q.x, q.y, r.ref_id, model_l, source.name, source.legacy, src.is_some(), non_white, src.map_or(0, Vec::len), amin, amax,
                        self.opts.vc.verdict(&r.full_model, &source.name), f2 & 0x20 != 0, f1 & 0x8 != 0, class, material.name, colors.is_some(), textures[0],
                        n, part.triangles.len(), row.map_or("own", |_| "atlas"), sample(0), sample(n / 2), sample(n.saturating_sub(1)), format!("{}	key={}", gold.unwrap_or_default(), material.key)
                    );
                }
                culled += chunker.add(&material.key, || material.clone(), recipe.rule, &Geometry::of(part, colors), &xform, &rot, seg, view.as_ref().map(|v| (v, &rule)), remap);
                total_tris += part.triangles.len();
            }
        }
        // Grass LOD (spec 6.2, `grass`): the cache instances of the quad's cells, one shape list
        // filled cell by cell, one segment per shape, split at the vertex limit.
        if let Some(g) = self.opts.grass.as_ref().filter(|_| q.level == 4) {
            let (mut grass_count, mut unmapped) = (0usize, 0usize);
            for cell in &grass_cells {
                for (gt, insts) in cell {
                    grass_count += insts.len();
                    if gt.billboard_1.is_empty() {
                        unmapped += insts.len();
                        continue;
                    }
                    crate::grass::for_each_quad(g, self.atlas, gt, insts, |quad| {
                        let tris = &crate::grass::QUAD_TRIANGLES;
                        let (normals, tangents, bitangents) = ([quad.normal; 4], [quad.tangent; 4], [quad.bitangent; 4]);
                        let part = Geometry { positions: &quad.positions, uvs: &quad.uvs, normals: &normals, tangents: &tangents, bitangents: &bitangents, colors: Some(&quad.colors), triangles: tris };
                        chunker.add_grass(|| crate::grass::material(self.atlas, &gt.billboard_1), &part);
                        total_tris += tris.len();
                    });
                }
            }
            Stats::add(&self.stats.grass_instances, grass_count);
            Stats::add(&self.stats.grass_unmapped, unmapped);
        }
        Stats::add(&self.stats.placed, placed);
        Stats::add(&self.stats.missing_meshes, missing);
        Stats::add(&self.stats.billboards, billboards);
        Stats::add(&self.stats.billboards_missing, billboards_missing);
        Stats::add(&self.stats.alt_textures, alt_used);
        Stats::add(&self.stats.total_tris[k], total_tris);
        Stats::add(&self.stats.culled_tris[k], culled);
        Stats::add(&self.stats.atlased_parts, atlased);
        Stats::add(&self.stats.reuv_parts, reuv_parts);
        Stats::add(&self.stats.overshoot_parts, overshoot_parts);
        Stats::add(&self.stats.vc_whitened, vc_white);
        Stats::add(&self.stats.splits, chunker.splits);
        self.output(q, chunker, placed, instances)
    }

    /// The grass cache instances of the quad's cells, cell by cell (south to north, west to
    /// east); empty above LOD4 and without grass inputs.
    fn load_grass(&self, q: &Quad) -> Vec<Vec<(crate::grass::GrassType, Vec<crate::grass::Instance>)>> {
        let mut cells = Vec::new();
        if q.level == 4
            && let Some(g) = &self.opts.grass
        {
            for cy in q.y..q.y + 4 {
                for cx in q.x..q.x + 4 {
                    let Some(cell) = crate::grass::read_cell(g, (cx, cy)) else { continue };
                    cells.push(cell);
                }
            }
        }
        cells
    }

    /// The output step: the chunks become shapes, the shapes a file (and, at LOD4, the cells of
    /// the object height map). `None` for a quad without geometry and without placements.
    fn output(&self, q: &Quad, chunker: Chunker, placed: usize, instances: Vec<crate::instancing::Instance>) -> Option<BuiltQuad> {
        let k = crate::grid::level_index(q.level);
        let origin = q.origin();
        let mut shapes: Vec<BuiltShape> = Vec::new();
        for c in chunker.finish() {
            if c.tri_count == 0 {
                continue;
            }
            if c.material.passthru {
                Stats::add(&self.stats.passthru, 1);
            }
            if c.material.hd {
                Stats::add(&self.stats.hd_shapes, 1);
            }
            shapes.push(c.finish());
        }
        // A quad whose references all lost their triangles still gets a file with the bare root
        // node (golden: `Tamriel.4.-20.40.bto`, 236 bytes).
        if shapes.is_empty() && placed == 0 {
            return None;
        }
        let triangles: usize = shapes.iter().map(|s| s.triangles.len()).sum();
        let vertices: usize = shapes.iter().map(|s| s.positions.len()).sum();
        Stats::add(&self.stats.reduced_tris[k], triangles);
        let heights = (q.level == 4 && self.opts.height_map).then(|| {
            let mut cells = crate::heightmap::Cells::new();
            crate::heightmap::rasterize(&shapes, q.level, origin, &mut cells);
            cells
        });
        // Last: the shapes' arrays move into the file's blocks.
        let shape_count = shapes.len();
        let nif = crate::bto::assemble(q, shapes);
        Some(BuiltQuad { quad: *q, nif, shapes: shape_count, triangles, vertices, heights, instances })
    }
}

/// The chunker: the shape lists of a quad by material key, each list filled until a part no
/// longer fits its last shape (65,535 vertices or triangles), and the grass shapes, which fill
/// a list of their own quad by quad.
struct Chunker {
    chunks: BTreeMap<String, Vec<Chunk>>,
    grass: Vec<Chunk>,
    scratch: Scratch,
    /// The quad's world origin and 1 / level: positions are stored block-local, level-scaled.
    origin: [f32; 3],
    inv: f32,
    /// Triangle ranges per shape (16 at LOD4, else 1).
    segments: usize,
    /// Shapes started because the one before was full.
    splits: usize,
}

impl Chunker {
    fn new(origin: [f32; 3], inv: f32, segments: usize) -> Chunker {
        Chunker { chunks: BTreeMap::new(), grass: Vec::new(), scratch: Scratch::default(), origin, inv, segments, splits: 0 }
    }

    /// Appends a part to the shape list of `key` (a new shape of `material()` when the list is
    /// empty or its last shape is full); returns the triangles hidden under the terrain.
    #[allow(clippy::too_many_arguments)]
    fn add(&mut self, key: &str, material: impl FnOnce() -> Material, rule: ColorRule, part: &Geometry<'_>, xform: &Xform, rot: &Mat3, seg: usize, hidden: Option<(&TerrainView<'_, '_>, &HiddenRule)>, atlas: Option<&crate::atlas_map::Remap<'_>>) -> usize {
        if !self.chunks.contains_key(key) {
            self.chunks.insert(key.to_string(), Vec::new());
        }
        let list = self.chunks.get_mut(key).unwrap();
        if list.last().is_none_or(|c| !c.fits(part.positions.len(), part.triangles.len())) {
            if !list.is_empty() {
                self.splits += 1;
            }
            list.push(Chunk::new(material(), self.segments, rule));
        }
        list.last_mut().unwrap().append(part, xform, rot, self.origin, self.inv, seg, hidden, atlas, &mut self.scratch)
    }

    /// Appends a grass quad (world space, one segment, never hidden) to the grass shapes.
    fn add_grass(&mut self, material: impl FnOnce() -> Material, part: &Geometry<'_>) {
        if self.grass.last().is_none_or(|c| !c.fits(part.positions.len(), part.triangles.len())) {
            self.grass.push(Chunk::new(material(), 1, ColorRule::AnyArray));
        }
        self.grass.last_mut().unwrap().append(part, &Xform::IDENTITY, &Mat3::IDENTITY, self.origin, self.inv, 0, None, None, &mut self.scratch);
    }

    /// Every shape in output order: by material key, the grass shapes under their own key.
    fn finish(mut self) -> impl Iterator<Item = Chunk> {
        if !self.grass.is_empty() {
            self.chunks.entry(format!("~grass|{}", crate::grass::NAME)).or_default().extend(self.grass);
        }
        self.chunks.into_values().flatten()
    }
}

/// What a placement recipe depends on: the model's part, the texture set it is drawn with, the
/// reference's material class and large-reference flag, the level, and the VC side file's
/// verdict. (The model path, and with it the passthru and HD masks, follow from the mesh.)
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RecipeKey {
    /// Address of the loaded model (stable while the builder lives).
    mesh: usize,
    /// Position of the part in the model.
    part: usize,
    /// Address of the AltTextures entry's texture set, 0 for the part's own textures.
    alt: usize,
    class: MaterialClass,
    large_ref: bool,
    level: i32,
    /// The VC side file whitens the part's colours.
    whiten: bool,
}

/// The colours a part's vertices are written with.
#[derive(Debug, Clone, PartialEq)]
enum ColorPolicy {
    /// The part's own array (or none when it has none).
    Own,
    /// A changed copy: VC whitening, tree brightness, opaque passthru alpha.
    Replaced(Vec<[u8; 4]>),
    /// The part loses its array (a part without colour presence above LOD 4).
    Stripped,
}

/// How one variant of a model's part goes into the merged shapes, whatever the reference's
/// transform ([`ObjectLod::resolve_part`]): the same for every placement with the same
/// [`RecipeKey`].
struct Recipe<'a> {
    /// The part as it is appended when it had to be prepared (shifted onto a repeat tile or
    /// re-cut at the tile edges); `None` for the model's part as loaded.
    part: Option<MeshPart>,
    /// The atlas rows its UVs go through.
    remap: Option<crate::atlas_map::Remap<'a>>,
    colors: ColorPolicy,
    /// The material with its grouping key (the id of the shape list it joins).
    material: Material,
    /// How the merged shape decides its colour presence.
    rule: ColorRule,
    /// Counters of the build statistics this variant adds to per placement.
    reuv: bool,
    overshoot: bool,
    repeat_tiled: bool,
}

impl<'a> ObjectLod<'a> {
    /// The placement recipe of `part` of the model `model_l`, drawn with `textures` (its own or
    /// an AltTextures entry) under `ctx`; `whiten` is the VC side file's verdict for it. Pure:
    /// no statistics, no output, nothing of the reference but what `ctx` and `whiten` carry.
    fn resolve_part(&self, model_l: &str, part: &MeshPart, textures: &[String], ctx: &Context<'_>, whiten: bool) -> Recipe<'a> {
        let atlas: &'a AtlasMap = self.atlas;
        let (class, passthru, level) = (&ctx.class, ctx.passthru, ctx.level);
        let (mut reuv, mut overshoot, mut repeat_tiled) = (false, false, false);
        // Atlas remap (spec 5): the shape's texture key has a row and its UVs fit the
        // tolerance; a tiled shape with a mini-atlas row is re-cut first.
        let glow_slot = match &part.shader {
            ShaderSource::Lighting(l) if l.flags2 & crate::material::SLSF2_GLOW_MAP != 0 => textures.get(2).map(String::as_str).unwrap_or(""),
            _ => "",
        };
        let tol = self.opts.atlas_tolerance;
        let normal_slot = textures.get(1).map(String::as_str).unwrap_or("");
        let alpha = AtlasMap::alpha_suffix(part.alpha);
        // HD shapes keep their full texture (no HD shape sits on an atlas page in the
        // DynDOLOD golden2; `objHD-LargeRef` on `mountainslab02linear.dds` in 4.-20.0).
        let hd_part = crate::material::is_hd(ctx, textures);
        let mut remap = if hd_part { None } else { atlas.resolve(&textures[0], normal_slot, glow_slot, alpha, &part.uvs, tol) };
        // A passthru shape takes one row only (golden2 `Tamriel.4.-28.16.bto`: the
        // passthru `farmwindowinterior01lod.dds` shape stays on TexGen's LOD texture
        // although the map chains it onto the big page).
        if passthru && let Some(m) = &mut remap {
            m.rows.truncate(1);
        }
        // Generated models whose UVs repeat: their repeat tile (crate::tiling), UVs
        // shifted by whole repeats (and cut every MAX_REPEATS where they span more).
        // Any UV past the tile counts (not the atlas tolerance): a generated shape that
        // overshot into neighbouring tiles would bleed off the page at edge tiles.
        let mut tiled: Option<MeshPart> = None;
        let wants_tile = !hd_part && glow_slot.is_empty() && crate::tiling::is_generated_model(model_l) && crate::reuv::needs_recut(&part.uvs, ATLAS_UV_SLACK);
        if let Some(reps) = wants_tile.then(|| crate::tiling::tile_repeats(&part.uvs)).flatten()
            && let Some(p) = crate::tiling::prepare(part, reps)
        {
            // One repeat once shifted: the ordinary row (with its mini-atlas chain).
            let found = if reps == (1, 1) { atlas.resolve(&textures[0], normal_slot, glow_slot, alpha, &p.uvs, ATLAS_UV_SLACK) } else { atlas.lookup_tiled(&textures[0], normal_slot, alpha, reps).map(|row| crate::atlas_map::Remap { rows: vec![row] }) };
            if let Some(m) = found {
                remap = Some(m);
                repeat_tiled = true;
                tiled = Some(p);
            }
        }
        let mut recut: Option<MeshPart> = None;
        {
            let part = tiled.as_ref().unwrap_or(part);
            let unit_scale = remap.as_ref().is_some_and(|m| m.rows[0].scale.is_none_or(|s| s == (1.0, 1.0)));
            if remap.is_none() && self.opts.reuv && atlas.lookup(&textures[0], normal_slot, glow_slot, alpha).is_some() && !part.name.to_ascii_lowercase().contains("noreuv") {
                // A part the cut would grow past one shape stays uncut on its own texture.
                if let Some(p) = crate::reuv::try_recut(part) {
                    reuv = true;
                    remap = atlas.resolve(&textures[0], normal_slot, glow_slot, alpha, &p.uvs, tol);
                    recut = Some(p);
                }
            } else if remap.is_some() && self.opts.recut_overshoot && unit_scale && crate::reuv::needs_recut(&part.uvs, ATLAS_UV_SLACK) {
                // Overshooting the tile: cut at the tile edges, every piece wraps into 0..1
                // (a part the cut would grow past one shape is remapped as it is).
                if let Some((p, mut m)) = crate::reuv::try_recut(part).and_then(|p| atlas.resolve(&textures[0], normal_slot, glow_slot, alpha, &p.uvs, tol).map(|m| (p, m))) {
                    if passthru {
                        m.rows.truncate(1);
                    }
                    remap = Some(m);
                    overshoot = true;
                    recut = Some(p);
                }
            }
        }
        // The part as appended: re-cut, else shifted onto its repeat tile, else as loaded.
        let prepared = recut.or(tiled);
        let (colors, material, rule) = {
            let part = prepared.as_ref().unwrap_or(part);
            let row = remap.as_ref().map(|r| r.last());
            // Vertex colours (spec 3.2 / 7.3, open question 4; settled on the DynDOLOD
            // golden2 by the LODFORGE_TRACE_GOLDEN study, spec 12.2): the VC side file
            // whitens the LOD shapes it lists `False` (RGB 255, alpha kept: the golden keeps
            // alpha 96 / 101 / 127 under white RGB); unlisted shapes keep their colours. A
            // part "has colour" when some RGB is not white after that; it "has an array"
            // when the source has one. At LOD 4 the merged shape decides (`Chunk::finish`):
            // a plain shape or an atlased snow shape is coloured when some part has colour,
            // a snow / ash shape on its own texture when some part has an array (the HD snow
            // mountains are white with alpha), and the parts without get opaque white. At
            // LOD 8 and 16 the golden does not merge: colour presence is part of the key,
            // per part (plain / atlased / HD / LOD 16: has colour; snow on its own texture at
            // LOD 8: has an array), and the parts without lose their array.
            // `colors` is what the part's vertices are written with: the part's own array, a
            // changed copy of it, or none (the geometry is never copied for it).
            let mut colors: Option<Cow<'_, [[u8; 4]]>> = part.colors.as_deref().map(Cow::Borrowed);
            if let Some(c) = &colors
                && whiten
            {
                colors = Some(Cow::Owned(c.iter().map(|v| [255, 255, 255, v[3]]).collect()));
            }
            // Tree LOD brightness (spec 3.2): `Crown / Trunk / FlatTrunk Brightness` multiply
            // the colours of shapes named so; passthru shapes write alpha 255 (golden2
            // `fxwatertile01` / `fxwhitewater01` passthru shapes: alpha 255 where the source
            // has 58 / 229).
            if let Some(c) = &colors {
                let lower = part.name.to_ascii_lowercase();
                let mul = if lower.contains("flattrunk") {
                    Some(self.brightness[2])
                } else if lower.contains("trunk") {
                    Some(self.brightness[1])
                } else if lower.contains("crown") {
                    Some(self.brightness[0])
                } else {
                    None
                }
                .filter(|m| *m != [1.0; 3]);
                let opaque = passthru && c.iter().any(|v| v[3] != 255);
                if mul.is_some() || opaque {
                    let m = mul.unwrap_or([1.0; 3]);
                    let scale = |v: u8, f: f32| ((f32::from(v) * f).round() as i32).clamp(0, 255) as u8;
                    colors = Some(Cow::Owned(c.iter().map(|v| [scale(v[0], m[0]), scale(v[1], m[1]), scale(v[2], m[2]), if opaque { 255 } else { v[3] }]).collect()));
                }
            }
            // A LOD model LODForge generated from a full model keeps the full model's vertex
            // alpha, which the full model's snow uses as a factor (255: full snow on faces
            // that point up). The HD snow shader adds (alpha - 0.5) * 2.5 instead, so 255 there
            // is snow on every face (skyrim-cs-base 2026-12-01: LOD4 mountains white down
            // their cliffs). Re-expressed in the HD convention, as DynDOLOD's own `_lod_0h`
            // models store it: equal snow on a face pointing straight up, 255 -> 127.
            if hd_part && class.is_snow_or_ash() && crate::tiling::is_generated_model(model_l) {
                let n = part.positions.len();
                let src = colors.as_deref().map(Cow::Borrowed).unwrap_or_else(|| Cow::Owned(vec![[255u8; 4]; n]));
                colors = Some(Cow::Owned(src.iter().map(|v| [v[0], v[1], v[2], hd_snow_alpha(v[3])]).collect()));
            }
            let mut material = Material::for_part(part, textures, ctx, row);
            if level > 4 {
                let has_color = colors.as_ref().is_some_and(|c| c.iter().any(|v| v[0] != 255 || v[1] != 255 || v[2] != 255));
                let own_snow = class.is_snow_or_ash() && row.is_none() && !material.hd && level == 8;
                let presence = if own_snow { colors.is_some() } else { has_color };
                material.key.push_str(if presence { "|c1" } else { "|c0" });
                if !presence {
                    colors = None;
                }
            }
            let policy = match colors {
                Some(Cow::Owned(c)) => ColorPolicy::Replaced(c),
                Some(Cow::Borrowed(_)) => ColorPolicy::Own,
                None if part.colors.is_some() => ColorPolicy::Stripped,
                None => ColorPolicy::Own,
            };
            let rule = if class.is_snow_or_ash() && row.is_none() { ColorRule::AnyArray } else { ColorRule::AnyColor };
            (policy, material, rule)
        };
        Recipe { part: prepared, remap, colors, material, rule, reuv, overshoot, repeat_tiled }
    }
}

/// The HD snow shader's vertex alpha that gives a face pointing straight up the snow a full
/// model's alpha `a` gives it: `dot * a` there, `dot + (h - 0.5) * 2.5` here, so
/// `h = 0.5 - (1 - a) / 2.5` (255 -> 127, DynDOLOD's `_lod_0h` value; 0 -> 25).
pub fn hd_snow_alpha(a: u8) -> u8 {
    (127.0 - f32::from(255 - a) * 0.4).round().clamp(0.0, 255.0) as u8
}

/// `LODFORGE_TRACE_MODEL=<substring>`: one line per part of the matching LOD models as they are appended.
fn trace_model() -> Option<&'static str> {
    static ON: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ON.get_or_init(|| std::env::var("LODFORGE_TRACE_MODEL").ok().map(|v| v.to_ascii_lowercase())).as_deref()
}

/// `LODFORGE_PAGE_UV_TRACE=1`: print the parts whose UVs land outside their atlas page after the
/// remap (read once).
fn page_uv_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LODFORGE_PAGE_UV_TRACE").is_some())
}

/// `LODFORGE_TRACE_COLORS=1`: print every part's colour decision (read once).
fn trace_colors() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LODFORGE_TRACE_COLORS").is_some())
}

/// One output shape's geometry in block-local, level-scaled units.
pub struct BuiltShape {
    pub material: Material,
    pub positions: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 3]>,
    pub bitangents: Vec<[f32; 3]>,
    pub colors: Option<Vec<[u8; 4]>>,
    /// Grouped by segment.
    pub triangles: Vec<[u16; 3]>,
    pub segments: Vec<Segment>,
}

/// What a chunk takes from a source: a part's arrays (or a grass quad's) with the colours its
/// vertices are written with, which need not be the part's own (VC whitening, tree brightness,
/// parts that lose their array above LOD 4).
struct Geometry<'a> {
    positions: &'a [[f32; 3]],
    uvs: &'a [[f32; 2]],
    normals: &'a [[f32; 3]],
    tangents: &'a [[f32; 3]],
    bitangents: &'a [[f32; 3]],
    colors: Option<&'a [[u8; 4]]>,
    triangles: &'a [[u16; 3]],
}

impl<'a> Geometry<'a> {
    fn of(part: &'a MeshPart, colors: Option<&'a [[u8; 4]]>) -> Geometry<'a> {
        Geometry { positions: &part.positions, uvs: &part.uvs, normals: &part.normals, tangents: &part.tangents, bitangents: &part.bitangents, colors, triangles: &part.triangles }
    }
}

/// Buffers of [`Chunk::append`], kept between the parts of a quad: the output index and the
/// world position of every source vertex, and the corner depths of the hidden-face test.
#[derive(Default)]
struct Scratch {
    remap: Vec<u32>,
    world: Vec<[f32; 3]>,
    depths: CornerDepths,
}

struct Chunk {
    material: Material,
    positions: Vec<[f32; 3]>,
    uvs: Vec<[f32; 2]>,
    normals: Vec<[f32; 3]>,
    tangents: Vec<[f32; 3]>,
    bitangents: Vec<[f32; 3]>,
    colors: Vec<[u8; 4]>,
    /// How the shape's colour presence is decided (see the vertex-colour note in `build_quad`).
    rule: ColorRule,
    /// Any appended part had a colour array (the others' vertices are opaque white).
    has_array: bool,
    /// Any appended part had a vertex whose RGB is not white (after VC whitening).
    has_color: bool,
    seg_tris: Vec<Vec<[u16; 3]>>,
    tri_count: usize,
}

impl Chunk {
    fn new(material: Material, segments: usize, rule: ColorRule) -> Chunk {
        Chunk { material, positions: Vec::new(), uvs: Vec::new(), normals: Vec::new(), tangents: Vec::new(), bitangents: Vec::new(), colors: Vec::new(), rule, has_array: false, has_color: false, seg_tris: (0..segments).map(|_| Vec::new()).collect(), tri_count: 0 }
    }

    fn fits(&self, vertices: usize, triangles: usize) -> bool {
        self.positions.len() + vertices <= MAX_PER_SHAPE && self.tri_count + triangles <= MAX_PER_SHAPE
    }

    /// Appends the part's surviving triangles; returns how many were hidden under the terrain.
    #[allow(clippy::too_many_arguments)]
    fn append(&mut self, part: &Geometry<'_>, xform: &Xform, rot: &Mat3, origin: [f32; 3], inv: f32, seg: usize, hidden: Option<(&TerrainView<'_, '_>, &HiddenRule)>, atlas: Option<&crate::atlas_map::Remap<'_>>, scratch: &mut Scratch) -> usize {
        let Scratch { remap, world, depths } = scratch;
        remap.clear();
        remap.resize(part.positions.len(), u32::MAX);
        world.clear();
        world.extend(part.positions.iter().map(|&p| xform.apply(p)));
        if hidden.is_some() {
            depths.reset(part.positions.len());
        }
        let mut culled = 0usize;
        let mut any_kept = false;
        for tri in part.triangles {
            if let Some((v, rule)) = hidden
                && v.hidden_indexed(rule, world, tri, depths)
            {
                culled += 1;
                continue;
            }
            any_kept = true;
            let mut out = [0u16; 3];
            for (k, &vi) in tri.iter().enumerate() {
                let i = vi as usize;
                if remap[i] == u32::MAX {
                    remap[i] = self.positions.len() as u32;
                    let w = world[i];
                    self.positions.push([(w[0] - origin[0]) * inv, (w[1] - origin[1]) * inv, (w[2] - origin[2]) * inv]);
                    self.uvs.push(match atlas {
                        Some(chain) => chain.apply(part.uvs[i]),
                        None => part.uvs[i],
                    });
                    self.normals.push(normalize(rot.apply(part.normals[i]), [0.0, 0.0, 1.0]));
                    self.tangents.push(normalize(rot.apply(part.tangents[i]), [1.0, 0.0, 0.0]));
                    self.bitangents.push(normalize(rot.apply(part.bitangents[i]), [0.0, 1.0, 0.0]));
                    // Every vertex gets a colour (opaque white where the part has none); the
                    // array is written only when some part of the group kept one.
                    self.colors.push(part.colors.map(|c| c[i]).unwrap_or([255; 4]));
                }
                out[k] = remap[i] as u16;
            }
            self.seg_tris[seg].push(out);
            self.tri_count += 1;
        }
        if any_kept && let Some(c) = part.colors {
            self.has_array = true;
            self.has_color |= c.iter().any(|v| v[0] != 255 || v[1] != 255 || v[2] != 255);
        }
        culled
    }

    /// The group's colour decision (see the vertex-colour note in `build_quad`); above LOD 4
    /// the parts without presence arrive stripped, so `has_array` is the per-part decision.
    fn colored(&self) -> bool {
        match self.rule {
            ColorRule::AnyArray => self.has_array,
            ColorRule::AnyColor => self.has_color || (self.material.key.ends_with("|c1") && self.has_array),
        }
    }

    fn finish(mut self) -> BuiltShape {
        let colored = self.colored();
        self.material.set_colors(colored);
        let mut triangles = Vec::with_capacity(self.tri_count);
        let mut segments = Vec::with_capacity(self.seg_tris.len());
        for tris in &self.seg_tris {
            let start = (triangles.len() * 3) as u32;
            segments.push(Segment { flags: 0, start: if tris.is_empty() { 0 } else { start }, count: tris.len() as u32 });
            triangles.extend_from_slice(tris);
        }
        while segments.len() > 1 && segments.last().is_some_and(|s| s.count == 0) {
            segments.pop();
        }
        let colors = colored.then_some(self.colors);
        BuiltShape { material: self.material, positions: self.positions, uvs: self.uvs, normals: self.normals, tangents: self.tangents, bitangents: self.bitangents, colors, triangles, segments }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::StaticRef;
    use lodforge_nif::{AvObject, Block, LightingShader, Node, ObjectNet, Transform, TriShape};

    #[test]
    fn hd_snow_alpha_matches_dyndolod_hd_models() {
        // Full snow on a full model is DynDOLOD's `_lod_0h` value; less stays less.
        assert_eq!(hd_snow_alpha(255), 127);
        assert_eq!(hd_snow_alpha(0), 25);
        assert!(hd_snow_alpha(128) < 127);
    }

    /// A one-triangle model with its shape under a translated node.
    fn model(colors: bool) -> Vec<u8> {
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node { av: AvObject { net: ObjectNet::named("Root"), ..Default::default() }, children: vec![Some(1)], ..Default::default() }));
        let mut s = TriShape {
            av: AvObject { net: ObjectNet::named("Shape"), transform: Transform { translation: [0.0, 0.0, 50.0], ..Default::default() }, ..Default::default() },
            positions: vec![[0.0, 0.0, 0.0], [100.0, 0.0, 0.0], [0.0, 100.0, 0.0]],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]],
            triangles: vec![[0, 1, 2]],
            shader_property: Some(2),
            ..Default::default()
        };
        if colors {
            s.colors = vec![[255, 0, 0, 255]; 3];
        }
        s.update_vertex_desc();
        nif.add_block(Block::TriShape(s));
        nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(3), ..Default::default() }));
        nif.add_block(Block::TextureSet(vec!["textures\\d.dds".into(), "textures\\d_n.dds".into()]));
        nif.to_bytes().unwrap()
    }

    fn reference(id: &str, x: f32, y: f32, material: &str, models: [&str; 4]) -> StaticRef {
        let mut r = StaticRef { ref_id: id.into(), x, y, z: 0.0, scale: 1.0, material_name: material.into(), models: models.map(str::to_string), ..Default::default() };
        r.update_cell();
        r
    }

    #[test]
    fn builds_a_quad_with_segments_and_groups() {
        let mut e = ExportFile { south_west: (-96, -96), ..Default::default() };
        e.statics = vec![
            reference("00000001", 100.0, 100.0, "", ["meshes\\a.nif", "meshes\\a.nif", "", ""]),
            reference("00000002", 4096.0 * 3.0 + 10.0, 4096.0 + 10.0, "", ["meshes\\a.nif", "", "", ""]),
            reference("00000003", 200.0, 100.0, "Snow-LargeRef", ["meshes\\b.nif", "", "", ""]),
            reference("00000004", 200.0, 100.0, "", ["meshes\\missing.nif", "", "", ""]),
            reference("00000005", 200.0, 100.0, "", ["textures\\bb.dds", "", "", ""]),
        ];
        for (i, s) in e.statics.iter_mut().enumerate() {
            s.line = i;
        }
        let atlas = AtlasMap::default();
        let (a, b) = (model(false), model(true));
        let read = |p: &str| match p {
            "meshes\\a.nif" => Some(a.clone()),
            "meshes\\b.nif" => Some(b.clone()),
            _ => None,
        };
        let lod = ObjectLod::new(&e, &atlas, Options::from_export(&e), LodGrid::new((-96, -96), Some(256)), &read);
        assert_eq!(lod.missing_models, ["meshes\\missing.nif"]);
        let quads = lod.quads();
        assert_eq!(quads, [Quad { level: 4, x: 0, y: 0 }, Quad { level: 8, x: 0, y: 0 }]);
        let built = lod.build_level(&quads);
        assert_eq!(built.len(), 2);
        let q4 = &built[0];
        assert_eq!(q4.shapes, 2);
        assert_eq!(q4.triangles, 3);
        let shapes: Vec<&TriShape> = q4.nif.blocks.iter().filter_map(|b| if let Block::TriShape(s) = b { Some(s) } else { None }).collect();
        let obj = shapes.iter().find(|s| s.av.net.name.as_deref() == Some("obj")).unwrap();
        assert_eq!(obj.positions.len(), 6);
        assert_eq!(obj.triangles.len(), 2);
        // Reference 1 in cell (0,0) = segment 0, reference 2 in cell (3,1) = segment 13.
        let segs = obj.segments.as_ref().unwrap();
        assert_eq!(segs.len(), 14);
        assert_eq!((segs[0].start, segs[0].count), (0, 1));
        assert_eq!((segs[13].start, segs[13].count), (3, 1));
        assert!(segs[1..13].iter().all(|s| s.count == 0 && s.start == 0));
        // Block-local, divided by 4: the shape's node translation of 50 in z -> 12.5.
        assert_eq!(obj.positions[0], [25.0, 25.0, 12.5]);
        assert_eq!(obj.av.transform.scale, 4.0);
        assert!(obj.colors.is_empty());
        let snow = shapes.iter().find(|s| s.av.net.name.as_deref() == Some("objSnow-LargeRef")).unwrap();
        assert_eq!(snow.colors.len(), 3);
        assert_eq!(snow.av.net.extra_data.len(), 1);
        let q8 = &built[1];
        assert_eq!(q8.shapes, 1);
        let s8 = q8.nif.blocks.iter().find_map(|b| if let Block::TriShape(s) = b { Some(s) } else { None }).unwrap();
        assert_eq!(s8.segments.as_ref().unwrap().len(), 1);
        assert_eq!(s8.av.transform.scale, 8.0);
        assert_eq!(Stats::get(&lod.stats.missing_meshes), 1);
        assert_eq!(Stats::get(&lod.stats.billboards_missing), 1);
        assert_eq!(Stats::get(&lod.stats.total_tris[0]), 3);
        // The file round-trips through the writer and the reader.
        let bytes = q4.nif.to_bytes().unwrap();
        let back = lodforge_nif::parse(&bytes).unwrap();
        assert_eq!(back.blocks.len(), q4.nif.blocks.len());
    }
}

/// Study support (`LODFORGE_TRACE_GOLDEN`): a golden BTO's vertices by world position on a
/// 0.5-unit grid -> (shape name, colour), loaded once per quad.
type GoldenMap = Arc<HashMap<[i64; 3], (String, Option<[u8; 4]>)>>;

fn golden_map(dir: &std::path::Path, file: &str) -> GoldenMap {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, GoldenMap>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(m) = cache.lock().unwrap().get(file) {
        return m.clone();
    }
    let mut map = HashMap::new();
    if let Ok(bytes) = std::fs::read(dir.join(file))
        && let Ok(nif) = lodforge_nif::parse(&bytes)
    {
        for b in &nif.blocks {
            let lodforge_nif::Block::TriShape(s) = b else { continue };
            let name = s.av.net.name.clone().unwrap_or_default();
            let t = &s.av.transform;
            for (i, p) in s.positions.iter().enumerate() {
                let w = [p[0] * t.scale + t.translation[0], p[1] * t.scale + t.translation[1], p[2] * t.scale + t.translation[2]];
                map.entry(golden_key(w)).or_insert((name.clone(), s.colors.get(i).copied()));
            }
        }
    }
    let m = Arc::new(map);
    cache.lock().unwrap().insert(file.to_string(), m.clone());
    m
}

fn golden_key(p: [f32; 3]) -> [i64; 3] {
    [(p[0] * 2.0).round() as i64, (p[1] * 2.0).round() as i64, (p[2] * 2.0).round() as i64]
}

fn golden_lookup(map: &GoldenMap, p: [f32; 3]) -> Option<(&str, Option<[u8; 4]>)> {
    let k = golden_key(p);
    for dx in -1..=1 {
        for dy in -1..=1 {
            for dz in -1..=1 {
                if let Some((name, c)) = map.get(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                    return Some((name.as_str(), *c));
                }
            }
        }
    }
    None
}
