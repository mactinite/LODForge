//! The near-tier tree mesh pack (`SKSE\Plugins\LODForgeRuntime\TreeMeshes.bin`, docs/runtime/
//! instance-formats.md section 7a): every `TMSH` model of the trees files in an output, with its
//! textures moved onto shared atlas pages (the object LOD atlas planner and page renderer:
//! per-tile mips, alpha coverage, BC7), tiled UVs re-cut into one texture repeat, merged into
//! one shape and cut into 64-triangle clusters. The trees files get a `TMPK` chunk naming each
//! type's pack mesh.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};

use lodforge_instances::meshpack::{CLUSTER_SIZE, MeshInput, MeshPack, NO_MESH, Page, VERTEX_SIZE, Vertex, pack_unit};
use lodforge_instances::trees::TreeFile;
use lodforge_instances::{Common, WriteOptions};

use crate::object_atlas::ALPHA_THRESHOLD;
use crate::profile::Profile;

/// Game path stem of the pages (`<stem>_Alpha[NN].dds`: the `_Alpha` suffix makes the page renderer treat them as alpha-tested
/// pages: average colour under the cut-out, coverage-preserving mips).
pub const PAGE_BASE: &str = r"textures\LODForge\TreeAtlas\TreeAtlas";

/// Largest atlas tile of a generated crown atlas (see `make`).
pub const CROWN_TILE_CAP: u32 = 1024;

/// Shape name of a generated crown cloud (`tree_models::crown_material`): its vertices get alpha
/// 255 in the pack and every other vertex at most 254, so the runtime's vertex shader can tell
/// crown planes (which it fades when seen edge-on) from trunks.
pub const CROWN_SHAPE: &str = "Crown Cloud";
/// NiAlphaProperty flag bit: alpha testing on.
const ALPHA_TEST_ENABLED: u16 = 0x200;
/// A pack model's per-part class byte: the LOD material class, and the bit for vertex colours
/// drawn white.
const CLASS_MASK: u8 = 0x7F;
const CLASS_WHITEN: u8 = 0x80;
/// UV slack before a part is re-cut (half a texel of a 512 tile).
const UV_SLACK: f32 = 0.001;

pub struct Settings {
    /// Largest atlas tile per source texture (halved until it fits).
    pub tile_cap: u32,
    /// Page size.
    pub page: u32,
    /// Community Shaders complex grass diffuses (lower-case resolved paths): their parts go onto
    /// `CLASS_GRASS_COMPLEX` pages.
    pub complex: std::collections::HashSet<String>,
    /// Models (lower-case `meshes\...`) drawn with their own textures even where the statics
    /// entry names others (AltTextures): replacement models from `runtime-statics-pack
    /// --substitute`, such as baked detail LOD models.
    pub own_textures: std::collections::HashSet<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { tile_cap: 512, page: 4096, complex: Default::default(), own_textures: Default::default() }
    }
}

/// Largest atlas tile of a baked detail LOD texture (`textures\lodforge\bake\`): it is one
/// model's own unwrapped surface, not a tiling texture, so its size is its texel density.
pub const BAKED_TILE_CAP: u32 = 2048;

/// A pack model: model path, per-part resolved (diffuse, normal) (empty = the model's own),
/// per-part LOD material classes, and the snow material of its snow-class parts' draw pages.
pub type PackModel = (String, Vec<(String, String)>, Vec<u8>, Option<lodforge_instances::statics::Snow>);

#[derive(Default, Debug)]
pub struct Report {
    pub models: usize,
    pub meshes: usize,
    pub textures: usize,
    pub pages: usize,
    /// Extra draw pages: atlas pages drawn again with a base's own snow material.
    pub snow_pages: usize,
    /// Atlas pages of PBR bakes (with an RMAOS map; drawn through the TruePBR LOD shaders).
    pub pbr_pages: usize,
    /// Tiles of PBR diffuses on plain pages, scaled by `pbr_linear::scale`.
    pub pbr_scaled: usize,
    pub page_bytes: u64,
    pub vertices: usize,
    pub triangles: usize,
    pub clusters: usize,
    pub buffer_bytes: usize,
    pub pack_bytes: usize,
    pub recut_parts: usize,
    pub dropped_parts: usize,
    pub other_threshold_parts: usize,
    /// Parts drawn without alpha test (tile alpha forced to 255).
    pub opaque_parts: usize,
    pub trees_files: usize,
    pub ms: u128,
    /// Grass cards rendered as billboards.
    pub rendered_cards: usize,
    /// A sample of parts dropped for want of a texture.
    pub unresolved: Vec<String>,
}

impl Report {
    pub fn summary(&self) -> String {
        let mb = |b: f64| b / 1e6;
        format!(
            "mesh pack: {} models -> {} meshes, {} textures on {} atlas page(s) ({} PBR; {} PBR diffuses scaled for the plain LOD shader; {:.1} MB BC7 + mips) + {} snow draw page(s); {} vertices, {} triangles in {} clusters of 64 ({:.1}% padding); GPU buffers {:.1} MB, pack file {:.1} MB; {} parts re-cut, {} parts without a texture dropped, {} parts with an alpha threshold other than 128 (alpha remapped to 128), {} opaque parts; {} instance files linked; {:.1} s",
            self.models,
            self.meshes,
            self.textures,
            self.pages,
            self.pbr_pages,
            self.pbr_scaled,
            mb(self.page_bytes as f64),
            self.snow_pages,
            self.vertices,
            self.triangles,
            self.clusters,
            100.0 * (1.0 - self.triangles as f64 / (self.clusters * 64).max(1) as f64),
            mb(self.buffer_bytes as f64),
            mb(self.pack_bytes as f64),
            self.recut_parts,
            self.dropped_parts,
            self.other_threshold_parts,
            self.opaque_parts,
            self.trees_files,
            self.ms as f64 / 1000.0
        )
    }
}

fn trees_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).with_context(|| format!("listing {}", dir.display()))?.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().to_ascii_lowercase().ends_with(".trees.bin")).collect();
    v.sort();
    Ok(v)
}

/// Builds the tree pack from the trees files in `out` and links them to it (`TMPK`).
pub fn build(p: &Profile, out: &Path, s: &Settings, write: WriteOptions) -> Result<Report> {
    let t0 = Instant::now();
    let dir = crate::instances::out_dir(out);
    let files = trees_files(&dir)?;
    // Every model (sorted, so the pack is deterministic) with its resolved textures.
    let mut models: BTreeMap<String, PackModel> = BTreeMap::new();
    for f in &files {
        let t = TreeFile::from_bytes(&std::fs::read(f)?).with_context(|| format!("reading {}", f.display()))?;
        for m in t.meshes {
            if !m.model.is_empty() {
                models.entry(m.model.clone()).or_insert_with(|| (m.model.clone(), m.shapes.iter().map(|s| (s.diffuse.clone(), s.normal.clone())).collect(), Vec::new(), None));
            }
        }
    }
    let (mut rep, mesh_of) = make(p, out, &models, s, write, PAGE_BASE, lodforge_instances::meshpack::FILE_NAME, &|m| vfs_mesh(p, m))?;
    rep.trees_files = files.len();
    for f in &files {
        let mut t = TreeFile::from_bytes(&std::fs::read(f)?)?;
        t.pack_meshes = t.meshes.iter().map(|m| mesh_of.get(&m.model).copied().unwrap_or(NO_MESH)).collect();
        std::fs::write(f, t.to_bytes(write)?)?;
    }
    rep.ms = t0.elapsed().as_millis();
    Ok(rep)
}

/// Game path of the static mesh pack's pages.
pub const STATIC_PAGE_BASE: &str = r"textures\LODForge\StaticAtlas\StaticAtlas";
pub const STATIC_FILE_NAME: &str = "StaticMeshes.bin";
/// Page size of the static mesh pack (see `build_statics`).
pub const STATIC_PAGE: u32 = 8192;
/// Atlas pages one cluster draw set of the LODForge Runtime covers (its `Batch.h kClusterPages`).
pub const RUNTIME_CLUSTER_PAGES: usize = 512;

/// Splits an atlas texture list (name, width, height) into lists laid out separately: textures
/// grouped by `group_of`, groups packed whole (largest first, first fit) into bins of about one
/// `page` x `page` page each; a group larger than a page gets its own bin. One group: the list
/// unchanged.
fn material_bins(list: Vec<(String, u32, u32)>, group_of: impl Fn(&str) -> String, page: u32) -> Vec<Vec<(String, u32, u32)>> {
    let mut groups: BTreeMap<String, Vec<(String, u32, u32)>> = BTreeMap::new();
    for t in list {
        groups.entry(group_of(&t.0)).or_default().push(t);
    }
    if groups.len() <= 1 {
        return groups.into_values().collect();
    }
    let area = |v: &[(String, u32, u32)]| v.iter().map(|t| u64::from(t.1) * u64::from(t.2)).sum::<u64>();
    // Some headroom: tiles do not pack a page perfectly.
    let cap = u64::from(page) * u64::from(page) * 85 / 100;
    let mut groups: Vec<Vec<(String, u32, u32)>> = groups.into_values().collect();
    groups.sort_by(|a, b| area(b).cmp(&area(a)).then(a[0].0.cmp(&b[0].0)));
    let mut bins: Vec<(u64, Vec<(String, u32, u32)>)> = Vec::new();
    for g in groups {
        let a = area(&g);
        match bins.iter_mut().find(|(used, _)| a <= cap && *used + a <= cap) {
            Some((used, items)) => {
                *used += a;
                items.extend(g);
            }
            None => bins.push((a, g)),
        }
    }
    bins.into_iter()
        .map(|(_, mut v)| {
            v.sort_by(|a, b| (b.1 * b.2).cmp(&(a.1 * a.2)).then(a.0.cmp(&b.0)));
            v
        })
        .collect()
}

/// Builds the static pack from the `.statics.bin` files in `out` (every `MESH` model) and links
/// them to it (`SMPK`).
pub fn build_statics(p: &Profile, out: &Path, s: &Settings, write: WriteOptions) -> Result<Report> {
    use lodforge_instances::statics::StaticsFile;
    let t0 = Instant::now();
    let dir = crate::instances::out_dir(out);
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().to_ascii_lowercase().ends_with(".statics.bin")).collect();
    files.sort();
    // One pack mesh per (model, texture set); large-reference entries share it.
    // Snow / ash parts of entries whose base has a directional material (`MSNO`) draw with that
    // material, baked or not; entries without one keep their class's engine LOD material.
    let snow_of = |m: &lodforge_instances::statics::Mesh| m.snow;
    let key_of = |m: &lodforge_instances::statics::Mesh| format!("{}|{}|{:?}|{}", m.model, m.textures.iter().map(|(d, n)| format!("{d},{n}")).collect::<Vec<_>>().join(";"), m.classes, snow_of(m).map(|s| s.key()).unwrap_or_default());
    let mut textures = crate::instances::TextureIndex::default();
    let mut models: BTreeMap<String, PackModel> = BTreeMap::new();
    for f in &files {
        let t = StaticsFile::from_bytes(&std::fs::read(f)?).with_context(|| format!("reading {}", f.display()))?;
        for m in &t.meshes {
            let own = s.own_textures.contains(&m.model.to_ascii_lowercase());
            models.entry(key_of(m)).or_insert_with(|| (m.model.clone(), if own { Vec::new() } else { m.textures.iter().map(|(d, n)| (textures.resolve(p, d), textures.resolve(p, n))).collect() }, m.classes.clone(), snow_of(m)));
        }
    }
    // Dynamic LOD models (`.dyn.bin` `DMDL`): the dynamic model (not animated / glow ones, which
    // the runtime clones as NIFs) and the LOD4/8/16 models, with their own textures.
    use lodforge_instances::dynlod::{DynFile, MODEL_ANIMATED, MODEL_GLOW};
    let mut dyn_files: Vec<PathBuf> = std::fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().to_ascii_lowercase().ends_with(".dyn.bin")).collect();
    dyn_files.sort();
    // Same key as `key_of` for a statics entry with these textures and classes, so a `.dyn.bin` slot
    // and a statics variant of the same model share a pack mesh.
    let slot_key = |m: &lodforge_instances::dynlod::DynModel, i: usize, s: &str| format!("{s}|{}|{:?}|", m.textures[i].iter().map(|(d, n)| format!("{d},{n}")).collect::<Vec<_>>().join(";"), m.classes[i]);
    let dyn_slots = |m: &lodforge_instances::dynlod::DynModel| -> [String; 4] {
        let first = if m.flags & (MODEL_ANIMATED | MODEL_GLOW) != 0 { String::new() } else { m.model.clone() };
        [first, m.lod[0].clone(), m.lod[1].clone(), m.lod[2].clone()].map(|s| if s.ends_with(".nif") { s } else { String::new() })
    };
    for f in &dyn_files {
        let d = DynFile::from_bytes(&std::fs::read(f)?).with_context(|| format!("reading {}", f.display()))?;
        for m in &d.models {
            for (i, s) in dyn_slots(m).into_iter().enumerate().filter(|(_, s)| !s.is_empty()) {
                models.entry(slot_key(m, i, &s)).or_insert_with(|| (s.clone(), m.textures[i].iter().map(|(d, n)| (textures.resolve(p, d), textures.resolve(p, n))).collect(), m.classes[i].clone(), None));
            }
        }
    }
    // The runtime draws clusters of at most `RUNTIME_CLUSTER_PAGES` pages (Batch.h
    // kClusterPages; pages beyond it are drawn with the last page's texture), and the static
    // pack (thousands of models, baked detail textures) outgrows 32 pages of 4096 px: its pages
    // are 8192 px, a quarter of the count for the same texels.
    let s = &Settings { tile_cap: s.tile_cap, page: s.page.max(STATIC_PAGE), complex: s.complex.clone(), own_textures: s.own_textures.clone() };
    let (mut rep, mesh_of) = make(p, out, &models, s, write, STATIC_PAGE_BASE, STATIC_FILE_NAME, &|m| vfs_mesh(p, m))?;
    if rep.pages + rep.snow_pages > RUNTIME_CLUSTER_PAGES {
        eprintln!("static mesh pack: {} atlas pages + {} snow draw pages, more than the {RUNTIME_CLUSTER_PAGES} the LODForge Runtime draws; the rest show the wrong textures in game", rep.pages, rep.snow_pages);
    }
    rep.trees_files = files.len();
    for f in &files {
        let mut t = StaticsFile::from_bytes(&std::fs::read(f)?)?;
        t.pack_meshes = t.meshes.iter().map(|m| mesh_of.get(&key_of(m)).copied().unwrap_or(NO_MESH)).collect();
        std::fs::write(f, t.to_bytes(write)?)?;
    }
    for f in &dyn_files {
        let mut d = DynFile::from_bytes(&std::fs::read(f)?)?;
        for m in &mut d.models {
            let slots = dyn_slots(m);
            m.pack = std::array::from_fn(|i| if slots[i].is_empty() { NO_MESH } else { mesh_of.get(&slot_key(m, i, &slots[i])).copied().unwrap_or(NO_MESH) });
        }
        std::fs::write(f, d.to_bytes(write)?)?;
    }
    rep.ms = t0.elapsed().as_millis();
    Ok(rep)
}

/// One part of a pack model with its atlas tile key and LOD material class.
struct Part {
    part: lodforge_objlod::mesh::MeshPart,
    key: String,
    class: u8,
    whiten: bool,
    /// Drawn on a draw page with this snow material (snow-class parts of baked models).
    snow: Option<lodforge_instances::statics::Snow>,
}

/// A pack model's parts: (pack key, model, parts).
type LoadedModel = (String, String, Vec<Part>);

/// Where and how a pack is made.
#[derive(Clone, Copy)]
struct PackCtx<'a> {
    p: &'a Profile,
    out: &'a Path,
    s: &'a Settings,
    page_base: &'a str,
}

/// Loads the pack models: every part with a texture gets its tile key and class (tiled UVs
/// re-cut into one repeat). Returns the models and the tile size per (class, tile key).
fn load_parts(cx: &PackCtx<'_>, models: &BTreeMap<String, PackModel>, load: &dyn Fn(&str) -> Option<lodforge_objlod::mesh::LodMesh>, rep: &mut Report) -> (Vec<LoadedModel>, BTreeMap<(u8, String), (u32, u32)>) {
    let PackCtx { p, s, .. } = *cx;
    let mut textures = crate::instances::TextureIndex::default();
    let mut loaded: Vec<(String, String, Vec<Part>)> = Vec::new();
    let mut sizes: BTreeMap<(u8, String), (u32, u32)> = BTreeMap::new();
    let t_load = Instant::now();
    let mut slow: Vec<(f64, String)> = Vec::new();
    for (mi, (key, (model, shapes, classes, model_snow))) in models.iter().enumerate() {
        let t_model = Instant::now();
        if std::env::var_os("LODFORGE_PACK_TRACE").is_some() {
            eprintln!("  pack: {mi} {model}");
        }
        if mi % 500 == 0 && std::env::var_os("LODFORGE_PACK_PROGRESS").is_some() {
            eprintln!("  pack: model {mi} of {} after {:.1} s ({model})", models.len(), t_load.elapsed().as_secs_f64());
        }
        let Some(lm) = load(model) else { continue };
        let mut parts = Vec::new();
        for (i, part) in lm.parts.into_iter().enumerate() {
            let shape = match shapes.get(i) {
                Some(s) => s.clone(),
                None if shapes.is_empty() => (textures.resolve(p, &part.textures[0]), textures.resolve(p, &part.textures[1])),
                None => {
                    rep.dropped_parts += 1;
                    continue;
                }
            };
            let shape = lodforge_instances::trees::MeshShape { diffuse: shape.0, normal: shape.1, ..Default::default() };
            if shape.diffuse.is_empty() {
                rep.dropped_parts += 1;
                if rep.unresolved.len() < 12 {
                    rep.unresolved.push(format!("{model}: {:?} {:?}", part.name, part.textures[0]));
                }
                continue;
            }
            // Shapes alpha-testing at another threshold get their own tile with remapped alpha.
            let mut key = format!("{},{}", shape.diffuse, shape.normal);
            match part.alpha {
                Some((flags, threshold)) if flags & ALPHA_TEST_ENABLED != 0 => {
                    if threshold != ALPHA_THRESHOLD {
                        rep.other_threshold_parts += 1;
                        key.push_str(&format!("=t{threshold}"));
                    }
                }
                // No alpha test (or blending only): drawn opaque, so its tile gets alpha 255.
                _ => {
                    rep.opaque_parts += 1;
                    key.push_str("=o");
                }
            }
            let class_flags = classes.get(i).copied().unwrap_or(0);
            let (mut class, whiten) = (class_flags & CLASS_MASK, class_flags & CLASS_WHITEN != 0);
            // Complex grass: the tile holds the texture's top half (colour); the page's bottom half
            // gets the bottom half (normal, specular) at the same place.
            let complex = s.complex.contains(&shape.diffuse.to_ascii_lowercase());
            if complex {
                class = lodforge_instances::meshpack::CLASS_GRASS_COMPLEX;
                key.push_str(crate::object_atlas::HALF_TOP);
            }
            if !sizes.contains_key(&(class, key.clone())) {
                // A generated crown atlas (`<stem>_<crc>crown.dds`) is one tree's own foliage, not a
                // tiling texture: it keeps its full size (its texels are spent on leaves already).
                let low = shape.diffuse.to_ascii_lowercase();
                let cap = if low.ends_with("crown.dds") {
                    s.tile_cap.max(CROWN_TILE_CAP)
                } else if low.contains("\\lodforge\\bake\\") {
                    s.tile_cap.max(BAKED_TILE_CAP)
                } else {
                    s.tile_cap
                };
                let size = p.vfs.read(&shape.diffuse).ok().flatten().and_then(|b| lodforge_dds::parse(&b).ok()).map(|i| crate::dyndolod_build::tile_size(i.width, if complex { (i.height / 2).max(1) } else { i.height }, cap));
                let Some(size) = size else {
                    rep.dropped_parts += 1;
                    continue;
                };
                sizes.insert((class, key.clone()), size);
            }
            let part = if lodforge_objlod::reuv::needs_recut(&part.uvs, UV_SLACK) {
                rep.recut_parts += 1;
                lodforge_objlod::reuv::recut(&part)
            } else {
                part
            };
            let snow = model_snow.filter(|_| matches!(class, lodforge_instances::meshpack::CLASS_SNOW | lodforge_instances::meshpack::CLASS_SNOW_HD | lodforge_instances::meshpack::CLASS_ASH | lodforge_instances::meshpack::CLASS_ASH_HD));
            // Without its own snow material an HD page is drawn with the engine's HD LOD snow,
            // which reads vertex alpha as a bias, not as the factor a generated model's alpha
            // (copied from its full model) is: re-expressed as in the object LOD builder.
            let hd_engine = snow.is_none() && matches!(class, lodforge_instances::meshpack::CLASS_SNOW_HD | lodforge_instances::meshpack::CLASS_ASH_HD);
            let part = if hd_engine && lodforge_objlod::tiling::is_generated_model(model) {
                let mut part = part;
                let n = part.positions.len();
                let src = part.colors.take().unwrap_or_else(|| vec![[255u8; 4]; n]);
                part.colors = Some(src.into_iter().map(|v| [v[0], v[1], v[2], lodforge_objlod::build::hd_snow_alpha(v[3])]).collect());
                part
            } else {
                part
            };
            if std::env::var("LODFORGE_PACK_TRACE").is_ok_and(|q| !q.is_empty() && model.to_ascii_lowercase().contains(&q.to_ascii_lowercase())) {
                eprintln!("  pack part: {model} [{}] key {key} class {class} alpha {:?} tris {}", part.name, part.alpha, part.triangles.len());
            }
            parts.push(Part { part, key, class, whiten, snow });
        }
        if !parts.is_empty() {
            loaded.push((key.clone(), model.clone(), parts));
        }
        let dt = t_model.elapsed().as_secs_f64();
        if dt > 1.0 {
            slow.push((dt, model.clone()));
        }
    }
    if std::env::var_os("LODFORGE_PACK_PROGRESS").is_some() {
        slow.sort_by(|a, b| b.0.total_cmp(&a.0));
        eprintln!("  pack: {} models loaded in {:.1} s; slowest: {:?}", models.len(), t_load.elapsed().as_secs_f64(), &slow[..slow.len().min(8)]);
    }
    (loaded, sizes)
}

/// Lays the tiles out on atlas pages (one page family per LOD material class), renders and
/// writes the pages and adds them to `pack`. Returns (class, texture key) -> (pack page, tile).
fn build_pages(cx: &PackCtx<'_>, loaded: &[LoadedModel], sizes: &BTreeMap<(u8, String), (u32, u32)>, pack: &mut MeshPack, rep: &mut Report) -> Result<HashMap<(u8, String), (u16, lodforge_objlod::atlas_build::AtlasEntry)>> {
    let PackCtx { p, out, s, page_base } = *cx;
    let gpu = lodforge_gpu::Gpu::shared()?;
    let formats = crate::object_atlas::Formats { diffuse: crate::object_atlas::Encoding::Bc7, alpha_diffuse: crate::object_atlas::Encoding::Bc7, normal: crate::object_atlas::Encoding::Bc7, mips: u32::MAX, alpha_fill: true };
    // (class, texture key) -> (pack page, tile).
    let mut entry: HashMap<(u8, String), (u16, lodforge_objlod::atlas_build::AtlasEntry)> = HashMap::new();
    let classes: std::collections::BTreeSet<u8> = sizes.keys().map(|(c, _)| *c).collect();
    // Each (atlas page, snow material) pair becomes a draw page, and every draw page costs an
    // engine draw per pass, so textures are grouped by the snow material that uses them most and
    // groups are packed whole onto page sets: a material's textures share a page instead of
    // spreading over several.
    let mut tex_snow: HashMap<(u8, String), HashMap<String, usize>> = HashMap::new();
    for (_, _, parts) in loaded {
        for p in parts {
            *tex_snow.entry((p.class, p.key.clone())).or_default().entry(p.snow.map(|s| s.key()).unwrap_or_default()).or_default() += p.part.triangles.len().max(1);
        }
    }
    let dominant = |class: u8, k: &str| -> String { tex_snow.get(&(class, k.to_string())).and_then(|m| m.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map(|(s, _)| s.clone())).unwrap_or_default() };
    // PBR bakes (a detail-bake texture with its `_rmaos.dds` beside it) go on PBR pages of their
    // own, which carry an RMAOS map and draw through the TruePBR LOD shaders.
    let is_pbr_key = |k: &str| -> bool {
        let d = k.split('=').next().unwrap_or("").split(',').next().unwrap_or("").to_ascii_lowercase();
        d.starts_with(crate::detail_bake::TEXTURE_DIR) && p.vfs.exists(&crate::object_atlas::rmaos_name(&d))
    };
    for class in classes {
        let mut list: Vec<(String, u32, u32)> = sizes.iter().filter(|((c, _), _)| *c == class).map(|((_, k), (w, h))| (k.clone(), *w, *h)).collect();
        list.sort_by(|a, b| (b.1 * b.2).cmp(&(a.1 * a.2)).then(a.0.cmp(&b.0)));
        let (pbr_list, plain_list): (Vec<_>, Vec<_>) = list.into_iter().partition(|t| is_pbr_key(&t.0));
        for (pbr, list) in [(false, plain_list), (true, pbr_list)] {
        if list.is_empty() {
            continue;
        }
        for (bin_index, list) in material_bins(list, |k| dominant(class, k), s.page).into_iter().enumerate() {
        let tag = match class {
            lodforge_instances::meshpack::CLASS_SNOW => "_Snow",
            lodforge_instances::meshpack::CLASS_SNOW_HD => "_SnowHD",
            lodforge_instances::meshpack::CLASS_ASH => "_Ash",
            lodforge_instances::meshpack::CLASS_ASH_HD => "_AshHD",
            lodforge_instances::meshpack::CLASS_GRASS_COMPLEX => "_Complex",
            _ => "",
        };
        let tag = format!("{tag}{}", if pbr { "_PBR" } else { "" });
        let base = if bin_index == 0 { format!("{page_base}{tag}_Alpha") } else { format!("{page_base}{tag}_M{bin_index:02}_Alpha") };
        let mut layout = lodforge_objlod::atlas_build::layout(&list, s.page, s.page, &base);
        // A PBR albedo (`textures\pbr\...`) drawn through the plain LOD shader shows brighter than
        // the PBR full model it stands for. The detail bake and the `...linear.dds` copies scale
        // it (`pbr_linear::scale`), but a LOD model that names the PBR diffuse itself (one
        // generated from a PBR full model and not baked) put it on the page as stored, half
        // again as bright as its full model (`lodforge lod-color`: dragon mounds, tundra rocks).
        if !pbr {
            for (k, _, _) in &list {
                let d = lodforge_objlod::tiling::split_key(k).0.split('=').next().unwrap_or("").split(',').next().unwrap_or("").to_ascii_lowercase();
                if is_raw_pbr_diffuse(&d) {
                    rep.pbr_scaled += 1;
                    layout.tones.insert(d, [crate::pbr_linear::scale(); 3]);
                }
            }
        }
        // Complex grass: pages twice as high, every tile repeated in the bottom half with the
        // texture's bottom half (normal, specular).
        let render_layout = if class == lodforge_instances::meshpack::CLASS_GRASS_COMPLEX { crate::object_atlas::complex_layout(&layout) } else { layout.clone() };
        let pages = crate::object_atlas::render(&p.vfs, &render_layout, &gpu, &formats)?;
        crate::object_atlas::write(out, &pages)?;
        rep.pages += pages.len();
        rep.page_bytes += pages.iter().map(|pg| (pg.diffuse.len() + pg.normal.len() + pg.rmaos.as_ref().map_or(0, Vec::len)) as u64).sum::<u64>();
        rep.pbr_pages += pages.iter().filter(|pg| pg.rmaos.is_some()).count();
        let first = pack.pages.len() as u16;
        pack.pages.extend(render_layout.pages.iter().map(|pg| Page {
            width: pg.width,
            height: pg.height,
            mips: pg.width.max(pg.height).ilog2() + 1,
            alpha_threshold: ALPHA_THRESHOLD,
            class,
            albedo: pg.name.to_ascii_lowercase(),
            normal: crate::object_atlas::normal_name(&pg.name).to_ascii_lowercase(),
            rmaos: if crate::object_atlas::is_pbr_page(&pg.name) { crate::object_atlas::rmaos_name(&pg.name).to_ascii_lowercase() } else { String::new() },
            snow: None,
        }));
        for e in layout.entries.into_iter().filter(|e| e.page != usize::MAX) {
            entry.insert((class, e.texture.clone()), (first + e.page as u16, e));
        }
        }
        }
    }
    Ok(entry)
}

/// Merges each model's parts into one pack mesh with atlas UVs (snow parts on draw pages with
/// their base's snow material). Returns pack key -> pack mesh.
fn build_meshes(loaded: Vec<LoadedModel>, entry: &HashMap<(u8, String), (u16, lodforge_objlod::atlas_build::AtlasEntry)>, pack: &mut MeshPack, rep: &mut Report) -> HashMap<String, u32> {
    let mut mesh_of: HashMap<String, u32> = HashMap::new();
    // (atlas page, snow material) -> draw page: the atlas page again (same textures) whose proxy
    // gets the snow material.
    let mut draw_pages: HashMap<(u16, String), u16> = HashMap::new();
    for (key, model, parts) in loaded {
        let mut input = MeshInput { model: model.clone(), vertices: Vec::new(), triangles: Vec::new() };
        // Baked models carry the full model's snow mask in their vertex alpha; other LOD models'
        // alpha follows the HD LOD convention (a bias around 0.5), so they get none (1).
        let baked = model.to_ascii_lowercase().starts_with(crate::detail_bake::MESH_DIR);
        for Part { part, key, class, whiten, snow } in &parts {
            let Some((atlas_page, e)) = entry.get(&(*class, key.clone())) else {
                rep.dropped_parts += 1;
                continue;
            };
            let page = match snow {
                None => *atlas_page,
                Some(sn) => *draw_pages.entry((*atlas_page, sn.key())).or_insert_with(|| {
                    let mut pg = pack.pages[usize::from(*atlas_page)].clone();
                    pg.snow = Some(*sn);
                    pack.pages.push(pg);
                    rep.snow_pages += 1;
                    (pack.pages.len() - 1) as u16
                }),
            };
            let page = &page;
            let pg = &pack.pages[usize::from(*page)];
            // Complex grass pages: UVs in the top half's space (CS samples colour at v * 0.5).
            let page_h = if *class == lodforge_instances::meshpack::CLASS_GRASS_COMPLEX { pg.height / 2 } else { pg.height };
            let base = input.vertices.len() as u32;
            let crown_part = format!("{:?}", part.name).contains(CROWN_SHAPE);
            // Half-texel inset so bilinear filtering stays inside the tile.
            let map = |uv: f32, origin: u32, size: u32, page: u32| ((f64::from(origin) + 0.5 + f64::from(uv.clamp(0.0, 1.0)) * f64::from(size.saturating_sub(1))) / f64::from(page) * 65535.0).round().clamp(0.0, 65535.0) as u16;
            for (i, pos) in part.positions.iter().enumerate() {
                let n = part.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
                let t = part.tangents.get(i).copied().unwrap_or([1.0, 0.0, 0.0]);
                let b = part.bitangents.get(i).copied().unwrap_or([0.0, 1.0, 0.0]);
                let c = [n[1] * t[2] - n[2] * t[1], n[2] * t[0] - n[0] * t[2], n[0] * t[1] - n[1] * t[0]];
                let w = u32::from(c[0] * b[0] + c[1] * b[1] + c[2] * b[2] >= 0.0);
                let uv = part.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
                input.vertices.push(Vertex {
                    pos: *pos,
                    normal: pack_unit(n, 0),
                    tangent: pack_unit(t, w),
                    uv: [map(uv[0], e.x, e.width, pg.width), map(uv[1], e.y, e.height, page_h)],
                    color: {
                        let c = part.colors.as_ref().and_then(|c| c.get(i).copied()).map(|c| if *whiten { [255, 255, 255, c[3]] } else { c }).unwrap_or([255; 4]);
                        // The alpha channel marks crown planes (255) against everything else (<= 254); the
                        // source alpha (wind weights on trees) has no use in the pack, except on snow
                        // draw pages of baked models, where it is the snow mask (254 = 1, ClusterVS).
                        [c[0], c[1], c[2], if crown_part { 255 } else if snow.is_some() && baked { c[3].min(254) } else { 254 }]
                    },
                });
            }
            for tri in &part.triangles {
                input.triangles.push(([base + u32::from(tri[0]), base + u32::from(tri[1]), base + u32::from(tri[2])], *page));
            }
        }
        if !input.triangles.is_empty() {
            mesh_of.insert(key, pack.add_mesh(input));
        }
    }
    mesh_of
}

/// A mesh pack of `models` (with their shapes' resolved diffuse/normal in part order; an empty
/// list resolves the textures the model names) written to `out` as `file_name` with pages under
/// `page_base`. Returns the report and model -> pack mesh.
pub fn make(p: &Profile, out: &Path, models: &BTreeMap<String, PackModel>, s: &Settings, write: WriteOptions, page_base: &str, file_name: &str, load: &dyn Fn(&str) -> Option<lodforge_objlod::mesh::LodMesh>) -> Result<(Report, HashMap<String, u32>)> {
    let dir = crate::instances::out_dir(out);
    std::fs::create_dir_all(&dir)?;
    let mut rep = Report { models: models.len(), ..Default::default() };
    let cx = PackCtx { p, out, s, page_base };
    let (loaded, sizes) = load_parts(&cx, models, load, &mut rep);
    rep.textures = sizes.len();
    // Atlas: the object LOD planner and renderer, largest tiles first; one page family per LOD
    // material class (`<stem>[_Snow|_SnowHD|_Ash|_AshHD]_Alpha[NN].dds`).
    let mut pack = MeshPack { common: Common { world: String::new(), season: String::new(), generator: crate::instances::generator(), plugins: Vec::new(), params: format!("tile_cap={}\npage={}\nalpha_threshold={ALPHA_THRESHOLD}", s.tile_cap, s.page), token: crate::instances::build_token() }, ..Default::default() };
    let entry = build_pages(&cx, &loaded, &sizes, &mut pack, &mut rep)?;
    let mesh_of = build_meshes(loaded, &entry, &mut pack, &mut rep);
    // Equal vertices of a mesh become one (the source shapes repeat them along seams and shape borders).
    pack.weld()?;
    rep.meshes = pack.meshes.len();
    rep.vertices = pack.vertices.len();
    rep.triangles = pack.meshes.iter().map(|m| m.triangles as usize).sum();
    rep.clusters = pack.clusters.len();
    rep.buffer_bytes = pack.buffer_bytes();
    debug_assert_eq!(rep.buffer_bytes, rep.vertices * VERTEX_SIZE + rep.clusters * (192 * 4 + CLUSTER_SIZE));
    let bytes = pack.to_bytes(write)?;
    anyhow::ensure!(MeshPack::from_bytes(&bytes)?.clusters.len() == pack.clusters.len(), "{file_name} reads back differently");
    std::fs::write(dir.join(file_name), &bytes)?;
    rep.pack_bytes = bytes.len();
    Ok((rep, mesh_of))
}

/// `lodforge runtime-statics-pack`: rebuilds only `StaticMeshes.bin` (and its pages) from the
/// statics files of an output, with that output's own files visible as inputs.
#[derive(clap::Args)]
pub struct StaticsArgs {
    #[command(flatten)]
    pub profile: crate::profile::ProfileArgs,
    /// The output (Data or mod folder) holding SKSE\Plugins\LODForgeRuntime\*.statics.bin.
    #[arg(long)]
    pub data: PathBuf,
    #[arg(long, default_value_t = 512)]
    pub tile: u32,
    #[arg(long, default_value_t = 3)]
    pub zstd: i32,
    /// Statics pack only: a Data-style folder of replacement models (at the paths the statics
    /// files name) and their textures, read as the highest-priority input and never copied to
    /// the output. The replaced models keep their own textures (AltTextures are ignored for
    /// them). Used to try baked detail LOD models (`detail_bake` example) in game.
    #[arg(long)]
    pub substitute: Option<PathBuf>,
}

/// `lodforge runtime-tree-pack`: rebuilds only `TreeMeshes.bin` (and its pages) from the trees
/// files of an output, with that output's own files (generated tree LOD models, crown textures)
/// visible as inputs, and links the trees files to it. For iterating on the generated crowns
/// without a full build: `tree-models --out <output>` then this.
pub fn run_trees(a: &StaticsArgs) -> Result<()> {
    let mut p = a.profile.open()?;
    p.vfs.add_loose_root_since(&a.data, &lodforge_archive::DirSnapshot::default())?;
    // TreeMeshes.bin takes the output's run token (Build.txt), like the files it links to; the
    // runtime checks that they agree.
    println!("run token {}", crate::instances::init_build_token(&a.data));
    let rep = build(&p, &a.data, &Settings { tile_cap: a.tile, ..Default::default() }, WriteOptions { zstd: (a.zstd > 0).then_some(a.zstd), crc: true })?;
    println!("tree {}", rep.summary());
    for u in &rep.unresolved {
        println!("  unresolved: {u}");
    }
    Ok(())
}

pub fn run_statics(a: &StaticsArgs) -> Result<()> {
    let mut p = a.profile.open()?;
    p.vfs.add_loose_root_since(&a.data, &lodforge_archive::DirSnapshot::default())?;
    // Same token as the output's other runtime files (Build.txt); the runtime checks they agree.
    println!("run token {}", crate::instances::init_build_token(&a.data));
    let mut settings = Settings { tile_cap: a.tile, ..Default::default() };
    if let Some(sub) = &a.substitute {
        p.vfs.add_loose_root_since(sub, &lodforge_archive::DirSnapshot::default())?;
        let meshes = sub.join("meshes");
        let mut stack = vec![meshes.clone()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).with_context(|| format!("reading {}", d.display()))?.flatten() {
                let path = e.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|x| x.eq_ignore_ascii_case("nif")) {
                    let rel = path.strip_prefix(sub)?.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
                    settings.own_textures.insert(rel);
                }
            }
        }
        println!("substitute models: {}", settings.own_textures.len());
    }
    let rep = build_statics(&p, &a.data, &settings, WriteOptions { zstd: (a.zstd > 0).then_some(a.zstd), crc: true })?;
    println!("static {}", rep.summary());
    for u in &rep.unresolved {
        println!("  unresolved: {u}");
    }
    Ok(())
}

/// A PBR albedo as its full model names it (`textures\pbr\...`), not one of the build's own
/// `...linear.dds` copies, which carry the scale already.
fn is_raw_pbr_diffuse(diffuse: &str) -> bool {
    let d = diffuse.to_ascii_lowercase().replace('/', "\\");
    d.starts_with(r"textures\pbr\") && !d.ends_with("linear.dds")
}

/// A model from the load order, imported with its node transforms.
pub fn vfs_mesh(p: &Profile, model: &str) -> Option<lodforge_objlod::mesh::LodMesh> {
    let bytes = p.vfs.read(model).ok().flatten()?;
    lodforge_objlod::mesh::import(model, &bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::{is_raw_pbr_diffuse, material_bins};

    #[test]
    fn raw_pbr_diffuses() {
        assert!(is_raw_pbr_diffuse(r"textures\pbr\effects\fxdirtmound01.dds"));
        assert!(is_raw_pbr_diffuse("Textures/PBR/a/b.dds"));
        assert!(!is_raw_pbr_diffuse(r"textures\pbr\a\blinear.dds"));
        assert!(!is_raw_pbr_diffuse(r"textures\lodforge\bake\x.dds"));
        assert!(!is_raw_pbr_diffuse(r"textures\architecture\a.dds"));
    }

    #[test]
    fn material_bins_keep_groups_together() {
        let t = |n: &str, s: u32| (n.to_string(), s, s);
        // Two groups that each fit half a page share one bin; a third that does not fit goes to a new one.
        let list = vec![t("a1", 64), t("a2", 64), t("b1", 64), t("c1", 100), t("c2", 20)];
        let group = |k: &str| k[..1].to_string();
        let bins = material_bins(list, group, 128);
        let names: Vec<Vec<String>> = bins.iter().map(|b| b.iter().map(|t| t.0.clone()).collect()).collect();
        for b in &names {
            let gs: std::collections::BTreeSet<char> = b.iter().map(|n| n.chars().next().unwrap()).collect();
            assert!(gs.len() <= 2, "{names:?}");
        }
        assert_eq!(names.iter().map(Vec::len).sum::<usize>(), 5);
        // One group: unchanged list.
        assert_eq!(material_bins(vec![t("x", 8), t("y", 4)], |_| String::new(), 128).len(), 1);
    }
}
