//! `lodforge lod-models` and the `build --lod-models` stage: LOD models generated from the full
//! models (`lodforge-lodmodel`) for the bases DynDOLOD's rules would give object LOD but no LOD
//! model is installed for, so a build does not need DynDOLOD Resources
//! (docs/re/own-lod-resources.md).
//!
//! Output: `meshes\lod\lodforge\<folder of the full model>\<stem>_lod_<N>.nif` in a Data folder,
//! the names DynDOLOD's own LOD model discovery uses (`Folder4=meshes\lod`, bare file name), plus
//! `<stem>_<CRC32>_lod_<N>.nif` where several different full models share a file name. A cache
//! folder keyed by the full model's CRC32 and the generator version avoids regenerating.
//!
//! A door or gate that some reference flags open by default (REFR ONAM) also gets open-state
//! levels, `<stem>_lfopen[_<CRC32>]_lod_<N>.nif`, generated in the pose at the end of the model's
//! `Open` sequence; the export gives those references the open models
//! (`Resolver::open_columns`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;

use lodforge_dyndolod::assign::OPEN_INFIX;
use lodforge_dyndolod::lodmodels::{LodIndex, Snow, crc32, lod_set};
use lodforge_dyndolod::rules::{Level, select_mask_rule};
use lodforge_esp::Worldspace;
use lodforge_esp::record::FLAG_DELETED;

use crate::dyndolod_build::Config;
use crate::profile::{Profile, ProfileArgs};

/// Selection policy: the smallest base size (largest OBND extent times the largest reference
/// scale, game units) that gets a generated model level 0, 1, 2.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    pub min_size: [f32; 3],
    /// Generate every level the rules ask for, also where an installed LOD model exists (for
    /// comparisons; written under `meshes\lod\lodforge` all the same).
    pub all: bool,
}

pub const DEFAULT_MIN_SIZE: [f32; 3] = [256.0, 512.0, 1024.0];

/// Minimum sizes with `keep` level coverage: LOD8 and LOD16 models down to about 3 px where
/// their level starts (128 units at 57,344, 256 at 147,456 with a 100 degree field of view at
/// 3440 px), so objects stay in the distance instead of dropping out at the LOD4 or LOD8 edge.
/// LOD4 keeps 256: a base without any installed LOD model below that size stays without LOD.
pub const KEEP_MIN_SIZE: [f32; 3] = [256.0, 128.0, 256.0];

/// The generated-model minimum sizes: `--lod-model-min-size` (`v`, missing levels take its last
/// value), else [`KEEP_MIN_SIZE`] with `keep` level coverage and [`DEFAULT_MIN_SIZE`] without.
pub fn min_size(v: Option<&[f32]>, keep: bool) -> [f32; 3] {
    match v {
        Some(v) if !v.is_empty() => [0, 1, 2].map(|k| v.get(k).or(v.last()).copied().unwrap_or(0.0)),
        _ if keep => KEEP_MIN_SIZE,
        _ => DEFAULT_MIN_SIZE,
    }
}

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    pub profile: ProfileArgs,
    #[arg(long, value_delimiter = ',', default_value = "Tamriel")]
    pub worlds: Vec<String>,
    /// DynDOLOD's `Edit Scripts\DynDOLOD` folder (default: `<instance>\tools\DynDOLOD\Edit Scripts\DynDOLOD`).
    #[arg(long)]
    pub dyndolod_config: Option<PathBuf>,
    #[arg(long, default_value = "Medium")]
    pub preset: String,
    /// Data folder to write the models into.
    #[arg(long)]
    pub out: PathBuf,
    /// Cache folder (default: none).
    #[arg(long)]
    pub cache: Option<PathBuf>,
    /// Smallest base size for levels 0, 1, 2 (comma separated; default as `build`).
    #[arg(long, value_delimiter = ',')]
    pub min_size: Option<Vec<f32>>,
    /// `build --level-coverage` (`auto`: `keep` with `--preset High`).
    #[arg(long, value_enum, default_value = "auto")]
    pub level_coverage: crate::dyndolod_build::LevelCoverage,
    /// Generate every level the rules use, also where a LOD model is installed.
    #[arg(long)]
    pub all: bool,
    /// Plan as `build --lod-models` does: the generic LOD models (base game archives, DynDOLOD
    /// Resources) do not count as installed.
    #[arg(long)]
    pub prefer_generated: bool,
    /// Compare triangle counts and coverage with the LOD models of this mod (e.g. DynDOLOD
    /// Resources), read from `<instance>\mods\<name>` (never copied).
    #[arg(long)]
    pub reference_mod: Option<String>,
    /// Geometric error limit per level 0, 1, 2 in game units (default: `lodforge_lodmodel::LEVELS`).
    #[arg(long, value_delimiter = ',')]
    pub max_error: Option<Vec<f32>>,
    /// Triangle cap per level as a share of the source.
    #[arg(long, value_delimiter = ',')]
    pub max_ratio: Option<Vec<f32>>,
    /// Write per-model results as JSON.
    #[arg(long)]
    pub json: Option<PathBuf>,
}

/// Level parameters with command-line overrides.
pub fn level_params(max_error: Option<&[f32]>, max_ratio: Option<&[f32]>) -> [lodforge_lodmodel::LevelParams; 3] {
    let mut l = lodforge_lodmodel::LEVELS;
    for (k, p) in l.iter_mut().enumerate() {
        if let Some(v) = max_error.and_then(|v| v.get(k).or(v.last())) {
            p.max_error = *v;
        }
        if let Some(v) = max_ratio.and_then(|v| v.get(k).or(v.last())) {
            p.max_ratio = *v;
        }
    }
    l
}

/// One full model to make LOD levels for.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Item {
    /// Data-relative full model path, lower-case.
    pub model: String,
    pub stem: String,
    pub crc: u32,
    /// Name prefix of the output files: `<stem>` or `<stem>_<CRC32>`.
    pub name: String,
    /// Model levels to generate.
    pub levels: Vec<u8>,
    /// Size used for the policy (game units).
    pub size: f32,
    /// OBND extent (x, y, z) times the largest reference scale.
    pub extent: [f32; 3],
    pub refs: usize,
    pub bases: Vec<String>,
    /// References flagged open by default (REFR ONAM): the model also gets open-state levels.
    pub open_refs: usize,
}

impl Item {
    /// Name prefix of the open-state output files: `<stem>_lfopen` or `<stem>_lfopen_<CRC32>`.
    pub fn open_name(&self) -> String {
        if self.name == self.stem { format!("{}{OPEN_INFIX}", self.stem) } else { format!("{}{OPEN_INFIX}_{:08x}", self.stem, self.crc) }
    }
}

/// Bases the rules give object LOD levels to that have no installed LOD model for them.
pub fn plan(p: &Profile, c: &Config, worlds: &[&Worldspace], policy: &Policy) -> Vec<Item> {
    // Per base: references, the largest scale, references open by default.
    let mut used: HashMap<u32, (usize, f32, usize)> = HashMap::new();
    // The bases a season swaps a base to stand where its references do. Left out, a seasonal
    // base kept the installed models its record names while the default base got generated
    // ones (Seasonal Landscapes' WRCloudDistrictTerrainLODSUM: a full model without the terrace
    // at the top of Dragonsreach's stairs under a hand-made LOD model with it).
    let mut seasonal: HashMap<u32, Vec<u32>> = HashMap::new();
    for (a, b) in c.swaps.swaps.values().flat_map(|secs| secs.values()).flat_map(|m| m.iter()) {
        let v = seasonal.entry(*a).or_default();
        if !v.contains(b) {
            v.push(*b);
        }
    }
    for w in worlds {
        for q in w.refs.values() {
            if q.flags & FLAG_DELETED != 0 {
                continue;
            }
            for base in std::iter::once(q.base).chain(seasonal.get(&q.base).into_iter().flatten().copied()) {
                let e = used.entry(base).or_insert((0, 0.0, 0));
                e.0 += 1;
                e.1 = e.1.max(if q.has_scale { q.scale } else { 1.0 });
                e.2 += usize::from(q.open_by_default);
            }
        }
    }
    // Per full model: the levels any of its bases needs.
    #[allow(clippy::type_complexity)]
    let mut by_model: BTreeMap<String, (HashSet<u8>, [f32; 3], usize, Vec<String>, usize)> = BTreeMap::new();
    crate::dyndolod_build::with_resolver(p, c, |r| {
        for (id, (refs, scale, open)) in &used {
            let Some(b) = c.bases.get(id) else { continue };
            if lodforge_dyndolod::assign::is_tree(b) || b.model.is_empty() {
                continue;
            }
            let edid = b.editor_id.to_ascii_lowercase();
            if c.ignore_edid.iter().any(|e| edid.contains(e.as_str())) {
                continue;
            }
            let model = lodforge_dyndolod::bases::model_path(&b.model);
            if !policy.all && skip_model(&model) {
                continue;
            }
            let below = model.strip_prefix("meshes\\").unwrap_or(&model).to_string();
            // The rule as it would apply if every model level existed.
            let Some(rule) = select_mask_rule(&c.rules, &below, false, &|l| !matches!(l, Level::Billboard(_) | Level::None)) else { continue };
            // With generated LOD preferred, the generic models (index fallback) do not count as
            // installed, and every level they gave this base is generated whatever its size.
            // That holds for the generic models a base record names itself too (MNAM, looked up
            // as files rather than through the index): counted as installed, they left a base
            // with generic models at the levels its MNAM names and generated ones at the rest
            // (farmhouses: DynDOLOD Resources' model at LOD4 and LOD8, a generated one at LOD16).
            // A level counts as installed only where discovery's own choice is not generic: a mod's
            // same-named model that discovery passes over does not count.
            let lod = if c.prefer_generated_lod {
                let exists = |path: &str| (r.exists)(path) && !c.index.is_generic(path);
                let mut lod = lodforge_dyndolod::assign::Resolver { exists: &exists, ..*r }.resolve(b);
                lod.levels = lod.levels.map(|l| l.filter(|p| !c.index.is_generic(p)));
                lod
            } else {
                r.resolve(b)
            };
            let had = match c.index.fallback().filter(|_| c.prefer_generated_lod) {
                Some(fb) => lodforge_dyndolod::assign::Resolver { index: fb, ..*r }.resolve(b).levels.map(|l| l.is_some()),
                None => [false; 4],
            };
            if std::env::var("LODFORGE_PLAN_TRACE").is_ok_and(|t| edid.contains(&t.to_ascii_lowercase())) {
                eprintln!("plan-trace {} {model} rule {:?} lod {:?} base game {had:?} scale {scale}", b.editor_id, rule.levels, lod.levels);
            }
            let ext = [0, 1, 2].map(|k| f32::from(b.bounds[k + 3]) - f32::from(b.bounds[k]));
            let size = ext.iter().copied().fold(0.0f32, f32::max) * scale;
            let mut need = HashSet::new();
            // `keep` level coverage: a billboard this (non-tree) base cannot have is its model level.
            for (l, choice) in rule.levels[..3].iter().enumerate() {
                let choice = match *choice {
                    Level::Billboard(_) if c.keep_levels => Level::Model(l as u8),
                    other => other,
                };
                if let Level::Model(k) = choice
                    && k < 3
                    && (policy.all || lod.levels[usize::from(k)].is_none())
                    && (size >= policy.min_size[usize::from(k)] || had[usize::from(k)])
                {
                    need.insert(k);
                }
            }
            if need.is_empty() {
                continue;
            }
            let e = by_model.entry(model).or_insert((HashSet::new(), [0.0; 3], 0, Vec::new(), 0));
            e.0.extend(need);
            for k in 0..3 {
                e.1[k] = e.1[k].max(ext[k] * scale);
            }
            e.2 += refs;
            e.3.push(b.editor_id.clone());
            e.4 += open;
        }
    });
    // CRC32 of each full model (the original one for a PGPatcher-patched mesh, as discovery
    // uses it); several full models with one file name get CRC-named outputs.
    #[allow(clippy::type_complexity)]
    let models: Vec<(String, (HashSet<u8>, [f32; 3], usize, Vec<String>, usize))> = by_model.into_iter().collect();
    let crcs: Vec<Option<u32>> = models.par_iter().map(|(m, _)| p.vfs.read(m).ok().flatten().map(|b| c.parallax.discovery_crc(m, crc32(&b)))).collect();
    let mut stems: HashMap<String, HashSet<u32>> = HashMap::new();
    for ((m, _), crc) in models.iter().zip(&crcs) {
        if let Some(c) = crc {
            stems.entry(stem_of(m)).or_default().insert(*c);
        }
    }
    let mut out = Vec::new();
    for ((model, (levels, extent, refs, bases, open_refs)), crc) in models.into_iter().zip(crcs) {
        let size = extent.iter().copied().fold(0.0f32, f32::max);
        let Some(crc) = crc else { continue };
        let stem = stem_of(&model);
        let name = if stems[&stem].len() > 1 { format!("{stem}_{crc:08x}") } else { stem.clone() };
        let mut levels: Vec<u8> = levels.into_iter().collect();
        levels.sort_unstable();
        // (Collected in hash order.)
        let mut bases = bases;
        bases.sort();
        out.push(Item { model, stem, crc, name, levels, size, extent, refs, bases, open_refs });
    }
    out
}

/// Models that never get a generated static LOD model: markers (invisible in game) and
/// effects (animated or effect-shader meshes, which belong to dynamic LOD).
fn skip_model(model: &str) -> bool {
    let name = model.rsplit('\\').next().unwrap_or(model);
    name.contains("marker") || model.contains("\\markers\\") || model.contains("\\effects\\")
}

fn stem_of(model: &str) -> String {
    model.rsplit('\\').next().unwrap_or(model).trim_end_matches(".nif").to_string()
}

/// `meshes\lod\lodforge\<folder of the full model below meshes>\`.
fn out_dir(model: &str) -> String {
    let below = model.strip_prefix("meshes\\").unwrap_or(model);
    let dir = below.rsplit_once('\\').map(|(d, _)| d).unwrap_or("");
    if dir.is_empty() { "meshes\\lod\\lodforge".into() } else { format!("meshes\\lod\\lodforge\\{dir}") }
}

/// One generated level.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Made {
    pub path: String,
    pub level: u8,
    pub source_triangles: usize,
    pub triangles: usize,
    pub cached: bool,
    /// An open-state level (the model's `Open` sequence played to its end).
    pub open: bool,
}

#[derive(Debug, Default)]
pub struct Report {
    pub made: Vec<(usize, Made)>,
    pub failed: Vec<(String, String)>,
}

/// Writes a generated model below `out`.
fn write_model(out: &Path, rel: &str, data: &[u8]) -> Result<(), String> {
    let dest = out.join(rel);
    std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&dest, data).map_err(|e| e.to_string())
}

/// Writes a cache file through a temporary file and a rename, so a build stopped half way
/// through never leaves a cut-short entry under the final name.
fn cache_put(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}-{}.tmp", std::process::id(), SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let tmp = PathBuf::from(tmp);
    let r = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// A cached model, if its file is a NIF that parses: anything else is a miss.
fn cache_get(path: &Path) -> Option<Vec<u8>> {
    let data = std::fs::read(path).ok()?;
    lodforge_nif::parse(&data).ok()?;
    Some(data)
}

/// The `<source triangles> <triangles>` file beside a cached model.
fn cache_stats_path(key: &Path) -> PathBuf {
    key.with_extension("stats")
}

/// One level through the cache: the cached model when its entry is whole (the model and its
/// triangle counts), else what `make` generates, which is then cached. Returns the bytes, the
/// source and result triangle counts and whether the cache had it.
fn cached_level(key: Option<&Path>, make: impl FnOnce() -> Result<(Vec<u8>, lodforge_lodmodel::Stats), String>) -> Result<(Vec<u8>, usize, usize, bool), String> {
    let hit = key.and_then(|k| {
        let stats = std::fs::read_to_string(cache_stats_path(k)).ok()?;
        let mut n = stats.split_whitespace().map(str::parse::<usize>);
        let (Some(Ok(source)), Some(Ok(triangles))) = (n.next(), n.next()) else { return None };
        Some((cache_get(k)?, source, triangles, true))
    });
    if let Some(hit) = hit {
        return Ok(hit);
    }
    let (data, st) = make()?;
    if let Some(k) = key {
        // The counts first: an entry counts once its model is there.
        let _ = cache_put(&cache_stats_path(k), format!("{} {}", st.source_triangles, st.triangles).as_bytes()).and_then(|_| cache_put(k, &data));
    }
    Ok((data, st.source_triangles, st.triangles, false))
}

/// Generates the planned levels into `out` (a Data folder), through `cache` when given.
pub fn generate(p: &Profile, items: &[Item], out: &Path, cache: Option<&Path>, params: &[lodforge_lodmodel::LevelParams; 3]) -> Report {
    let results: Vec<(usize, Result<Vec<Made>, String>)> = items
        .par_iter()
        .enumerate()
        .map(|(i, it)| {
            let r = (|| -> Result<Vec<Made>, String> {
                let bytes = p.vfs.read(&it.model).ok().flatten().ok_or("full model missing")?;
                let mut made = Vec::new();
                let dir = out_dir(&it.model);
                // The key holds what the model is made from: the bytes read here (a PGPatcher-patched
                // mesh has another CRC than `it.crc`, which names the output), the level's
                // parameters and the name the shapes get.
                let bytes_crc = crc32(&bytes);
                let key = |k: u8, name: &str, suffix: &str| cache.map(|c| c.join(format!("v{}", lodforge_lodmodel::GENERATOR_VERSION)).join(format!("{bytes_crc:08x}_{k}_{:08x}{suffix}.nif", crc32(format!("{:?}|{name}", params[usize::from(k)]).as_bytes()))));
                for &k in &it.levels {
                    let rel = format!("{dir}\\{}_lod_{k}.nif", it.name);
                    let (data, source_triangles, triangles, cached) = cached_level(key(k, &it.name, "").as_deref(), || lodforge_lodmodel::generate(&bytes, &params[usize::from(k)], &it.name).map_err(|e| format!("{e:?}")))?;
                    write_model(out, &rel, &data)?;
                    made.push(Made { path: rel, level: k, source_triangles, triangles, cached, open: false });
                }
                // Open-state levels for a door or gate some reference begins open: the model in
                // the pose at the end of its `Open` sequence (none for a model without one).
                if it.open_refs > 0
                    && let Ok(nif) = lodforge_nif::parse(&bytes)
                    && let Some(pose) = lodforge_lodmodel::open_pose(&nif)
                {
                    let open_name = it.open_name();
                    for &k in &it.levels {
                        let rel = format!("{dir}\\{open_name}_lod_{k}.nif");
                        let (data, source_triangles, triangles, cached) = cached_level(key(k, &open_name, "_open").as_deref(), || {
                            let (n, st) = lodforge_lodmodel::generate_nif_posed(&nif, &params[usize::from(k)], &open_name, Some(&pose)).map_err(|e| format!("{e:?}"))?;
                            Ok((n.to_bytes().map_err(|e| e.to_string())?, st))
                        })?;
                        write_model(out, &rel, &data)?;
                        made.push(Made { path: rel, level: k, source_triangles, triangles, cached, open: true });
                    }
                }
                Ok(made)
            })();
            (i, r)
        })
        .collect();
    let mut rep = Report::default();
    for (i, r) in results {
        match r {
            Ok(m) => rep.made.extend(m.into_iter().map(|m| (i, m))),
            Err(e) => rep.failed.push((items[i].model.clone(), e)),
        }
    }
    rep
}

/// LOD models of a mod folder (reference for comparisons): an index over its `meshes`.
fn reference_index(root: &Path) -> LodIndex {
    let mut paths = Vec::new();
    let mut stack = vec![(root.join("meshes"), "meshes".to_string())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            let r = format!("{rel}\\{n}");
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push((e.path(), r));
            } else if n.ends_with(".nif") {
                paths.push(r);
            }
        }
    }
    LodIndex::scan(paths.iter().map(String::as_str), &["meshes".to_string()], &[], &Default::default())
}

fn find_dir_ci(root: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(root).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name)).map(|e| e.path())
}

fn nif_triangles(path: &Path) -> usize {
    std::fs::read(path).ok().and_then(|b| lodforge_nif::parse(&b).ok()).map(|n| n.blocks.iter().map(|b| if let lodforge_nif::Block::TriShape(s) = b { s.triangles.len() } else { 0 }).sum()).unwrap_or(0)
}

pub fn run(a: &Args) -> Result<()> {
    let t = Instant::now();
    let p = a.profile.open()?;
    let dir = a.dyndolod_config.clone().unwrap_or_else(|| a.profile.instance.join(r"tools\DynDOLOD\Edit Scripts\DynDOLOD"));
    let mut c = Config::load(&p, &dir, &a.preset, false)?;
    c.keep_levels = a.level_coverage.keeps(&a.preset);
    if a.prefer_generated {
        c.prefer_generated_lod = true;
        c.rescan(&p);
    }
    let all_worlds = lodforge_esp::scan_worldspaces(&p.load_order)?;
    let worlds: Vec<&Worldspace> = a.worlds.iter().filter_map(|n| all_worlds.iter().find(|w| w.editor_id.eq_ignore_ascii_case(n))).collect();
    let min_size = min_size(a.min_size.as_deref(), c.keep_levels);
    let policy = Policy { min_size, all: a.all };
    let items = plan(&p, &c, &worlds, &policy);
    let n_levels: usize = items.iter().map(|i| i.levels.len()).sum();
    println!("plan: {} full models, {} levels, {} references (min size {:?}) in {} ms", items.len(), n_levels, items.iter().map(|i| i.refs).sum::<usize>(), min_size, t.elapsed().as_millis());
    let t = Instant::now();
    let params = level_params(a.max_error.as_deref(), a.max_ratio.as_deref());
    let rep = generate(&p, &items, &a.out, a.cache.as_deref(), &params);
    let gen_ms = t.elapsed().as_millis();
    let mut src = [0usize; 3];
    let mut ours = [0usize; 3];
    let mut count = [0usize; 3];
    for (_, m) in rep.made.iter().filter(|(_, m)| !m.open) {
        let k = usize::from(m.level);
        src[k] += m.source_triangles;
        ours[k] += m.triangles;
        count[k] += 1;
    }
    println!(
        "generated {} files in {gen_ms} ms ({} from cache, {} open-state for {} models), {} models failed",
        rep.made.len(),
        rep.made.iter().filter(|(_, m)| m.cached).count(),
        rep.made.iter().filter(|(_, m)| m.open).count(),
        items.iter().filter(|i| i.open_refs > 0).count(),
        rep.failed.len()
    );
    for k in 0..3 {
        println!("  level {k}: {:>5} models, {:>9} source triangles -> {:>8} ({:.1}%), {:.0} per model", count[k], src[k], ours[k], 100.0 * ours[k] as f64 / src[k].max(1) as f64, ours[k] as f64 / count[k].max(1) as f64);
    }
    for (m, e) in rep.failed.iter().take(10) {
        println!("  failed {m}: {e}");
    }
    let mut rows: Vec<serde_json::Value> = Vec::new();
    if let Some(name) = &a.reference_mod {
        let root = a.profile.instance.join("mods").join(name);
        let ridx = reference_index(&root);
        let mroot = find_dir_ci(&root, "meshes").unwrap_or(root.join("meshes"));
        // Per level: models where both exist, triangles ours vs reference; coverage both ways.
        let mut both = [0usize; 3];
        let mut ours_t = [0usize; 3];
        let mut ref_t = [0usize; 3];
        let mut only_ours = [0usize; 3];
        let mut covered = 0usize;
        let mut sizes: BTreeMap<u32, [usize; 2]> = BTreeMap::new();
        let made_by: HashMap<(usize, u8), &Made> = rep.made.iter().map(|(i, m)| ((*i, m.level), m)).collect();
        for (i, it) in items.iter().enumerate() {
            let rl = lod_set(&ridx, &it.stem, Some(it.crc), [Snow::None; 4], false);
            let has_ref = rl.iter().any(Option::is_some);
            let bucket = (it.size.max(1.0).log2().floor() as u32).min(16);
            let e = sizes.entry(bucket).or_default();
            e[0] += 1;
            e[1] += usize::from(has_ref);
            let mut rt = [0usize; 3];
            for &k in &it.levels {
                let ku = usize::from(k);
                let Some(m) = made_by.get(&(i, k)) else { continue };
                match &rl[ku] {
                    Some(r) => {
                        let rel = r.strip_prefix("meshes\\").unwrap_or(r);
                        let tris = nif_triangles(&mroot.join(rel));
                        rt[ku] = tris;
                        both[ku] += 1;
                        ours_t[ku] += m.triangles;
                        ref_t[ku] += tris;
                    }
                    None => only_ours[ku] += 1,
                }
            }
            if has_ref {
                covered += 1;
            }
            if a.json.is_some() {
                rows.push(serde_json::json!({ "item": it, "reference_levels": rl, "reference_triangles": rt }));
            }
        }
        println!("\nagainst {name}: {covered}/{} planned models have a reference LOD model", items.len());
        for k in 0..3 {
            println!(
                "  level {k}: {:>5} with both, triangles ours {:>8} vs reference {:>8} (x{:.2}); {:>5} ours only",
                both[k], ours_t[k], ref_t[k], ours_t[k] as f64 / ref_t[k].max(1) as f64, only_ours[k]
            );
        }
        println!("  planned models by size (2^n units): share with a reference model");
        for (b, [n, r]) in &sizes {
            println!("    2^{b:<2} {n:>5} models, {r:>5} with reference ({:.0}%)", 100.0 * *r as f64 / (*n).max(1) as f64);
        }
    }
    if let Some(j) = &a.json {
        let made: Vec<serde_json::Value> = rep.made.iter().map(|(i, m)| serde_json::json!({ "model": items[*i].model, "made": m })).collect();
        std::fs::write(j, serde_json::to_vec_pretty(&serde_json::json!({ "items": rows, "made": made }))?).with_context(|| format!("writing {}", j.display()))?;
    }
    Ok(())
}

/// Tab-separated field of an export reference line that holds its LOD4 model; the LOD8 and
/// LOD16 models follow.
const EXPORT_MODEL_FIELD: usize = 13;

/// What [far_from_lod0] did.
#[derive(Debug, Default)]
pub struct FarReport {
    /// Reference lines (all seasons) whose LOD8/16 model columns were replaced.
    pub lines: usize,
    /// Generated models (data-relative paths).
    pub written: Vec<String>,
    pub failed: Vec<(String, String)>,
}

/// The diffuse textures (lower case, `textures\...`) of a model's visible lighting shapes.
fn model_diffuses(p: &Profile, model: &str) -> Option<(Vec<String>, usize)> {
    let bytes = p.vfs.read(&model.to_ascii_lowercase()).ok().flatten()?;
    let nif = lodforge_nif::parse(&bytes).ok()?;
    let mut out = Vec::new();
    let mut tris = 0;
    for b in &nif.blocks {
        let lodforge_nif::Block::TriShape(s) = b else { continue };
        if s.av.flags & 1 != 0 {
            continue;
        }
        tris += s.triangles.len();
        let Some(lodforge_nif::Block::LightingShader(l)) = s.shader_property.and_then(|r| nif.blocks.get(r as usize)) else { continue };
        let Some(lodforge_nif::Block::TextureSet(t)) = l.texture_set.and_then(|r| nif.blocks.get(r as usize)) else { continue };
        if let Some(d) = t.first().filter(|d| !d.is_empty()) {
            out.push(lodforge_objlod::export::texture_key(d));
        }
    }
    Some((out, tris))
}

/// Far LOD models rebuilt from the LOD4 model. A reference whose LOD8/16 model (`_lod_1`,
/// `_lod_2`) shows a pre-baked LOD texture (`textures\lod\...`) none of its LOD4 model's shapes
/// use switches texture, UV layout and normal map at the LOD4 -> LOD8 boundary: mountain cliffs
/// show the current (e.g. PBR) mountain texture up close and a vanilla-look bake from a LOD
/// texture pack beyond (`textures\lod\mtncliff04lod.dds`). For those, the LOD4 model is
/// simplified to the triangle budget of the shipped far model, keeping its textures, UVs and
/// shape names (so AltTextures apply as at LOD4), written to
/// `meshes\lod\lodforge\far\<stem>_<crc>_far<level>.nif`, and the export's columns are pointed at
/// it. Returns what was replaced; the caller adds `written` to the VFS.
pub fn far_from_lod0(p: &Profile, exports: &mut crate::dyndolod_build::WorldExport, out: &Path, cache: Option<&Path>) -> FarReport {
    let norm = |m: &str| m.trim().to_ascii_lowercase().replace('/', "\\");
    // Candidate (LOD4 model, level, far model) pairs.
    let mut pairs: HashSet<(String, usize, String)> = HashSet::new();
    for s in &exports.seasons {
        for l in &s.lines {
            let c0 = norm(&l.columns[0]);
            if !c0.ends_with(".nif") || c0.contains("passthru_lod") || c0.contains("glow_lod") {
                continue;
            }
            for k in 1..=2 {
                let ck = norm(&l.columns[k]);
                if ck.ends_with(".nif") && ck != c0 {
                    pairs.insert((c0.clone(), k, ck));
                }
            }
        }
    }
    let models: HashSet<String> = pairs.iter().flat_map(|(a, _, b)| [a.clone(), b.clone()]).collect();
    let info: HashMap<String, (Vec<String>, usize)> = models.into_par_iter().filter_map(|m| model_diffuses(p, &m).map(|d| (m, d))).collect();
    let baked = |t: &str| t.starts_with("textures\\lod\\");
    let wanted: Vec<(String, usize, String)> = pairs
        .into_iter()
        .filter(|(c0, _, ck)| {
            let (Some((d0, _)), Some((dk, _))) = (info.get(c0), info.get(ck)) else { return false };
            !d0.is_empty() && !dk.is_empty() && d0.iter().all(|t| !baked(t)) && dk.iter().all(|t| baked(t) && !d0.contains(t))
        })
        .collect();
    let mut rep = FarReport::default();
    // Generate per (LOD4 model, level, budget).
    let made: Vec<((String, usize, String), Result<String, String>)> = wanted
        .par_iter()
        .map(|(c0, k, ck)| {
            let r = (|| -> Result<String, String> {
                let bytes = p.vfs.read(c0).ok().flatten().ok_or("LOD4 model missing")?;
                let (_, t0) = info[c0];
                let (_, tk) = info[ck];
                let base = lodforge_lodmodel::LEVELS[*k];
                let params = lodforge_lodmodel::LevelParams { max_ratio: (tk as f32 / t0.max(1) as f32).clamp(0.02, 1.0), min_triangles: 8, permissive: false, ..base };
                let stem = c0.rsplit('\\').next().unwrap_or(c0).trim_end_matches(".nif").to_string();
                // The stem keeps `_lod_0`: the model stays an HD LOD model (DynDOLOD's `IsHDMeshMask`),
                // so its HD-style vertex alpha keeps meaning the snow mask of the HD snow shader.
                let rel = format!("meshes\\lod\\lodforge\\far\\{stem}_{:08x}_far{k}.nif", crc32(format!("{c0}|{ck}").as_bytes()));
                let key = cache.map(|c| c.join(format!("v{}", lodforge_lodmodel::GENERATOR_VERSION)).join("far").join(format!("{:08x}_{k}_{:08x}.nif", crc32(&bytes), crc32(format!("{params:?}|{stem}").as_bytes()))));
                let data = match key.as_deref().and_then(cache_get) {
                    Some(d) => d,
                    None => {
                        let (d, _) = lodforge_lodmodel::generate_keep_names(&bytes, &params, &stem).map_err(|e| format!("{e:?}"))?;
                        if let Some(k) = &key {
                            let _ = cache_put(k, &d);
                        }
                        d
                    }
                };
                let dest = out.join(rel.replace('\\', "/"));
                std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
                std::fs::write(&dest, &data).map_err(|e| e.to_string())?;
                Ok(rel)
            })();
            ((c0.clone(), *k, ck.clone()), r)
        })
        .collect();
    let mut replace: HashMap<(String, usize, String), String> = HashMap::new();
    for (key, r) in made {
        match r {
            Ok(rel) => {
                rep.written.push(rel.clone());
                replace.insert(key, rel);
            }
            Err(e) => rep.failed.push((key.0, e)),
        }
    }
    rep.written.sort();
    // Columns and the export text (fields `EXPORT_MODEL_FIELD` + k of a reference line).
    for s in &mut exports.seasons {
        let mut by_ref: HashMap<String, [Option<String>; 3]> = HashMap::new();
        for l in &mut s.lines {
            let c0 = norm(&l.columns[0]);
            let mut new: [Option<String>; 3] = Default::default();
            for k in 1..=2 {
                if let Some(rel) = replace.get(&(c0.clone(), k, norm(&l.columns[k]))) {
                    l.columns[k] = rel.clone();
                    new[k] = Some(rel.clone());
                }
            }
            if new.iter().any(Option::is_some) {
                rep.lines += 1;
                by_ref.insert(format!("{:08X}", l.ref_id), new);
            }
        }
        if by_ref.is_empty() {
            continue;
        }
        let text: Vec<String> = s
            .text
            .split("\r\n")
            .map(|line| {
                let Some(new) = line.split('\t').next().and_then(|id| by_ref.get(id)) else { return line.to_string() };
                let mut f: Vec<String> = line.split('\t').map(str::to_string).collect();
                for (k, n) in new.iter().enumerate() {
                    if let (Some(n), Some(field)) = (n, f.get_mut(EXPORT_MODEL_FIELD + k)) {
                        *field = n.clone();
                    }
                }
                f.join("\t")
            })
            .collect();
        s.text = text.join("\r\n");
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dyndolod_build::LevelCoverage;

    #[test]
    fn cache_entries_must_be_whole() {
        let dir = std::env::temp_dir().join(format!("lodforge-lodmodel-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let key = dir.join("v0").join("00000000_0_00000000.nif");
        let mut nif = lodforge_nif::Nif::new();
        nif.add_block(lodforge_nif::Block::Node(Default::default()));
        let good = nif.to_bytes().unwrap();
        let make = |d: &[u8]| {
            let d = d.to_vec();
            move || Ok((d, lodforge_lodmodel::Stats { source_triangles: 12, triangles: 4, ..Default::default() }))
        };
        // A miss generates and stores; the next call is a hit with the same counts.
        assert_eq!(cached_level(Some(&key), make(&good)).unwrap(), (good.clone(), 12, 4, false));
        assert_eq!(cached_level(Some(&key), || Err("not generated again".into())).unwrap(), (good.clone(), 12, 4, true));
        assert!(std::fs::read_dir(key.parent().unwrap()).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")));
        // A model cut short is a miss and is replaced.
        std::fs::write(&key, &good[..good.len() / 2]).unwrap();
        assert!(cache_get(&key).is_none());
        assert_eq!(cached_level(Some(&key), make(&good)).unwrap().3, false);
        assert_eq!(cache_get(&key), Some(good.clone()));
        // So is one without its counts.
        std::fs::remove_file(cache_stats_path(&key)).unwrap();
        assert_eq!(cached_level(Some(&key), make(&good)).unwrap().3, false);
        // No cache: always generated.
        assert_eq!(cached_level(None, make(&good)).unwrap().3, false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_coverage_and_min_sizes() {
        assert!(LevelCoverage::Auto.keeps("High"));
        assert!(LevelCoverage::Auto.keeps("high"));
        assert!(!LevelCoverage::Auto.keeps("Medium"));
        assert!(LevelCoverage::Keep.keeps("Low"));
        assert!(!LevelCoverage::Rules.keeps("High"));
        assert_eq!(min_size(None, false), DEFAULT_MIN_SIZE);
        assert_eq!(min_size(None, true), KEEP_MIN_SIZE);
        assert_eq!(min_size(Some(&[]), true), KEEP_MIN_SIZE);
        // An explicit --lod-model-min-size wins; missing levels take its last value.
        assert_eq!(min_size(Some(&[100.0, 200.0]), true), [100.0, 200.0, 200.0]);
        assert_eq!(min_size(Some(&[64.0]), false), [64.0; 3]);
    }
}
