//! `lodforge runtime-trees`: rewrites only the trees files (`<World>[.<SEASON>].trees.bin`) of an
//! earlier `build --runtime lodforge` output, from a fresh DynDOLOD-mode export and the impostor
//! sets already in that output (`textures\LODForge\Impostors\<World>\impostors.json`). No texgen,
//! impostor bake, object LOD or occlusion runs, so it takes minutes, not a full build.
//!
//! The profile must show the earlier output (its generated LOD models and billboards decide the
//! export's LOD4 columns, as in the build), e.g. a profile with that mod enabled.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};

use crate::profile::ProfileArgs;

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    pub profile: ProfileArgs,
    /// The earlier build output (Data folder or MO2 mod folder) with the impostor sets.
    #[arg(long)]
    pub data: PathBuf,
    /// Where to write `SKSE\Plugins\LODForgeRuntime\*.trees.bin` (default: `--data`).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Worldspaces; default: every worldspace with an impostor set in `--data`.
    #[arg(long, value_delimiter = ',')]
    pub worlds: Vec<String>,
    #[arg(long, value_delimiter = ',')]
    pub seasons: Vec<String>,
    /// Rule preset of the build the output came from (default: the one its `Build.txt` records,
    /// else Medium, as `build`).
    #[arg(long)]
    pub preset: Option<String>,
    /// "Child > parent" setting of that build (default: the one its `Build.txt` records, else Low).
    #[arg(long)]
    pub child_parent: Option<String>,
    /// zstd level for the sections (0 = uncompressed).
    #[arg(long, default_value_t = 3)]
    pub zstd: i32,
    /// Re-bake the impostor sets into `--out` first (every runtime tree base, as `build
    /// --runtime lodforge` does) instead of reading the ones in `--data`.
    #[arg(long)]
    pub bake: bool,
    /// DynDOLOD folder for the bake (`_static` replacements); default `<instance>\tools\DynDOLOD`.
    #[arg(long)]
    pub dyndolod: Option<PathBuf>,
    #[command(flatten)]
    pub impostor_opts: crate::impostors::Opts,
    /// Skip the near-tier mesh pack (`TreeMeshes.bin` + tree atlas pages).
    #[arg(long)]
    pub no_pack: bool,
    /// Largest tree atlas tile per source texture.
    #[arg(long, default_value_t = 512)]
    pub tree_atlas_tile: u32,
}

/// An impostor set read back from `impostors.json` as the trees selection needs it.
pub fn set_from_index(p: &crate::profile::Profile, path: &std::path::Path) -> Result<crate::impostors::SetReport> {
    let index: lodforge_impostor::manifest::Index = serde_json::from_slice(&std::fs::read(path).with_context(|| format!("reading {}", path.display()))?)?;
    let mut set = crate::impostors::SetReport::default();
    for (i, t) in index.types.iter().enumerate() {
        for b in &t.bases {
            if let Ok(local) = u32::from_str_radix(&b.form_id, 16)
                && let Some(id) = lodforge_dyndolod::bases::global_id(&p.load_order, &b.plugin, local)
            {
                set.base_index.insert(id, i as u32);
            }
        }
        set.types.push(crate::impostors::TypeReport { name: t.name.clone(), model: t.model.clone(), model_crc32: u32::from_str_radix(&t.model_crc32, 16).unwrap_or(0), ..Default::default() });
    }
    Ok(set)
}

pub fn run(a: &Args) -> Result<()> {
    let t0 = Instant::now();
    let p = a.profile.open()?;
    let out = a.out.clone().unwrap_or_else(|| a.data.clone());
    // Keep the earlier build's token, so the rewritten files match the ones left in place.
    let has_build_txt = |d: &std::path::Path| crate::instances::out_dir(d).join(crate::instances::BUILD_TXT).is_file();
    crate::instances::init_build_token(if has_build_txt(&out) { &out } else { &a.data });
    let sets_dir = a.data.join("textures").join("LODForge").join("Impostors");
    let worlds: Vec<String> = if a.worlds.is_empty() {
        let mut v: Vec<String> = std::fs::read_dir(&sets_dir).with_context(|| format!("listing {}", sets_dir.display()))?.flatten().filter(|e| e.path().join("impostors.json").is_file()).filter_map(|e| e.file_name().to_str().map(str::to_string)).collect();
        v.sort();
        v
    } else {
        a.worlds.clone()
    };
    let dir = a.profile.dyndolod_config_dir();
    // The configuration the output was built with (its `Build.txt`; the defaults for an output
    // that records none), with what the command line names; the trees are always in the export.
    let mut settings = crate::dyndolod_build::BuildSettings::of_output(if has_build_txt(&out) { &out } else { &a.data });
    if let Some(preset) = &a.preset {
        settings.preset = preset.clone();
    }
    if let Some(child_parent) = &a.child_parent {
        settings.child_parent = child_parent.clone();
    }
    settings.ultra = true;
    let c = crate::dyndolod_build::Config::for_build(&p, &dir, &settings)?;
    let all = lodforge_esp::scan_worldspaces(&p.load_order)?;
    let seasons: Vec<lodforge_seasons::Season> = a.seasons.iter().filter_map(|s| crate::object_export::season_from_code(s)).collect();
    let names = crate::instances::FormNames::new(&p);
    let write = lodforge_instances::WriteOptions { zstd: (a.zstd > 0).then_some(a.zstd), crc: true };
    let mut mesh_cache = HashMap::new();
    let mut textures = crate::instances::TextureIndex::default();
    // The impostor type list each world's trees used before this run (`TTYP` of its default
    // `.trees.bin`): other files (`.dyn.bin` offset 46) refer to types by index, so a changed
    // list makes them stale unless they are regenerated.
    let old_fp = |world: &str| -> Option<String> {
        let name = format!("{world}.trees.bin");
        let path = [crate::instances::out_dir(&out).join(&name), crate::instances::out_dir(&a.data).join(&name)].into_iter().find(|q| q.is_file())?;
        let f = lodforge_instances::trees::TreeFile::from_bytes(&std::fs::read(path).ok()?).ok()?;
        Some(crate::runtime_dyn::fingerprint_of(f.types.iter().map(|t| (t.name.as_str(), t.model_crc32))))
    };
    let mut changed: Vec<String> = Vec::new();
    for world in &worlds {
        let t = Instant::now();
        let before = old_fp(world);
        let Some(ws) = all.iter().find(|w| w.editor_id.eq_ignore_ascii_case(world)) else {
            println!("{world}: not in the load order, skipped");
            continue;
        };
        let h = crate::dyndolod_build::header(&p, &c, ws, "", &a.profile.game_dir().join("Data"), "");
        let we = crate::dyndolod_build::with_resolver(&p, &c, |r| -> Result<_> {
            let copies = crate::child_copies::for_world(&p, &c, r, &all, ws, &settings.child_parent);
            crate::dyndolod_build::export_world(&p, &c, r, ws, &seasons, &h, &copies)
        })?;
        let set = if a.bake {
            let bases = crate::instances::runtime_bases(&c, ws, &we.seasons);
            let dyndolod = a.dyndolod.clone().unwrap_or_else(|| a.profile.dyndolod_dir());
            crate::impostors::build_stage(&p, &dyndolod, &out, world, &a.seasons, &a.impostor_opts, &bases)?
        } else {
            set_from_index(&p, &sets_dir.join(world).join("impostors.json"))?
        };
        let now = crate::runtime_dyn::impostor_fingerprint(&set);
        if before.as_deref() != Some(now.as_str()) {
            println!("  {world}: impostor type list changed ({} -> {now}, {} types)", before.as_deref().unwrap_or("none"), set.types.len());
            changed.push(world.clone());
        }
        for s in &we.seasons {
            let mut st = crate::instances::select_trees(&c, ws, s, &names, &set);
            crate::instances::fill_meshes(&p, &a.data, &mut st.file, &mut mesh_cache, &mut textures);
            let (path, size) = crate::instances::write_trees(&out, &st, write)?;
            let used: Vec<usize> = (0..st.file.types.len()).filter(|&i| st.file.types[i].references > 0).collect();
            let with: Vec<&usize> = used.iter().filter(|&&i| !st.file.meshes[i].model.is_empty()).collect();
            let refs_with: u32 = with.iter().map(|&&i| st.file.types[i].references).sum();
            let generated = with.iter().filter(|&&&i| st.file.meshes[i].generated).count();
            let unresolved = with.iter().flat_map(|&&i| &st.file.meshes[i].shapes).filter(|s| s.diffuse.is_empty()).count();
            println!(
                "  {}: {} trees, {} without an impostor; near-tier meshes for {} of {} used types ({generated} generated), {refs_with} trees; {unresolved} shapes without a diffuse; {:.2} MB",
                path.file_name().and_then(|n| n.to_str()).unwrap_or_default(),
                st.file.records(),
                st.kept.no_impostor,
                with.len(),
                used.len(),
                size as f64 / 1e6
            );
        }
        println!("{world} done in {:.1} s", t.elapsed().as_secs_f64());
    }
    if !a.no_pack {
        let rep = crate::tree_pack::build(&p, &out, &crate::tree_pack::Settings { tile_cap: a.tree_atlas_tile, ..Default::default() }, write)?;
        println!("tree {}", rep.summary());
    }
    if !changed.is_empty() {
        // New type indices: a new token, and every file that refers to types is regenerated
        // (`.dyn.bin` tree items retyped from their bases) and restamped, so no file of the
        // old token can pair with the new type list.
        if out != a.data {
            let (src, dst) = (crate::instances::out_dir(&a.data), crate::instances::out_dir(&out));
            for e in std::fs::read_dir(&src).into_iter().flatten().flatten() {
                let target = dst.join(e.file_name());
                if e.path().is_file() && !target.exists() {
                    std::fs::copy(e.path(), &target)?;
                }
            }
        }
        let token = crate::instances::new_token();
        let root = if a.bake { &out } else { &a.data };
        let (files, retyped, stamped) = crate::runtime_dyn::retype_and_restamp(&p, root, &out, &token)?;
        println!("impostor types changed in {}: new token {token}; {files} .dyn.bin rewritten ({retyped} tree items retyped), {stamped} other files stamped, Build.txt written", changed.join(", "));
    }
    println!("runtime-trees finished in {:.1} s", t0.elapsed().as_secs_f64());
    Ok(())
}
