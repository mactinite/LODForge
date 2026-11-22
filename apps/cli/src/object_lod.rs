//! `lodforge object-lod`: object LOD meshes (.bto) for a worldspace from a LODGen export file,
//! built with `lodforge-objlod` (the stage B2 rewrite), optionally compared with golden BTOs.
//!
//! LODGen's shape order inside a .bto depends on thread timing (two xLODGen runs on the same input
//! differ byte-wise in ~65% of files), so the comparison is order-independent: shapes are matched
//! by name, textures and shader flags, and each shape's triangles are compared as a multiset of
//! fully attributed vertices.
//!
//! Stage B2.5 state: hidden-face removal (B2.3), the atlas UV remap (B2.4), tree billboards
//! and grass LOD (B2.5) are in; the object height map (B2.6) too. `--geometry-only` compares
//! positions, normals, tangents and colours only (no UVs, textures or clamp mode), which
//! isolates the geometry from the UV remap and the texture pages.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;

use lodforge_objlod::hidden::{BtrTerrain, HiddenRule, Terrain};
use lodforge_objlod::sidefiles::{AltTextures, VcList};
use lodforge_objlod::stats::Stats;
use lodforge_objlod::terrain::TerrainHeights;
use lodforge_objlod::{AtlasMap, BuiltQuad, Dialect, ExportFile, LodGrid, LodSettings, ObjectLod, Options, file_name};

pub use crate::compare::bto::{CompareMode, compare_dir, multiset_common};
use crate::compare::bto::{explain, hidden_study};
use crate::profile::{Profile, ProfileArgs};

/// LODForge's grass density in percent when neither `--grass-density` nor the export sets one.
/// DynDOLOD defaults to 100% (8.7 GB of Tamriel LOD4 with HD grass); its docs advise 50% or less
/// for HD grass, and the size scales about linearly with density.
pub const DEFAULT_GRASS_DENSITY: f32 = 50.0;

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    pub profile: ProfileArgs,
    /// LODGen export file(s) (default: `<instance>\tools\xLODGen\Edit Scripts\LODGen.txt`).
    #[arg(long, value_delimiter = ',')]
    pub export: Vec<PathBuf>,
    /// Also build these seasons from `LODGen.<SEASON>.txt` next to the default export file.
    #[arg(long, value_delimiter = ',')]
    pub seasons: Vec<String>,
    /// Atlas map (default: the export file's `TextureAtlasMap`).
    #[arg(long)]
    pub atlas: Option<PathBuf>,
    /// Folder with the worldspace's terrain .btr files for the hidden-face test (default: the
    /// output's `meshes\terrain\<world>`, then the VFS).
    #[arg(long)]
    pub terrain: Option<PathBuf>,
    /// Hidden-face rule `btr|land:v3|v3c|s7:<shift>:water|nowater` (terrain source, sample
    /// points, margin in game units, water test); default: the rule settled on the golden files.
    #[arg(long)]
    pub hidden_rule: Option<String>,
    /// Keep every triangle (no hidden-face removal).
    #[arg(long)]
    pub no_hidden: bool,
    /// Re-cut tiled shapes along their UV tile edges so they fit a mini-atlas tile (off: such
    /// shapes keep their own texture, as LODGen does).
    #[arg(long)]
    pub reuv: bool,
    /// Remap shapes whose UVs overshoot their atlas tile (within the export's AtlasTolerance)
    /// as they are, reaching into neighbouring tiles, as LODGen does (default: re-cut them at
    /// the tile edges).
    #[arg(long)]
    pub loose_atlas_uv: bool,
    /// Build without removal and score candidate hidden-face rules against --golden (the
    /// triangles the golden files lack are the ones LODGen removed).
    #[arg(long)]
    pub hidden_study: bool,
    /// Output Data folder (`meshes\terrain\<world>\Objects\` is created inside).
    #[arg(long, default_value = "bench/out")]
    pub out: PathBuf,
    /// Golden folder of .bto files to compare with.
    #[arg(long)]
    pub golden: Option<PathBuf>,
    /// Only build this level (4, 8, 16).
    #[arg(long)]
    pub level: Option<i32>,
    /// Only build these quads (`4.0.-16,8.0.-16`, comma separated).
    #[arg(long)]
    pub only: Option<String>,
    /// Print the per-shape comparison of these output files.
    #[arg(long, value_delimiter = ',')]
    pub explain: Vec<String>,
    /// Skip building: compare this folder's default-season .bto files with --golden.
    #[arg(long)]
    pub compare_only: Option<PathBuf>,
    /// Build and serialize but do not write files (timing).
    #[arg(long)]
    pub dry_run: bool,
    /// Which export dialect to read: xLODGen's (16 columns, options on the command line) or
    /// DynDOLOD's (17 columns, options in the header); `auto` detects it from the header keys.
    #[arg(long, value_enum, default_value = "auto")]
    pub flavor: FlavorArg,
    /// Golden comparison with tolerance: positions on a 0.1-unit grid; normals, tangents,
    /// bitangents and UVs left out of the triangle key (the rewrite's arithmetic differs from
    /// LODGen's by one byte or one half-float step on many vertices); their agreement (one
    /// byte, 1/1024 of the UV range) is reported separately for the vertices paired by position.
    #[arg(long)]
    pub tolerant: bool,
    /// Golden comparison of the geometry only: shapes matched by name and flags without their
    /// textures, clamp mode or colour presence, vertices compared without UVs or colours.
    #[arg(long)]
    pub geometry_only: bool,
    /// DynDOLOD side files (AltTextures, VC, FlatTextures) from this folder by file name instead
    /// of the absolute paths in the export header (golden copies).
    #[arg(long)]
    pub side_files: Option<PathBuf>,
    /// Position grid of the tolerant comparison in game units (default 0.1).
    #[arg(long, default_value_t = 0.1)]
    pub grid: f32,
    /// Grass LOD: folder with the grass cache (`<World>x<XXXX>y<YYYY>.cgid`); with `--grass-map`.
    #[arg(long)]
    pub grass: Option<PathBuf>,
    /// Grass map (`MODELSTEM_FORMID8.DDS<TAB>billboard`, see `grass-billboards`).
    #[arg(long)]
    pub grass_map: Option<PathBuf>,
    /// Extra FlatTextures file with the grass billboards (appended to the export's).
    #[arg(long)]
    pub grass_flat: Option<PathBuf>,
    /// Grass density in percent (default: the export's `GrassDensity`, else 50).
    #[arg(long)]
    pub grass_density: Option<f32>,
    /// `build --runtime lodforge`: instanced references and the statics files (not a flag).
    #[arg(skip)]
    pub runtime: Option<crate::instances::RuntimeObjects>,
}

/// The values the command line gives when only the required arguments are passed (kept equal
/// to the `#[arg]` defaults above by the `defaults_match_the_command_line` test). The one
/// required argument, `profile.instance`, has no default and is empty here; `runtime` is not
/// an argument and is `None`.
impl Default for Args {
    fn default() -> Self {
        Args {
            profile: ProfileArgs { instance: PathBuf::new(), profile: "Default".into(), game: None, exclude_mod: Vec::new(), exclude_plugin: Vec::new() },
            export: Vec::new(),
            seasons: Vec::new(),
            atlas: None,
            terrain: None,
            hidden_rule: None,
            no_hidden: false,
            reuv: false,
            loose_atlas_uv: false,
            hidden_study: false,
            out: PathBuf::from("bench/out"),
            golden: None,
            level: None,
            only: None,
            explain: Vec::new(),
            compare_only: None,
            dry_run: false,
            flavor: FlavorArg::Auto,
            tolerant: false,
            geometry_only: false,
            side_files: None,
            grid: 0.1,
            grass: None,
            grass_map: None,
            grass_flat: None,
            grass_density: None,
            runtime: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum FlavorArg {
    Auto,
    Xlodgen,
    Dyndolod,
}

impl FlavorArg {
    fn dialect(self) -> Option<Dialect> {
        match self {
            FlavorArg::Auto => None,
            FlavorArg::Xlodgen => Some(Dialect::XLodgen),
            FlavorArg::Dyndolod => Some(Dialect::Dyndolod),
        }
    }
}

impl CompareMode {
    fn from_args(a: &Args) -> CompareMode {
        CompareMode { tolerant: a.tolerant, geometry_only: a.geometry_only, grid: if a.grid > 0.0 { a.grid } else { 0.1 } }
    }
}

pub fn run(a: &Args) -> Result<()> {
    let mode = CompareMode::from_args(a);
    if let (Some(dir), Some(g)) = (&a.compare_only, &a.golden) {
        let mut names: Vec<String> = std::fs::read_dir(dir)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".bto") && !n.split('.').any(crate::object_atlas::is_season_code))
            .collect();
        names.sort();
        compare_dir(dir, g, &names, mode)?;
        for name in &a.explain {
            explain(&dir.join(name), &g.join(name), mode)?;
        }
        return Ok(());
    }
    let p = a.profile.open()?;
    run_with(&p, a)
}

fn read_text(path: &Path) -> Result<String> {
    Ok(lodforge_objlod::export::decode(&std::fs::read(path).with_context(|| format!("reading {}", path.display()))?))
}

/// (export, atlas) per season, from the export files.
fn load_exports(a: &Args) -> Result<Vec<(ExportFile, AtlasMap)>> {
    let mut jobs: Vec<(ExportFile, AtlasMap)> = Vec::new();
    let default_dir = a.profile.instance.join(r"tools\xLODGen\Edit Scripts");
    let mut exports: Vec<PathBuf> = if a.export.is_empty() { vec![default_dir.join("LODGen.txt")] } else { a.export.clone() };
    for s in &a.seasons {
        exports.push(default_dir.join(format!("LODGen.{s}.txt")));
    }
    for export_path in &exports {
        let text = read_text(export_path)?;
        let export = match a.flavor.dialect() {
            Some(d) => ExportFile::parse_with(&text, d),
            None => ExportFile::parse(&text),
        };
        if export.worldspace.is_empty() {
            bail!("no Worldspace= in {}", export_path.display());
        }
        let atlas_path = a.atlas.clone().unwrap_or_else(|| PathBuf::from(&export.atlas_map));
        let atlas = if atlas_path.as_os_str().is_empty() { AtlasMap::default() } else { AtlasMap::parse(&read_text(&atlas_path)?).map_err(anyhow::Error::msg)? };
        jobs.push((export, atlas));
    }
    Ok(jobs)
}

/// The LOD grid of `world`: its lodsettings when they agree with the export, else the export's.
fn lod_grid(vfs: &lodforge_archive::Vfs, world: &str, export: &ExportFile) -> LodGrid {
    match vfs.read(&format!("lodsettings\\{world}.lod")).ok().flatten().and_then(|b| LodSettings::parse(&b)) {
        Some(s) if s.south_west == export.south_west => LodGrid::from_settings(&s),
        Some(s) => {
            println!("  warning: lodsettings\\{world}.lod south-west cell {:?} differs from the export's CellSW {:?}; using the export's", s.south_west, export.south_west);
            LodGrid::new(export.south_west, Some(s.stride))
        }
        None => LodGrid::new(export.south_west, None),
    }
}

/// The build options of one export: its header, side files, grass inputs, terrain sources for the
/// hidden-face test and the command's switches.
fn stage_options<'a>(p: &'a Profile, a: &Args, export: &'a ExportFile, world: &str, grid: LodGrid, worlds: Option<&[lodforge_esp::Worldspace]>) -> Result<Options<'a>> {
    let vfs = &p.vfs;
    let mut opts = Options::from_export(export);
    // Side files: the header's absolute paths, or the same file names under --side-files.
    let side = |header_path: &str| -> PathBuf {
        match (&a.side_files, Path::new(header_path).file_name()) {
            (Some(dir), Some(name)) if dir.join(name).is_file() => dir.join(name),
            _ => PathBuf::from(header_path),
        }
    };
    // A side file the header names but that cannot be read is left out, with a warning: the
    // build goes on without its AltTextures, vertex colours or billboard sizes.
    let side_text = |what: &str, header_path: &str| -> Option<String> {
        if export.dialect != Dialect::Dyndolod || header_path.is_empty() {
            return None;
        }
        match read_text(&side(header_path)) {
            Ok(text) => Some(text),
            Err(e) => {
                println!("  warning: {what} side file not read, built without it: {e:#}");
                None
            }
        }
    };
    if let Some(text) = side_text("AltTextures", &export.alt_textures_file) {
        opts.alt_textures = AltTextures::parse(&text);
    }
    if let Some(text) = side_text("VC", &export.vc_file) {
        opts.vc = VcList::parse(&text);
    }
    // `--grass-flat` is added to the export's FlatTextures, or stands alone without one.
    let mut flat = side_text("FlatTextures", &export.flat_textures_file);
    if let Some(gf) = &a.grass_flat {
        flat.get_or_insert_with(String::new).push_str(&read_text(gf)?);
    }
    if let Some(text) = flat {
        opts.flat = lodforge_objlod::flat::FlatList::parse(&text);
    }
    if let (Some(dir), Some(map)) = (&a.grass, &a.grass_map) {
        let read = |path: &str| -> Option<Vec<u8>> { vfs.read(path).ok().flatten() };
        let mut g = lodforge_objlod::grass::GrassInputs::from_map(dir.clone(), &world, &read_text(map)?, &opts.flat, &read);
        let key = |n: &str, d: f32| export.number(n).unwrap_or(d);
        g.top = [key("GrassBrightnessTopR", 0.4), key("GrassBrightnessTopG", 0.445), key("GrassBrightnessTopB", 0.45)];
        g.bottom = [key("GrassBrightnessBottomR", 0.2), key("GrassBrightnessBottomG", 0.223), key("GrassBrightnessBottomB", 0.225)];
        g.complex_top = [key("ComplexGrassBrightnessTopR", 0.7), key("ComplexGrassBrightnessTopG", 0.75), key("ComplexGrassBrightnessTopB", 0.75)];
        g.complex_bottom = [key("ComplexGrassBrightnessBottomR", 0.7), key("ComplexGrassBrightnessBottomG", 0.75), key("ComplexGrassBrightnessBottomB", 0.75)];
        g.density = a.grass_density.or_else(|| export.number("GrassDensity")).unwrap_or(DEFAULT_GRASS_DENSITY);
        let without = g.types.values().filter(|t| t.width_1 == 0.0).count();
        println!("  grass: {} types in the map, {} without a sidecar or FlatTextures size, density {}%", g.types.len(), without, g.density);
        opts.grass = Some(std::sync::Arc::new(g));
    }
    // Terrain sources for the hidden-face test: the .btr files of the same level (--terrain,
    // else the output's terrain folder, else the VFS) and the LAND heights of the load order
    // (water, and the `land` rules).
    let terrain_dir = a.terrain.clone().unwrap_or_else(|| a.out.join("meshes").join("terrain").join(&world));
    let world_l = world.to_ascii_lowercase();
    let btr_read = {
        let dir = terrain_dir.clone();
        move |name: &str| std::fs::read(dir.join(name)).ok().or_else(|| vfs.read(&format!("meshes\\terrain\\{world_l}\\{name}")).ok().flatten())
    };
    let land = match land_heights(p, worlds, &world, export.south_west) {
        Ok(l) => Some(l),
        Err(e) => {
            println!("  warning: no LAND heights for the water test: {e}");
            None
        }
    };
    opts.terrain = Some(std::sync::Arc::new(Terrain { btr: Some(BtrTerrain::new(&world, grid, Box::new(btr_read))), land }));
    if let Some(r) = &a.hidden_rule {
        opts.hidden_rule = HiddenRule::parse(r).with_context(|| format!("bad --hidden-rule {r}"))?;
    }
    if a.no_hidden || a.hidden_study {
        opts.remove_unseen_faces = false;
    }
    if a.reuv {
        opts.reuv = true;
    }
    if a.loose_atlas_uv {
        opts.recut_overshoot = false;
    }
    Ok(opts)
}

/// Prints how many LOD4 placements and triangles each copy threshold would instance, and why
/// the other placements are not candidates.
fn print_instancing_candidates(world: &str, export: &ExportFile, inst: &lodforge_objlod::instancing::Instancing, counts: &std::collections::HashMap<(usize, String), usize>, alt: &AltTextures, read: &dyn Fn(&str) -> Option<Vec<u8>>) {
    // How many placements and triangles each copy threshold would instance (LOD4).
    let tris = |m: &str| read(m).and_then(|b| lodforge_objlod::mesh::import(m, &b).ok()).map(|lm| lm.parts.iter().map(|p| p.triangles.len()).sum::<usize>()).unwrap_or(0);
    // Each model is read and imported once for both reports below.
    let mut tri_cache: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let lod4: Vec<(&String, usize, usize)> = counts.iter().filter(|((k, _), _)| *k == 0).map(|((_, m), &n)| (m, n, *tri_cache.entry(m.clone()).or_insert_with(|| tris(m)))).collect();
    let mut line = format!("  static instancing candidates ({world}, LOD4, plain materials):");
    for nmin in [2usize, 4, 8, 16, 32, 64, 128] {
        let sel: Vec<_> = lod4.iter().filter(|(_, n, _)| *n >= nmin).collect();
        let placements: usize = sel.iter().map(|(_, n, _)| n).sum();
        let triangles: usize = sel.iter().map(|(_, n, t)| n * t).sum();
        line.push_str(&format!(" N>={nmin}: {} models {placements} refs {:.1}M tris;", sel.len(), triangles as f64 / 1e6));
    }
    println!("{line}");
    // Why LOD4 placements are not candidates.
    let mut why: std::collections::BTreeMap<&str, (usize, usize)> = std::collections::BTreeMap::new();
    for r in &export.statics {
        let Some(m) = r.model(0).map(|m| m.to_ascii_lowercase().replace('/', "\\")) else { continue };
        let class = lodforge_objlod::material::MaterialClass::parse(r.material());
        let reason = if inst.is_runtime_ref(r) {
            "runtime tree"
        } else if m.ends_with(".dds") {
            "billboard"
        } else if r.is_large_ref() {
            "large ref"
        } else if m.contains("glow") {
            "glow"
        } else if class.is_snow_or_ash() {
            "snow/ash material"
        } else if !matches!(class, lodforge_objlod::material::MaterialClass::Plain | lodforge_objlod::material::MaterialClass::PassThru) {
            "material object"
        } else if alt.has_ref(&r.ref_id) {
            "alt textures"
        } else {
            "candidate"
        };
        let t = *tri_cache.entry(m.clone()).or_insert_with(|| tris(&m));
        let e = why.entry(reason).or_default();
        e.0 += 1;
        e.1 += t;
    }
    println!("  LOD4 placements by reason: {}", why.iter().map(|(k, (n, t))| format!("{k} {n} refs {:.1}M tris", *t as f64 / 1e6)).collect::<Vec<_>>().join("; "));
}

/// Merges the quads' height cells into the object height map, writes it and compares it with
/// the golden one.
fn write_height_map(built: &mut [BuiltQuad], out_dir: &Path, world: &str, a: &Args) -> Result<()> {
    let mut cells = lodforge_objlod::heightmap::Cells::new();
    for b in built.iter_mut() {
        if let Some(h) = b.heights.take() {
            lodforge_objlod::heightmap::merge(&mut cells, h);
        }
    }
    let cells = lodforge_objlod::heightmap::finish(&cells);
    let name = format!("{world}.objects.heightmap.dat");
    if !a.dry_run {
        std::fs::write(out_dir.join(&name), lodforge_objlod::heightmap::encode(&cells))?;
    }
    println!("  object height map: {} cells", cells.len());
    if let Some(g) = &a.golden
        && let Ok(bytes) = std::fs::read(g.join(&name))
    {
        let golden = lodforge_objlod::heightmap::decode(&bytes);
        let c = lodforge_objlod::heightmap::compare(&cells, &golden);
        println!(
            "  vs golden height map: cells ours {} golden {} common {}; points of the common cells {}: identical {:.2}%, within 1 unit {:.2}%, empty in both {}, only ours {}, only golden {}",
            c.cells_ours,
            c.cells_golden,
            c.cells_common,
            c.points,
            100.0 * c.identical as f64 / c.points.max(1) as f64,
            100.0 * c.within_1 as f64 / c.points.max(1) as f64,
            c.both_none,
            c.only_ours,
            c.only_golden
        );
    }
    Ok(())
}

/// Runtime instancing across the exports of a run: the default season's instances per quad
/// (season copies reuse them) and every instanced model, for the statics files.
#[derive(Default)]
struct RuntimeState {
    default_instances: std::collections::HashMap<lodforge_objlod::Quad, Vec<lodforge_objlod::instancing::Instance>>,
    mesh_cache: std::collections::HashMap<String, std::sync::Arc<lodforge_objlod::mesh::LodMesh>>,
}

impl RuntimeState {
    /// Writes the statics file of one export from its built quads and the default season's
    /// instances of the copied ones.
    fn write_statics(&mut self, a: &Args, rt: &crate::instances::RuntimeObjects, world: &str, export: &ExportFile, lod: &ObjectLod<'_>, built: &[BuiltQuad], copied_quads: &[lodforge_objlod::Quad]) -> Result<()> {
        let season_code = export.season.to_ascii_uppercase();
        for b in built {
            for i in &b.instances {
                if !self.mesh_cache.contains_key(&i.model)
                    && let Some(m) = lod.mesh(&i.model)
                {
                    self.mesh_cache.insert(i.model.clone(), m.clone());
                }
            }
        }
        let mut quads: Vec<(lodforge_objlod::Quad, &[lodforge_objlod::instancing::Instance])> = built.iter().filter(|b| !b.instances.is_empty()).map(|b| (b.quad, b.instances.as_slice())).collect();
        quads.extend(copied_quads.iter().filter_map(|q| self.default_instances.get(q).map(|v| (*q, v.as_slice()))));
        let f = crate::instances::statics_file(&world, &season_code, rt, &quads, |m| self.mesh_cache.get(m).cloned());
        if !a.dry_run {
            let (path, size) = crate::instances::write_statics(&a.out, &f, rt.write)?;
            let (synthetic, synthetic_large) = crate::instances::synthetic_counts(&f);
            println!("  runtime instances: {} in {} blocks, {} meshes; {} synthetic ({} on large-reference meshes); {} near-tier references; {} ({:.1} MB)", f.records(), f.blocks.len(), f.meshes.len(), synthetic, synthetic_large, f.near.len(), path.file_name().and_then(|n| n.to_str()).unwrap_or_default(), size as f64 / 1e6);
        }
        if season_code.is_empty() {
            for b in built {
                if !b.instances.is_empty() {
                    self.default_instances.insert(b.quad, b.instances.clone());
                }
            }
        }
        Ok(())
    }
}

/// Prints the triangle counts per LOD level and the terrain files the hidden-face test missed.
fn print_levels(lod: &ObjectLod<'_>) {
    let s = &lod.stats;
    for (i, level) in [4, 8, 16, 32].iter().enumerate() {
        let tot = Stats::get(&s.total_tris[i]);
        if tot > 0 {
            println!("  LOD level {level} total triangles {tot} reduced to {} ({} hidden, rule {})", Stats::get(&s.reduced_tris[i]), Stats::get(&s.culled_tris[i]), if lod.opts.remove_unseen_faces { lod.opts.hidden_rule.text() } else { "off".into() });
        }
    }
    if let Some(t) = lod.opts.terrain.as_deref()
        && let Some(b) = &t.btr
    {
        let missing = b.missing.lock().unwrap().len();
        if missing > 0 {
            println!("  terrain: {} .btr files used, {missing} not found (triangles over them are kept)", b.loaded());
        }
    }
}

/// Prints the build counters.
fn print_counts(s: &Stats) {
    println!(
        "  placements {}, missing meshes {}, tree billboards {} (without a FlatTextures line {}), grass instances {} (unmapped {}), passthru shapes {}, HD shapes {}, shapes split at 65,535 {}, AltTextures applied {}, parts atlased {} (re-cut {}, cut at tile edges {}, generated on repeat tiles {}), VC-whitened {}",
        Stats::get(&s.placed),
        Stats::get(&s.missing_meshes),
        Stats::get(&s.billboards),
        Stats::get(&s.billboards_missing),
        Stats::get(&s.grass_instances),
        Stats::get(&s.grass_unmapped),
        Stats::get(&s.passthru),
        Stats::get(&s.hd_shapes),
        Stats::get(&s.splits),
        Stats::get(&s.alt_textures),
        Stats::get(&s.atlased_parts),
        Stats::get(&s.reuv_parts),
        Stats::get(&s.overshoot_parts),
        Stats::get(&s.repeat_tiled_parts),
        Stats::get(&s.vc_whitened)
    );
}

pub fn run_with(p: &Profile, a: &Args) -> Result<()> {
    run_in(p, a, None)
}

/// [`run_with`] with the worldspaces already scanned (for the LAND heights of the hidden-face
/// and water tests). `worlds` must be the scan of `p.load_order` (the same open profile).
pub fn run_with_worlds(p: &Profile, a: &Args, worlds: &[lodforge_esp::Worldspace]) -> Result<()> {
    run_in(p, a, Some(worlds))
}

/// `worlds`: the scan of `p.load_order`, or `None` to scan it for each export.
fn run_in(p: &Profile, a: &Args, worlds: Option<&[lodforge_esp::Worldspace]>) -> Result<()> {
    let total = Instant::now();
    let vfs = &p.vfs;
    let mode = CompareMode::from_args(a);
    let jobs = load_exports(a)?;
    if a.grass.is_some() != a.grass_map.is_some() {
        bail!("grass LOD needs both --grass (the cache folder) and --grass-map");
    }
    // LOD models can be absolute paths (DynDOLOD's templates); everything else comes from the VFS.
    let read = |path: &str| -> Option<Vec<u8>> { if Path::new(path).is_absolute() { std::fs::read(path).ok() } else { vfs.read(path).ok().flatten() } };
    let mut written_total = 0;
    let mut runtime = RuntimeState::default();
    let job_count = jobs.len();
    for (export, atlas) in &jobs {
        let t0 = Instant::now();
        let world = export.worldspace.clone();
        let out_dir = a.out.join("meshes").join("terrain").join(&world).join("Objects");
        std::fs::create_dir_all(&out_dir)?;
        let grid = lod_grid(vfs, &world, export);
        let mut opts = stage_options(p, a, export, &world, grid, worlds)?;
        if let Some(rt) = &a.runtime {
            let mut inst = rt.instancing(&export.season);
            let counts = inst.count_world(&export.statics, |r| opts.alt_textures.has_ref(&r.ref_id));
            if export.season.is_empty() {
                print_instancing_candidates(&world, export, &inst, &counts, &opts.alt_textures, &read);
            }
            if inst.min_copies > 0 {
                inst.world_counts = std::sync::Arc::new(counts);
            }
            opts.instancing = Some(inst);
        }
        let lod = ObjectLod::new(export, atlas, opts, grid, &read);
        let load_ms = t0.elapsed().as_millis();
        if !lod.missing_models.is_empty() {
            println!("  {} LOD models not found, e.g. {}", lod.missing_models.len(), lod.missing_models.iter().take(3).cloned().collect::<Vec<_>>().join(", "));
        }
        if !lod.warnings.is_empty() {
            println!("  {} model import warnings, e.g. {}", lod.warnings.len(), lod.warnings[0]);
        }

        let t = Instant::now();
        let mut built = Vec::new();
        let mut copied: Vec<String> = Vec::new();
        let mut copied_quads: Vec<lodforge_objlod::Quad> = Vec::new();
        let quads = lod.quads();
        for level in lod.levels() {
            if a.level.is_some_and(|l| l != level) {
                continue;
            }
            let only: Vec<String> = a.only.as_deref().map(|s| s.split(',').map(|q| q.trim().to_string()).filter(|q| !q.is_empty()).collect()).unwrap_or_default();
            let mut qs: Vec<_> = quads.iter().filter(|q| q.level == level && (only.is_empty() || only.iter().any(|o| *o == format!("{}.{}.{}", q.level, q.x, q.y)))).copied().collect();
            // DynDOLOD season exports: unchanged quads are copies of the default season.
            qs.retain(|q| {
                if !lod.season_copy(q) || a.dry_run {
                    return true;
                }
                let (from, to) = (out_dir.join(file_name(&world, q, None)), out_dir.join(file_name(&world, q, Some(&export.season))));
                if std::fs::copy(&from, &to).is_ok() {
                    copied.push(file_name(&world, q, Some(&export.season)));
                    copied_quads.push(*q);
                    false
                } else {
                    true
                }
            });
            built.extend(lod.build_level(&qs));
        }
        let build_ms = t.elapsed().as_millis();

        let t = Instant::now();
        let season = (!export.season.is_empty()).then_some(export.season.as_str());
        built.par_iter().try_for_each(|b| -> Result<()> {
            let bytes = b.nif.to_bytes()?;
            if !a.dry_run {
                std::fs::write(out_dir.join(file_name(&world, &b.quad, season)), bytes)?;
            }
            Ok(())
        })?;
        // The object height map (spec 7.1 / 12.4): the LOD4 quads' cells merged by maximum,
        // default season only (`CreateHeightMap` in the export header).
        if season.is_none() && built.iter().any(|b| b.heights.is_some()) {
            write_height_map(&mut built, &out_dir, &world, a)?;
        }
        if let Some(rt) = &a.runtime {
            runtime.write_statics(a, rt, &world, export, &lod, &built, &copied_quads)?;
        }
        let write_ms = t.elapsed().as_millis();
        written_total += built.len();
        let s = &lod.stats;
        println!(
            "{world}{} [{:?}]: {} references ({} outside the grid, {} without a model), atlas map {} rows, models + buckets {load_ms} ms; {} BTOs built{} in {build_ms} ms, written in {write_ms} ms",
            season.map(|s| format!(" [{s}]")).unwrap_or_default(),
            export.dialect,
            export.statics.len(),
            lod.buckets.outside,
            lod.buckets.without_model,
            atlas.len(),
            built.len(),
            if copied.is_empty() { String::new() } else { format!(" + {} copied from the default season", copied.len()) },
        );
        print_levels(&lod);
        if a.hidden_study {
            if let Some(g) = &a.golden {
                hidden_study(&lod, &built, g, &world)?;
            } else {
                bail!("--hidden-study needs --golden");
            }
        }
        print_counts(s);
        if let Some(g) = &a.golden {
            compare_dir(&out_dir, g, &built.iter().map(|b| file_name(&world, &b.quad, season)).chain(copied.iter().cloned()).collect::<Vec<_>>(), mode)?;
            for name in &a.explain {
                explain(&out_dir.join(name), &g.join(name), mode)?;
            }
        }
    }
    println!("{job_count} export(s), {written_total} BTOs; total {} ms", total.elapsed().as_millis());
    Ok(())
}

/// LAND heights and water of a worldspace from the profile's load order.
fn land_heights(p: &Profile, worlds: Option<&[lodforge_esp::Worldspace]>, world: &str, south_west: (i32, i32)) -> Result<TerrainHeights> {
    let scanned;
    let worlds = match worlds {
        Some(w) => w,
        None => {
            scanned = lodforge_esp::scan_worldspaces(&p.load_order)?;
            &scanned[..]
        }
    };
    let w = worlds.iter().find(|w| w.editor_id.eq_ignore_ascii_case(world)).with_context(|| format!("worldspace {world} not in the load order"))?;
    let parent = w.parent.and_then(|pid| worlds.iter().find(|x| x.form_id == pid));
    Ok(TerrainHeights::from_load_order(&p.load_order, w, parent, south_west, 32)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        args: Args,
    }

    #[test]
    fn defaults_match_the_command_line() {
        use clap::Parser;
        // Only the required argument.
        let Cli { args: parsed } = Cli::parse_from(["object-lod", "--instance", "X"]);
        let default = Args::default();
        // Every field is named, so a new one does not compile until it is compared here.
        let Args { profile, export, seasons, atlas, terrain, hidden_rule, no_hidden, reuv, loose_atlas_uv, hidden_study, out, golden, level, only, explain, compare_only, dry_run, flavor, tolerant, geometry_only, side_files, grid, grass, grass_map, grass_flat, grass_density, runtime } = default;
        // `--instance` is required and has no default.
        assert_eq!(profile.instance, PathBuf::new());
        assert_eq!(parsed.profile.instance, PathBuf::from("X"));
        assert_eq!((profile.profile, profile.game, profile.exclude_mod, profile.exclude_plugin), (parsed.profile.profile, parsed.profile.game, parsed.profile.exclude_mod, parsed.profile.exclude_plugin));
        assert_eq!((export, seasons, atlas, terrain, hidden_rule), (parsed.export, parsed.seasons, parsed.atlas, parsed.terrain, parsed.hidden_rule));
        assert_eq!((no_hidden, reuv, loose_atlas_uv, hidden_study, dry_run, tolerant, geometry_only), (parsed.no_hidden, parsed.reuv, parsed.loose_atlas_uv, parsed.hidden_study, parsed.dry_run, parsed.tolerant, parsed.geometry_only));
        assert_eq!((out, golden, level, only, explain, compare_only), (parsed.out, parsed.golden, parsed.level, parsed.only, parsed.explain, parsed.compare_only));
        assert!(flavor == parsed.flavor);
        assert_eq!((side_files, grid, grass, grass_map, grass_flat, grass_density), (parsed.side_files, parsed.grid, parsed.grass, parsed.grass_map, parsed.grass_flat, parsed.grass_density));
        assert!(runtime.is_none() && parsed.runtime.is_none());
    }
}
