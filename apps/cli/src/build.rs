//! `lodforge build`: the whole LOD job in one command. For every selected worldspace: terrain
//! meshes, terrain textures (diffuse + normal; seasons as deltas of the default), object LOD by
//! DynDOLOD's rules (export, atlas + textures, BTOs, clipped against the fresh terrain meshes;
//! see `dyndolod_build`) and tree LOD, for the default season and any extra seasons, then
//! DynDOLOD.esm/.esp and Occlusion.esp. Output goes to a Data folder or straight into an MO2 mod
//! (`--mo2-mod`). `--json` prints one JSON object per finished stage.
//!
//! Earlier LOD output enabled in the profile (mods LODForge generated, DynDOLOD output) and the
//! DynDOLOD plugins are left out of the input. So is an earlier build's output in the output
//! folder itself: the stages see only the files this run wrote (`own_output`), plus
//! DynDOLOD.esm/.esp for their form ids and run token, so a rebuild in place writes the same
//! files as a fresh build.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, bail};

use lodforge_esp::scan_worldspaces;

use crate::profile::{Profile, ProfileArgs};

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    pub profile: ProfileArgs,
    /// Worldspaces (EditorIDs); default: every worldspace with a lodsettings file.
    #[arg(long, value_delimiter = ',')]
    pub worlds: Vec<String>,
    /// Extra seasons (SPR, SUM, AUT, WIN) besides the default one.
    #[arg(long, value_delimiter = ',')]
    pub seasons: Vec<String>,
    /// Output Data folder.
    #[arg(long, conflicts_with = "mo2_mod")]
    pub out: Option<PathBuf>,
    /// Write into `<instance>\mods\<name>` (created with a meta.ini; enable it in MO2 yourself,
    /// or pass --enable).
    #[arg(long)]
    pub mo2_mod: Option<String>,
    /// With --mo2-mod: also enable the mod at the top of the profile's modlist.txt (MO2 must be
    /// closed).
    #[arg(long)]
    pub enable: bool,
    #[arg(long)]
    pub no_terrain: bool,
    /// Leave cells without LAND flat instead of filling them from the terrain LOD meshes the game
    /// ships (terrain meshes and underside; docs/re/terrain-lod-spec.md 2.3).
    #[arg(long)]
    pub no_lod_fill: bool,
    #[arg(long)]
    pub no_objects: bool,
    #[arg(long)]
    pub no_trees: bool,
    /// Run a TexGen stage first: tree billboards (and the rendered trunk billboards DynDOLOD uses)
    /// from the load order into the output, used by the tree LOD stage.
    #[arg(long)]
    pub texgen: bool,
    /// DynDOLOD folder for the TexGen stage (`_static` replacements, overrides, trunk models);
    /// defaults to `<instance>\tools\DynDOLOD`. Read only.
    #[arg(long)]
    pub dyndolod: Option<PathBuf>,
    /// Print one JSON line per finished stage.
    #[arg(long)]
    pub json: bool,
    /// Accepted so existing command lines and the UI keep working: `dyndolod` (object LOD by
    /// DynDOLOD's rules, with dynamic LOD plugins and occlusion) is the only mode. (Not hidden:
    /// the UI passes it and accepts only the flags `build --help` lists.)
    #[arg(long, value_enum, default_value = "dyndolod")]
    pub mode: Mode,
    #[command(flatten)]
    pub dyn_opts: crate::dyndolod_build::Opts,
    /// Read earlier LOD output enabled in the profile too (by default mods LODForge generated and
    /// DynDOLOD output are left out).
    #[arg(long)]
    pub keep_lod_mods: bool,
    /// Terrain LOD texture mip chains: `full` (default), `golden` (xLODGen's saved settings: LOD4
    /// diffuse only) or `none`.
    #[arg(long, value_enum, default_value = "full")]
    pub terrain_mips: crate::terrain_textures::TerrainMips,
    /// Terrain LOD texture resampling: `hq` (default; no cell grid, linear-light diffuse,
    /// renormalised normals) or `xlodgen` (as the golden xLODGen run).
    #[arg(long, value_enum, default_value = "hq")]
    pub terrain_filter: crate::terrain_textures::TerrainFilter,
    /// LOD32 (world map) terrain settings: `step` (2048 px textures, gamma 1.25, mesh quality 0;
    /// the default) or `golden` (the golden xLODGen run: 512 px, gamma 1.0, quality 10).
    #[arg(long, value_enum, default_value = "step")]
    pub lod32: crate::terrain_textures::Lod32,
    /// Colour scale for every LOD texture made from a PBR albedo: the `...linear.dds` copies,
    /// the stitched LOD8/16 textures, atlas tiles, rendered LOD textures, the runtime's bakes and
    /// (unless `--terrain-pbr-scale` says otherwise) the terrain LOD. 0.65 (default) is
    /// DynDOLOD's hardcoded value; 1 keeps the albedo (skyrim-cs-base 2026-12-01: LOD4 drawing
    /// the raw albedo looked like the full models, the 0.65 levels behind it darker).
    #[arg(long, default_value_t = lodforge_dds::DEFAULT_PBR_SCALE)]
    pub pbr_scale: f32,
    /// Colour scale for PBR landscape albedo in the terrain LOD textures; default: `--pbr-scale`
    /// (1 keeps the albedo unchanged, as xLODGen).
    #[arg(long)]
    pub terrain_pbr_scale: Option<f32>,
    /// Tone of the stitched object LOD textures (the LOD8/16 mini atlases): `flat` (the default;
    /// every texture keeps its source's brightness, so distant rocks and buildings match the
    /// full textures LOD4 shows) or `dyndolod` (TexGen's rule brightness and gamma columns,
    /// which darken e.g. mountain textures by 14% below LOD4).
    #[arg(long, value_enum, default_value = "flat")]
    pub lod_texture_tone: LodTextureTone,
    /// With `--lod-texture-tone flat`: how far (0..1) a pre-baked LOD texture that only LOD8+
    /// models use (e.g. `textures\lod\mtncliff04lod.dds` from a LOD texture pack) is moved
    /// toward the mean colour of the LOD4 textures of the same references. 0 leaves such bakes
    /// as shipped; 1 matches the texture means outright, which looks too bright because the
    /// LOD4 shapes also carry darkening vertex colours.
    #[arg(long, default_value_t = 0.5)]
    pub far_lod_match: f32,
    /// Keep the shipped LOD8/16 models everywhere. By default a reference whose LOD8/16 model
    /// shows a pre-baked LOD texture its LOD4 model does not use (mountain cliffs with a LOD
    /// texture pack) gets LOD8/16 models simplified from its LOD4 model instead, so texture,
    /// UVs and normal map stay the same across the LOD4 -> LOD8 switch.
    #[arg(long)]
    pub keep_far_lod_models: bool,
    /// Material setup of the list. `pbr` (Community Shaders with PBR): pbr_lod texture twins,
    /// PBR texture sets and linear copies from the textures\pbr\ sources. `standard` (non-PBR:
    /// ENB complex material, parallax or vanilla): plain textures only, textures\pbr\ sources
    /// ignored. LOD carries no complex-material or parallax maps in either case, so `standard`
    /// is simply "not PBR" (`complex` is accepted as an alias). Complex grass is detected per
    /// shader either way.
    #[arg(long, value_enum, default_value = "pbr")]
    pub materials: Materials,
    #[command(flatten)]
    pub rt: crate::instances::Opts,
    /// Also bake hemi-octahedral tree impostors for the LODForge runtime, per worldspace under
    /// `textures\LODForge\Impostors\<World>\` (docs/runtime/impostors.md).
    #[arg(long)]
    pub impostors: bool,
    #[command(flatten)]
    pub impostor_opts: crate::impostors::Opts,
    /// Print one JSON document describing every build option and stage id, and do nothing else
    /// (for front ends; needs no other option).
    #[arg(long)]
    pub describe: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, clap::ValueEnum)]
pub enum Mode {
    Dyndolod,
}

/// `--lod-texture-tone`: whether the stitched LOD textures take TexGen's per-rule tone.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, clap::ValueEnum)]
pub enum LodTextureTone {
    #[default]
    Flat,
    Dyndolod,
}

/// `--materials`: which texture variants the DynDOLOD path makes and names.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, clap::ValueEnum)]
pub enum Materials {
    /// Community Shaders with PBR (`textures\pbr\` sources, `pbr_lod` twins, `linear.dds` copies).
    #[default]
    Pbr,
    /// Non-PBR (ENB complex material, parallax or vanilla shading): plain textures only.
    #[value(alias = "complex")]
    Standard,
}

impl Materials {
    pub fn pbr(self) -> bool {
        self == Materials::Pbr
    }
}

/// Stage ids: the `stage` member of the `--json` events (`build --describe` lists them).
pub(crate) mod stage {
    pub const TEXGEN: &str = "texgen";
    pub const TEXGEN_STITCHED: &str = "texgen-stitched";
    pub const DYNDOLOD_CONFIG: &str = "dyndolod-config";
    pub const LOD_MODELS: &str = "lod-models";
    pub const TREE_MODELS: &str = "tree-models";
    pub const TERRAIN_MESHES: &str = "terrain-meshes";
    pub const RUNTIME_HEIGHTFIELD: &str = "runtime-heightfield";
    pub const TERRAIN_TEXTURES: &str = "terrain-textures";
    pub const IMPOSTORS: &str = "impostors";
    pub const DYNDOLOD_EXPORT: &str = "dyndolod-export";
    pub const RUNTIME_TREES: &str = "runtime-trees";
    pub const FAR_LOD_MODELS: &str = "far-lod-models";
    pub const GRASS: &str = "grass";
    pub const DYNDOLOD_ATLAS: &str = "dyndolod-atlas";
    pub const PBR_LINEAR: &str = "pbr-linear";
    pub const OBJECTS_ATLAS: &str = "objects-atlas";
    pub const OBJECTS: &str = "objects";
    pub const RUNTIME_GRASS: &str = "runtime-grass";
    pub const TREES: &str = "trees";
    pub const UNDERSIDE: &str = "underside";
    pub const RUNTIME_DYN: &str = "runtime-dyn";
    pub const DETAIL_BAKE: &str = "detail-bake";
    pub const TREE_PACK: &str = "tree-pack";
    pub const GRASS_LOD1: &str = "grass-lod1";
    pub const PLUGINS: &str = "plugins";
    pub const OCCLUSION: &str = "occlusion";

    /// Every stage a build can run, roughly in the order a build runs them (the terrain stages
    /// run beside the others, on their own thread).
    pub const ALL: [&str; 26] = [
        TEXGEN,
        TEXGEN_STITCHED,
        DYNDOLOD_CONFIG,
        LOD_MODELS,
        TREE_MODELS,
        TERRAIN_MESHES,
        RUNTIME_HEIGHTFIELD,
        TERRAIN_TEXTURES,
        IMPOSTORS,
        DYNDOLOD_EXPORT,
        RUNTIME_TREES,
        FAR_LOD_MODELS,
        GRASS,
        DYNDOLOD_ATLAS,
        PBR_LINEAR,
        OBJECTS_ATLAS,
        OBJECTS,
        RUNTIME_GRASS,
        TREES,
        UNDERSIDE,
        RUNTIME_DYN,
        DETAIL_BAKE,
        TREE_PACK,
        GRASS_LOD1,
        PLUGINS,
        OCCLUSION,
    ];
}

/// A value as JSON text (strings escaped by serde_json).
pub(crate) fn js<T: serde::Serialize + ?Sized>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|_| "null".into())
}

/// One JSON object on one line, its members in the order given; each value is JSON text
/// ([`js`]). The event lines are written this way, not through a map or a derived struct,
/// because their member order and number formats are part of what front ends and logs have
/// seen so far.
pub(crate) fn json_object(members: &[(&str, String)]) -> String {
    let body: Vec<String> = members.iter().map(|(k, v)| format!("{}:{v}", js(k))).collect();
    format!("{{{}}}", body.join(","))
}

/// The `begin` event: a stage starts (`t`: milliseconds since the build started).
fn begin_line(world: &str, stage: &str, season: Option<&str>, t: u128) -> String {
    json_object(&[("event", js("begin")), ("world", js(world)), ("stage", js(stage)), ("season", js(&season)), ("t", js(&t))])
}

/// The `stage` event: a stage ended well after `ms` milliseconds; `bc7` is
/// `lodforge_gpu::bc7_stats::snapshot` (seconds with two decimals, pixels as megapixels, calls).
fn stage_line(world: &str, stage: &str, season: Option<&str>, ms: u128, t: u128, bc7: (f64, u64, u64)) -> String {
    let (bs, bpx, bn) = bc7;
    json_object(&[("event", js("stage")), ("world", js(world)), ("stage", js(stage)), ("season", js(&season)), ("ms", js(&ms)), ("t", js(&t)), ("bc7_s", format!("{bs:.2}")), ("bc7_mpx", js(&(bpx / 1_000_000))), ("bc7_calls", js(&bn))])
}

/// The `done` event: the build ended after `ms` milliseconds with `failed` failed stages.
fn done_line(ms: u128, failed: usize) -> String {
    json_object(&[("event", js("done")), ("ms", js(&ms)), ("failed", js(&failed))])
}

/// The first line of the timing log: version and command line.
fn start_line(version: &str, args: &[String]) -> String {
    json_object(&[("event", js("start")), ("version", js(version)), ("args", js(args))])
}

/// A lane's own timing line (not a stage: it goes to the timing log only).
pub(crate) fn lane_line(world: &str, stage: &str, ms: u128) -> String {
    json_object(&[("event", js("lane")), ("world", js(world)), ("stage", js(stage)), ("ms", js(&ms))])
}

/// `--json`: one line when a stage starts, so a front end can show what is running.
pub(crate) fn begin(json: bool, world: &str, stage: &str, season: Option<&str>) {
    let t = START.get_or_init(Instant::now).elapsed().as_millis();
    let line = begin_line(world, stage, season, t);
    timing_log(&line);
    if json {
        println!("{line}");
    }
}

pub(crate) static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Every build's stage events, one JSON line each, in `%LOCALAPPDATA%\LODForge\logs\
/// build-<unix time>.jsonl` (the UI keeps no log, and a slow build is otherwise lost).
static TIMING_LOG: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);

/// Opens the timing log of this build and writes its command line as the first line.
pub(crate) fn open_timing_log() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("LODForge").join("logs");
    std::fs::create_dir_all(&dir).ok()?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let path = dir.join(format!("build-{secs}.jsonl"));
    let f = std::fs::File::create(&path).ok()?;
    *TIMING_LOG.lock().unwrap() = Some(f);
    let args: Vec<String> = std::env::args().skip(1).collect();
    timing_log(&start_line(env!("CARGO_PKG_VERSION"), &args));
    Some(path)
}

pub(crate) fn timing_log(line: &str) {
    use std::io::Write;
    if let Some(f) = TIMING_LOG.lock().unwrap().as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

pub(crate) fn event(json: bool, world: &str, stage: &str, season: Option<&str>, ms: u128) {
    let t = START.get_or_init(Instant::now).elapsed().as_millis();
    let line = stage_line(world, stage, season, ms, t, lodforge_gpu::bc7_stats::snapshot());
    timing_log(&line);
    if json {
        println!("{line}");
    } else {
        println!("== {world} {stage}{} done in {ms} ms", season.map(|s| format!(" [{s}]")).unwrap_or_default());
    }
}

/// What a stage belongs to: the whole build (`all` in the events) or one worldspace.
#[derive(Clone, Copy)]
pub(crate) enum Scope<'a> {
    All,
    World(&'a str),
}

impl Scope<'_> {
    /// The `world` member of the stage's events.
    fn world(&self) -> &str {
        match self {
            Scope::All => "all",
            Scope::World(w) => w,
        }
    }

    /// What a failure of `stage` is listed under: `<stage>`, or `<world> <stage>`.
    fn label(&self, stage: &str) -> String {
        match self {
            Scope::All => stage.to_string(),
            Scope::World(w) => format!("{w} {stage}"),
        }
    }
}

/// What the stage runner reports ([`Stages`]).
pub(crate) enum Emit<'a> {
    Begin { world: &'a str, stage: &'a str, season: Option<&'a str> },
    Done { world: &'a str, stage: &'a str, season: Option<&'a str>, ms: u128 },
    Failed { label: &'a str, error: &'a anyhow::Error },
}

/// A stage that has begun ([`Stages::begin`]) and has to end with [`Stages::done`] or
/// [`Stages::fail`].
pub(crate) struct Running {
    world: String,
    stage: String,
    season: Option<String>,
    label: String,
    t: Instant,
}

/// The stage runner of a build: every stage begins with a `begin` event and ends with a `stage`
/// event or with a line in the failure list (and on stderr). A failed stage does not end the
/// build.
pub(crate) struct Stages {
    failed: Vec<String>,
    sink: Box<dyn for<'e> FnMut(Emit<'e>)>,
}

impl Stages {
    /// The runner of a build: events to stdout (`json`) and the timing log, failures to stderr.
    pub(crate) fn new(json: bool) -> Stages {
        Stages::with_sink(Box::new(move |e| match e {
            Emit::Begin { world, stage, season } => begin(json, world, stage, season),
            Emit::Done { world, stage, season, ms } => event(json, world, stage, season, ms),
            Emit::Failed { label, error } => eprintln!("{label}: {error:#}"),
        }))
    }

    pub(crate) fn with_sink(sink: Box<dyn for<'e> FnMut(Emit<'e>)>) -> Stages {
        Stages { failed: Vec::new(), sink }
    }

    /// Starts a stage whose end the caller decides (a stage with stages of its own inside, or
    /// with steps whose error ends the build); [`Stages::stage`] is the usual way.
    pub(crate) fn begin(&mut self, scope: Scope<'_>, stage: &str, season: Option<&str>) -> Running {
        let t = Instant::now();
        (self.sink)(Emit::Begin { world: scope.world(), stage, season });
        Running { world: scope.world().to_string(), stage: stage.to_string(), season: season.map(str::to_string), label: scope.label(stage), t }
    }

    /// Ends a stage that went well.
    pub(crate) fn done(&mut self, run: Running) {
        (self.sink)(Emit::Done { world: &run.world, stage: &run.stage, season: run.season.as_deref(), ms: run.t.elapsed().as_millis() });
    }

    /// Ends a stage that failed.
    pub(crate) fn fail(&mut self, run: Running, error: anyhow::Error) {
        self.failure(&run.label, &error);
    }

    /// Lists a failure under `label` (a stage's own, or a part of one that fails without
    /// failing the stage).
    pub(crate) fn failure(&mut self, label: &str, error: &anyhow::Error) {
        (self.sink)(Emit::Failed { label, error });
        self.failed.push(format!("{label}: {error}"));
    }

    /// Runs one stage: begin, `f`, then the `stage` event, or the failure when `f` fails
    /// (`None`).
    pub(crate) fn stage<T>(&mut self, scope: Scope<'_>, stage: &str, season: Option<&str>, f: impl FnOnce() -> Result<T>) -> Option<T> {
        let run = self.begin(scope, stage, season);
        match f() {
            Ok(v) => {
                self.done(run);
                Some(v)
            }
            Err(e) => {
                self.fail(run, e);
                None
            }
        }
    }

    pub(crate) fn failed(&self) -> &[String] {
        &self.failed
    }
}

/// The worldspaces of a load order, scanned when first asked for and kept: every stage that
/// needs them reads the same scan.
#[derive(Default)]
pub(crate) struct WorldScan(std::sync::OnceLock<Vec<lodforge_esp::Worldspace>>);

impl WorldScan {
    /// The worldspaces of `lo` (always the same load order for one `WorldScan`).
    pub(crate) fn get(&self, lo: &lodforge_esp::LoadOrder) -> Result<&[lodforge_esp::Worldspace]> {
        if self.0.get().is_none() {
            let worlds = scan_worldspaces(lo)?;
            let _ = self.0.set(worlds);
        }
        Ok(self.loaded())
    }

    /// The scan if it was made, else nothing.
    pub(crate) fn loaded(&self) -> &[lodforge_esp::Worldspace] {
        self.0.get().map_or(&[], Vec::as_slice)
    }
}

/// Worldspaces xLODGen can generate: those with `lodsettings\<world>.lod`.
pub fn lod_worlds(p: &Profile) -> Result<Vec<String>> {
    lod_worlds_of(p, &scan_worldspaces(&p.load_order)?)
}

/// [`lod_worlds`] over worldspaces already scanned from `p`'s load order.
fn lod_worlds_of(p: &Profile, worlds: &[lodforge_esp::Worldspace]) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for w in worlds {
        if !w.editor_id.is_empty() && p.vfs.read(&format!("lodsettings\\{}.lod", w.editor_id))?.is_some() {
            out.push(w.editor_id.clone());
        }
    }
    Ok(out)
}

fn ensure_mo2_mod(a: &Args, name: &str) -> Result<PathBuf> {
    let dir = a.profile.instance.join("mods").join(name);
    std::fs::create_dir_all(&dir)?;
    let meta = dir.join("meta.ini");
    if !meta.exists() {
        std::fs::write(&meta, "[General]\r\nmodid=0\r\nversion=\r\nnewestVersion=\r\ncategory=\r\ninstallationFile=\r\ncomments=Generated by LODForge\r\n")?;
    }
    if a.enable {
        let running = std::process::Command::new("tasklist").args(["/FI", "IMAGENAME eq ModOrganizer.exe", "/NH"]).output().map(|o| String::from_utf8_lossy(&o.stdout).contains("ModOrganizer.exe")).unwrap_or(false);
        if running {
            bail!("MO2 is running; close it before --enable (it rewrites modlist.txt on exit)");
        }
        let ml = a.profile.profile_dir().join("modlist.txt");
        // A list that cannot be read is never rewritten: an empty one would drop every mod.
        let bytes = std::fs::read(&ml).with_context(|| format!("reading {} for --enable", ml.display()))?;
        let text = String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("{} is not UTF-8; not rewritten (enable the mod in MO2 instead of --enable)", ml.display()))?;
        if let Some(out) = modlist_with_enabled(&text, name) {
            // The previous list stays beside it, and the new one replaces it in one step.
            std::fs::write(ml.with_extension("txt.lodforge-bak"), &text).with_context(|| format!("backing up {}", ml.display()))?;
            let tmp = ml.with_extension("txt.lodforge-tmp");
            std::fs::write(&tmp, out).with_context(|| format!("writing {}", tmp.display()))?;
            std::fs::rename(&tmp, &ml).with_context(|| format!("replacing {}", ml.display()))?;
        }
    }
    Ok(dir)
}

/// `modlist.txt` with mod `name` enabled at the top (highest priority), or `None` when it is
/// already enabled. Every other line is kept as it is; a `-name` line is replaced.
fn modlist_with_enabled(text: &str, name: &str) -> Option<String> {
    let line = format!("+{name}");
    if text.lines().any(|l| l.trim_end() == line) {
        return None;
    }
    let mut out = String::new();
    let mut done = false;
    for l in text.lines() {
        if !done && !l.starts_with('#') && l.trim_end() != format!("-{name}") {
            out.push_str(&line);
            out.push_str("\r\n");
            done = true;
        }
        if l.trim_end() != format!("-{name}") {
            out.push_str(l);
            out.push_str("\r\n");
        }
    }
    if !done {
        out.push_str(&line);
        out.push_str("\r\n");
    }
    Some(out)
}

pub fn run(a: &Args) -> Result<()> {
    if a.describe {
        println!("{}", describe());
        return Ok(());
    }
    anyhow::ensure!(a.pbr_scale.is_finite() && a.pbr_scale > 0.0, "--pbr-scale must be above 0");
    lodforge_dds::set_pbr_scale(a.pbr_scale);
    let total = Instant::now();
    START.get_or_init(Instant::now);
    let timing_path = open_timing_log();
    let out = match (&a.out, &a.mo2_mod) {
        (Some(o), _) => o.clone(),
        (None, Some(name)) => ensure_mo2_mod(a, name)?,
        (None, None) => bail!("pass --out <Data folder> or --mo2-mod <name>"),
    };
    let Mode::Dyndolod = a.mode;
    // Next to the output (same volume, so grass cache files can be hard-linked); beside MO2's
    // `mods` folder, not inside it, when the output is a mod.
    let work = a.dyn_opts.work_dir.clone().unwrap_or_else(|| scratch_parent(a, &out).join(format!(".lodforge-work-{}", std::process::id())));
    let mut st = Stages::new(a.json);
    // An error outside a stage ends the build like a failed stage: it is listed, the work
    // folder is removed and the `done` event is still sent. (An error before this point, such as
    // an unreadable modlist.txt with --enable, ends the process without a `done` event.)
    if let Err(e) = run_stages(a, &out, &work, &mut st) {
        st.failure("build", &e);
    }
    if a.dyn_opts.work_dir.is_none() {
        std::fs::remove_dir_all(&work).ok();
    }
    let failed = st.failed();
    let ms = total.elapsed().as_millis();
    timing_log(&done_line(ms, failed.len()));
    for line in finish_lines(a.json, ms, total.elapsed().as_secs_f64(), failed, timing_path.as_deref()) {
        println!("{line}");
    }
    if !failed.is_empty() {
        bail!("{} stage(s) failed", failed.len());
    }
    Ok(())
}

/// What a build prints when it ends: with `--json` the `done` event (once) and where the timing
/// log is, else the summary and the failed stages.
fn finish_lines(json: bool, ms: u128, secs: f64, failed: &[String], timing_path: Option<&std::path::Path>) -> Vec<String> {
    let mut lines = Vec::new();
    if json {
        lines.push(done_line(ms, failed.len()));
        if let Some(p) = timing_path {
            lines.push(json_object(&[("event", js("timing-log")), ("path", js(&p.display().to_string()))]));
        }
    } else {
        if let Some(p) = timing_path {
            lines.push(format!("stage timings: {}", p.display()));
        }
        lines.push(format!("LODForge build finished in {secs:.1} s; {} failed stage(s)", failed.len()));
        lines.extend(failed.iter().map(|f| format!("  {f}")));
    }
    lines
}

/// The folder scratch files go next to: the output's parent, or the MO2 instance when the output
/// is a mod (MO2 lists every folder under `mods` as a mod).
fn scratch_parent(a: &Args, out: &std::path::Path) -> PathBuf {
    if a.mo2_mod.is_some() { a.profile.instance.clone() } else { out.parent().unwrap_or(out).to_path_buf() }
}

/// The cache of generated LOD models: `--lod-model-cache`, else
/// `%LOCALAPPDATA%\LODForge\cache\lod-models` (entries are keyed by source model and settings,
/// so every output shares it).
fn lod_model_cache(a: &Args) -> PathBuf {
    a.dyn_opts.lod_model_cache.clone().unwrap_or_else(|| crate::profile::default_cache_dir("lod-models"))
}

/// DynDOLOD's folder for the TexGen and impostor stages: `--dyndolod`, else the instance's.
fn dyndolod_dir(a: &Args) -> PathBuf {
    a.dyndolod.clone().unwrap_or_else(|| a.profile.dyndolod_dir())
}

/// Whether this build writes DynDOLOD.esm/.esp.
fn writes_plugins(a: &Args) -> bool {
    !a.dyn_opts.no_plugins && !a.dyn_opts.static_lod && !(a.rt.on() && a.rt.runtime_no_dyndolod_plugins)
}

/// The options that decide the DynDOLOD configuration of this build
/// (`dyndolod_build::Config::for_build`; recorded in a runtime output's `Build.txt`).
fn build_settings(a: &Args) -> crate::dyndolod_build::BuildSettings {
    crate::dyndolod_build::BuildSettings {
        preset: a.dyn_opts.preset.clone(),
        child_parent: a.dyn_opts.child_parent.clone(),
        static_lod: a.dyn_opts.static_lod,
        windows: a.dyn_opts.windows,
        child_keep_floating: a.dyn_opts.child_keep_floating,
        // Runtime mode keeps every tree in the export (as Ultra does); the object LOD stage then
        // leaves the runtime trees out of the merged shapes.
        ultra: a.dyn_opts.tree_lod == crate::dyndolod_build::TreeLodMode::Ultra || a.rt.on(),
        pbr: a.materials.pbr(),
        keep_levels: a.dyn_opts.level_coverage.keeps(&a.dyn_opts.preset),
        atlas_max_tile: a.dyn_opts.atlas_max_tile,
        atlas_full_max_tile: a.dyn_opts.atlas_full_max_tile,
    }
}

/// What one worldspace's object LOD export leaves for the stages after the worldspaces: the
/// dynamic LOD plugins and the runtime's `.dyn.bin`.
struct WorldResult {
    world: String,
    dynamic: Vec<lodforge_dyndolod::export::DynamicRef>,
    /// Per season: (base, model) of each dynamic LOD reference in that season.
    seasonal: Vec<(&'static str, std::collections::HashMap<u32, (u32, String)>)>,
    child_copies: Vec<(lodforge_dyndolod::childworld::ChildCopy, String)>,
    lod_refs: Vec<u32>,
    lod_bases: std::collections::HashSet<u32>,
}

/// `--runtime lodforge`: what the stages keep for the LODForge Runtime files.
#[derive(Default)]
struct RuntimeState {
    /// LOD model -> full model of the instanced statics (for the detail bake).
    full_models: std::sync::Arc<std::sync::Mutex<crate::detail_bake::FullModels>>,
    /// Load-order form ids -> plugin names for the instance files.
    form_names: Option<std::sync::Arc<crate::instances::FormNames>>,
    /// The DynDOLOD.esm reference ids of the child-world copies, settled before the object LOD
    /// stage writes the statics (the plugin stage keeps them).
    copy_ids: Option<lodforge_dyndolod::dynplugins::ChildCopyIds>,
    /// Per worldspace, the export's large references -> `.bto` levels with a column.
    large_columns: std::collections::HashMap<String, std::collections::HashMap<u32, u16>>,
    /// Per worldspace, its export lines inside the bounds of a child worldspace that uses its
    /// LOD (the parent copies of the `<Child>.dyn.bin` files), and their draw variants.
    child_lines: std::collections::HashMap<String, Vec<lodforge_dyndolod::export::RefLine>>,
    child_variants: std::collections::HashMap<String, std::collections::HashMap<u32, crate::dyn_export::Variant>>,
    tree_mesh_cache: std::collections::HashMap<String, lodforge_instances::trees::TreeMesh>,
    tex_index: crate::instances::TextureIndex,
    /// Base EditorID -> its full model's snow material, for the runtime's per-base LOD snow;
    /// its alternate textures; Community Shaders' PBR settings for its snow material.
    snow_variants: std::sync::Arc<std::collections::HashMap<String, lodforge_instances::statics::Snow>>,
    alt_variants: std::sync::Arc<std::collections::HashMap<String, Vec<lodforge_dyndolod::bases::AltTexture>>>,
    snow_pbr_variants: std::sync::Arc<std::collections::HashMap<String, lodforge_instances::statics::SnowPbr>>,
}

/// A build between its stages: the inputs every stage reads, the two lanes, and what earlier
/// stages leave for later ones. The stage runner ([`Stages`]: the `--json` flag and the failure
/// list) is passed beside it, so a stage can borrow the context while the runner reports it.
struct Ctx<'a> {
    a: &'a Args,
    /// The input profile: the one asked for without earlier LOD output (the generated plugins
    /// are always left out, see `profile::is_generated_lod_plugin`).
    prof: ProfileArgs,
    /// `prof`, open; the stages add what the build has written to its VFS ([`own_output`]).
    p: Profile,
    out: PathBuf,
    work: PathBuf,
    /// What the output folder held before this build wrote into it.
    before: lodforge_archive::DirSnapshot,
    /// The worldspaces to build (EditorIDs).
    worlds: Vec<String>,
    /// The worldspaces of `p`'s load order.
    scan: WorldScan,
    /// Terrain meshes and textures on their own thread; occlusion per worldspace on another.
    lane: Option<crate::terrain_lane::TerrainLane>,
    occ_lane: Option<crate::occlusion_lane::OcclusionLane>,
    /// DynDOLOD's configuration (`None`: object LOD is off, or the configuration did not load).
    cfg: Option<crate::dyndolod_build::Config>,
    /// The mod the tree report lists as "resources": the profile's DynDOLOD Resources, whatever
    /// its folder is called.
    resources_mod: String,
    /// PBR linear textures named by the AltTextures, and those already written.
    linear: std::collections::BTreeSet<String>,
    linear_done: std::collections::BTreeSet<String>,
    /// Of those, the ones no shape with an alpha property draws: written opaque.
    linear_opaque: std::collections::BTreeSet<String>,
    /// Per worldspace with an object LOD export, in build order.
    results: Vec<WorldResult>,
    /// Per worldspace, the references tree LOD leaves out (object or dynamic LOD has them).
    tree_exclude: std::collections::HashMap<String, std::collections::HashSet<u32>>,
    /// Worldspaces whose terrain underside was built.
    undersides: std::collections::HashSet<String>,
    /// TexGen's mini atlases (installed, or made by --texgen) for the atlas maps.
    mini_rows: Vec<lodforge_texgen::stitch::MiniAtlasRow>,
    /// The tree billboards of the FlatTextures list.
    tree_billboards: Vec<String>,
    rt: RuntimeState,
}

/// Every stage of the build; stage failures go to `st`, an error ends the build.
fn run_stages(a: &Args, out: &std::path::Path, work: &std::path::Path, st: &mut Stages) -> Result<()> {
    let mut cx = open_build(a, out, work)?;
    global_stages(&mut cx, st)?;
    for i in 0..cx.worlds.len() {
        let world = cx.worlds[i].clone();
        world_stages(&mut cx, st, &world);
    }
    runtime_stages(&mut cx, st);
    plugin_stages(&mut cx, st)
}

/// The start of a build: the output folder, the input profile, the worldspaces to build, and the
/// terrain lane (which runs from here on).
fn open_build<'a>(a: &'a Args, out: &std::path::Path, work: &std::path::Path) -> Result<Ctx<'a>> {
    let (out, work) = (out.to_path_buf(), work.to_path_buf());
    // Stages write into the output from the start (the tree report of the object stage comes
    // before any LOD file when the terrain stage is off).
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;
    // Inputs: the profile without earlier LOD output (the generated plugins are always left out,
    // see `profile::is_generated_lod_plugin`).
    let mut prof = a.profile.clone();
    if !a.keep_lod_mods {
        let generated = crate::profile::generated_lod_mods(&prof.instance, &prof.profile);
        prof.exclude_mod.extend(generated);
    }
    if let Some(name) = &a.mo2_mod {
        prof.exclude_mod.push(name.clone());
    }
    prof.exclude_mod.sort();
    prof.exclude_mod.dedup();
    if !a.json && !prof.exclude_mod.is_empty() {
        println!("not read: {}", prof.exclude_mod.join(", "));
    }
    if a.rt.on() && a.dyn_opts.grass == crate::dyndolod_build::GrassMode::Bto {
        bail!("--runtime lodforge draws far grass from .lfg files; leave --grass bto off");
    }
    let p = prof.open()?;
    // What the output folder holds before this build writes into it (an earlier build's output,
    // or anything else). The stages see their own files through the VFS (`own_output` below),
    // never these: a rebuild into the same folder reads the load order, the DynDOLOD.esm/.esp
    // kept for their form ids (`dyndolod_build::previous_plugins`) and, with --no-terrain, the
    // terrain LOD already in the output; nothing else of the earlier output.
    let before = lodforge_archive::DirSnapshot::take(&out).with_context(|| format!("listing {}", out.display()))?;
    if !a.json && !before.is_empty() {
        println!("output folder already holds {} files: not read (only DynDOLOD.esm/.esp for their form ids{})", before.len(), if a.no_terrain { ", and the terrain LOD with --no-terrain" } else { "" });
    }
    let scan = WorldScan::default();
    let worlds = if a.worlds.is_empty() { lod_worlds_of(&p, scan.get(&p.load_order)?)? } else { a.worlds.clone() };
    if !a.json {
        println!("LODForge build: {} worldspace(s) {:?}, seasons {:?}, output {}", worlds.len(), worlds, a.seasons, out.display());
        if a.materials == Materials::Standard {
            println!(r"materials: standard (non-PBR; plain textures, textures\pbr\ sources ignored)");
        }
    }
    // The run token of the runtime files, settled before the terrain lane starts: the lane
    // stamps it into the heightfields, and whoever asks first decides it. Build.txt also records
    // the settings of this build, for the commands that rewrite parts of the output later.
    if a.rt.on() {
        crate::instances::init_build_token(&out);
        crate::instances::set_build_settings(build_settings(a).build_txt_lines());
    }
    // Terrain meshes and textures of every worldspace and season run on their own thread from
    // here on; the object stages wait per worldspace for its meshes. The lane reads the same
    // input as every other stage (`prof`: without earlier LOD output).
    let lane = (!a.no_terrain).then(|| crate::terrain_lane::TerrainLane::start(crate::terrain_lane::LaneArgs { profile: prof.clone(), out: out.clone(), worlds: worlds.clone(), seasons: a.seasons.clone(), mips: a.terrain_mips, filter: a.terrain_filter, lod32: a.lod32, pbr_scale: a.terrain_pbr_scale.unwrap_or(a.pbr_scale), json: a.json, lod_fill: !a.no_lod_fill, heightfield: a.rt.on() }));
    Ok(Ctx { a, prof, p, out, work, before, worlds, scan, lane, occ_lane: None, cfg: None, resources_mod: String::new(), linear: Default::default(), linear_done: Default::default(), linear_opaque: Default::default(), results: Vec::new(), tree_exclude: Default::default(), undersides: Default::default(), mini_rows: Vec::new(), tree_billboards: Vec::new(), rt: RuntimeState::default() })
}

/// The stages before the worldspaces: TexGen, DynDOLOD's configuration (with the generated LOD
/// and tree models), and what runtime mode and occlusion set up from it.
fn global_stages(cx: &mut Ctx<'_>, st: &mut Stages) -> Result<()> {
    let a = cx.a;
    if a.texgen {
        texgen_stages(cx, st)?;
    }
    if a.no_terrain {
        // Object LOD clipping and occlusion use the terrain LOD already in the output (the
        // object LOD stage reads the BTRs from the output folder directly, occlusion through
        // the VFS).
        let rels: Vec<String> = cx
            .worlds
            .iter()
            .flat_map(|w| {
                let dir = cx.out.join("meshes").join("terrain").join(w);
                std::fs::read_dir(&dir).ok().into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str().map(str::to_string)).filter(|f| f.to_ascii_lowercase().ends_with(".btr")).map(move |f| format!("meshes\\terrain\\{w}\\{f}")).collect::<Vec<_>>()
            })
            .collect();
        cx.p.vfs.add_loose_files(&cx.out, rels.iter().map(String::as_str));
    }
    cx.resources_mod = crate::lod_sources::resources_mod(&a.profile, None);
    if !a.no_objects {
        config_stage(cx, st)?;
    }
    runtime_setup(cx)?;
    // Occlusion of each worldspace as soon as its terrain and object LOD are done (Occlusion.esp
    // itself is written at the end).
    cx.occ_lane = (!a.no_objects && !a.dyn_opts.no_occlusion && cx.cfg.is_some()).then(|| crate::occlusion_lane::OcclusionLane::start(cx.prof.clone(), cx.out.clone(), cx.worlds.clone()));
    Ok(())
}

/// `--texgen`: tree billboards, then the stitched LOD textures.
fn texgen_stages(cx: &mut Ctx<'_>, st: &mut Stages) -> Result<()> {
    let a = cx.a;
    st.stage(Scope::All, stage::TEXGEN, None, || texgen_stage(a, &cx.p, &cx.out, &cx.scan));
    // The mini atlases DynDOLOD's LOD models use (textures\lod\..., stitched from full
    // textures by the TexGen rules), so no installed TexGen output is needed.
    st.stage(Scope::All, stage::TEXGEN_STITCHED, None, || {
        let dyndolod = dyndolod_dir(a);
        let reuv = cx.work.join("DynDOLOD_SSE_re-uv-miniatlas.txt");
        let m = lodforge_gpu::Gpu::shared().map_err(anyhow::Error::from).and_then(|gpu| crate::texgen_stitched::stitch_into(&cx.p, gpu, &dyndolod, &cx.out, Some(&reuv), a.materials.pbr(), a.lod_texture_tone == LodTextureTone::Dyndolod))?;
        if !a.json {
            println!("texgen-stitched: {} atlases, {} PBR twins, {} full textures, {} temporaries, {} rendered; {} skipped", m.atlases, m.pbr, m.full, m.temps, m.rendered, m.skipped.len());
            for s in m.skipped.iter().take(10) {
                println!("  skipped {s}");
            }
        }
        Ok(())
    });
    // Later stages read the new billboards and textures through the VFS.
    own_output(&mut cx.p, &cx.out, &cx.before)
}

/// DynDOLOD's configuration, the worldspaces and the FlatTextures list for the object LOD input
/// files, with the generated LOD and tree models as stages of their own inside it. A
/// configuration that does not load fails the stage (`cx.cfg` stays `None`); an error after that
/// ends the build.
fn config_stage(cx: &mut Ctx<'_>, st: &mut Stages) -> Result<()> {
    let a = cx.a;
    let run = st.begin(Scope::All, stage::DYNDOLOD_CONFIG, None);
    let dir = a.dyn_opts.dyndolod_config.clone().unwrap_or_else(|| a.profile.dyndolod_config_dir());
    let mut c = match crate::dyndolod_build::Config::for_build(&cx.p, &dir, &build_settings(a)) {
        Ok(c) => c,
        Err(e) => {
            st.fail(run, e);
            return Ok(());
        }
    };
    if !a.json {
        println!("DynDOLOD configuration: {} rules, {} LOD models, preset {}, level coverage {}", c.rules.len(), c.index.len(), a.dyn_opts.preset, if c.keep_levels { "keep" } else { "rules" });
    }
    cx.scan.get(&cx.p.load_order)?;
    if a.dyn_opts.lod_models {
        lod_models_stage(cx, st, &mut c)?;
    }
    if c.ultra && a.dyn_opts.tree_models != crate::dyndolod_build::TreeModelsMode::Off {
        tree_models_stage(cx, st, &mut c)?;
    }
    let flat = crate::dyndolod_build::with_resolver(&cx.p, &c, |r| crate::dyndolod_build::flat_textures(&c, r));
    cx.tree_billboards = flat.iter().filter_map(|l| l.split('\t').next()).map(str::to_string).collect();
    std::fs::create_dir_all(&cx.work)?;
    std::fs::write(cx.work.join("LODGen_SSE_FlatTextures.txt"), flat.iter().map(|l| format!("{l}\r\n")).collect::<String>())?;
    // TexGen's mini atlases (installed, or made by --texgen above) for the atlas maps.
    let dyndolod = dyndolod_dir(a);
    // (LODFORGE_NO_MINIATLAS=1: left out, for A/B comparisons.)
    if std::env::var_os("LODFORGE_NO_MINIATLAS").is_none() {
        cx.mini_rows = crate::texgen_stitched::miniatlas_rows(&cx.p, &dyndolod, a.materials.pbr());
    }
    if !a.json {
        println!("  {} TexGen mini-atlas rows for the atlas maps", cx.mini_rows.len());
    }
    cx.cfg = Some(c);
    st.done(run);
    Ok(())
}

/// `--lod-models`: LOD models generated from full models, read by discovery through the VFS.
fn lod_models_stage(cx: &mut Ctx<'_>, st: &mut Stages, c: &mut crate::dyndolod_build::Config) -> Result<()> {
    let a = cx.a;
    let run = st.begin(Scope::All, stage::LOD_MODELS, None);
    // Generated LOD models replace the base game's own; any mod's still win.
    c.prefer_generated_lod = true;
    c.rescan(&cx.p);
    let selected: Vec<&lodforge_esp::Worldspace> = cx.scan.loaded().iter().filter(|w| cx.worlds.iter().any(|n| n.eq_ignore_ascii_case(&w.editor_id))).collect();
    let min_size = crate::lod_models::min_size(a.dyn_opts.lod_model_min_size.as_deref(), c.keep_levels);
    let items = crate::lod_models::plan(&cx.p, c, &selected, &crate::lod_models::Policy { min_size, all: false });
    let cache = lod_model_cache(a);
    let rep = crate::lod_models::generate(&cx.p, &items, &cx.out, Some(&cache), &lodforge_lodmodel::LEVELS);
    // Discovery and the object LOD stage read them through the VFS.
    own_output(&mut cx.p, &cx.out, &cx.before)?;
    c.rescan(&cx.p);
    if !a.json {
        println!(
            "LOD models: {} generated for {} full models ({} from cache, {} open-state, {} without geometry), {} LOD models now",
            rep.made.len(),
            items.len(),
            rep.made.iter().filter(|(_, m)| m.cached).count(),
            rep.made.iter().filter(|(_, m)| m.open).count(),
            rep.failed.len(),
            c.index.len()
        );
    }
    st.done(run);
    Ok(())
}

/// `--tree-models` (with trees in object LOD): generated 3D tree LOD models. A failure fails the
/// stage; the build goes on with the installed models.
fn tree_models_stage(cx: &mut Ctx<'_>, st: &mut Stages, c: &mut crate::dyndolod_build::Config) -> Result<()> {
    let a = cx.a;
    let run = st.begin(Scope::All, stage::TREE_MODELS, None);
    let all = a.dyn_opts.tree_models == crate::dyndolod_build::TreeModelsMode::All;
    match crate::dyndolod_build::with_resolver(&cx.p, c, |r| crate::tree_models::levels_arg(a.dyn_opts.tree_model_levels.as_deref()).and_then(|lv| crate::tree_models::generate(&cx.p, c, r, &cx.out, &lv, all, &[], a.dyn_opts.tree_model_crown, &lodforge_treemodel::cloud::CloudParams::default()))) {
        Ok(rep) => {
            // LOD discovery and the object LOD stage read them through the VFS.
            own_output(&mut cx.p, &cx.out, &cx.before)?;
            c.rescan(&cx.p);
            if !a.json {
                println!("{}", rep.summary());
            }
            st.done(run);
        }
        Err(e) => st.fail(run, e),
    }
    Ok(())
}

/// After the configuration: what runtime mode needs from it before the worldspaces (form
/// names, the child-world copies' reference ids, the snow and alternate-texture tables).
fn runtime_setup(cx: &mut Ctx<'_>) -> Result<()> {
    let a = cx.a;
    // `--runtime lodforge`: load-order form ids -> plugin names for the instance files.
    cx.rt.form_names = a.rt.on().then(|| std::sync::Arc::new(crate::instances::FormNames::new(&cx.p)));
    // Runtime mode: the DynDOLOD.esm reference ids of the child-world copies, settled before the
    // object LOD stage writes the statics (the plugin stage keeps them).
    cx.rt.copy_ids = (a.rt.on() && !a.no_objects).then(|| crate::dyndolod_build::child_copy_ids(&a.dyn_opts, writes_plugins(a), &cx.out)).transpose()?;
    // Base EditorID -> its full model's snow material, for the runtime's per-base LOD snow.
    cx.rt.snow_variants = std::sync::Arc::new(cx.cfg.as_ref().map(|c| c.snow_variants()).unwrap_or_default());
    cx.rt.alt_variants = std::sync::Arc::new(cx.cfg.as_ref().map(|c| c.alt_variants()).unwrap_or_default());
    cx.rt.snow_pbr_variants = std::sync::Arc::new(cx.cfg.as_ref().map(|c| c.snow_pbr_variants(&cx.p)).unwrap_or_default());
    let (snow_variants, snow_pbr_variants) = (&cx.rt.snow_variants, &cx.rt.snow_pbr_variants);
    if !snow_pbr_variants.is_empty() && !a.json {
        println!("snow PBR settings (Community Shaders PBRMaterialObjects) for {} snow bases", snow_pbr_variants.len());
    }
    if !snow_variants.is_empty() && !a.json {
        let mut distinct: std::collections::BTreeMap<String, (lodforge_instances::statics::Snow, usize)> = std::collections::BTreeMap::new();
        for v in snow_variants.values() {
            distinct.entry(v.key()).or_insert((*v, 0)).1 += 1;
        }
        println!("snow materials: {} snow bases, {} distinct (falloff, bias, 1/noise, cos angle; colour):", snow_variants.len(), distinct.len());
        for (v, n) in distinct.values() {
            println!("  {:.3} {:.3} {:.4} {:.3}; {:.3} {:.3} {:.3} (x{n})", v.params[0], v.params[1], v.params[2], v.params[3], v.color[0], v.color[1], v.color[2]);
        }
    }
    Ok(())
}

/// One worldspace's object LOD between its stages.
struct WorldObjects {
    /// The worldspace and its parent in the scan (`Ctx::scan`).
    index: usize,
    parent: Option<usize>,
    seasons: Vec<lodforge_seasons::Season>,
    /// LODGen's input files of this worldspace, in the work folder.
    export_dir: PathBuf,
    /// The export between the export stage and the atlas stage, which takes it.
    pending: Option<crate::dyndolod_build::WorldExport>,
    /// The export files and the atlas layout, once the atlas stage has made them.
    exports: Option<Vec<PathBuf>>,
    layout: Option<lodforge_objlod::atlas_build::AtlasLayout>,
    /// The mini atlases DynDOLOD makes itself (MiniAtlasExport): written to the output and
    /// added to the VFS before the atlas reads them.
    world_mini: Vec<lodforge_texgen::stitch::MiniAtlasRow>,
    mini_written: Vec<String>,
    /// Runtime mode: per season the references the runtime draws as trees, the tree bases it
    /// will draw (for the impostor stage) and the tree report rows.
    rt_refs: std::collections::HashMap<String, std::sync::Arc<std::collections::HashSet<String>>>,
    rt_bases: std::collections::HashSet<u32>,
    rt_rows: Vec<crate::tree_report::Row>,
    /// `--grass bto`: the grass placements and billboards of this worldspace.
    grass_inputs: Option<crate::dyndolod_build::GrassInputs>,
}

/// The stages of one worldspace: impostors, object LOD, tree LOD, the terrain underside.
fn world_stages(cx: &mut Ctx<'_>, st: &mut Stages, world: &str) {
    let a = cx.a;
    let scope = Scope::World(world);
    // Impostors without the runtime files: TexGen's tree candidates. (Runtime mode bakes them
    // after the export, for every tree the runtime draws; see `runtime-trees` below.)
    let impostor_dir = dyndolod_dir(a);
    if a.impostors && !a.rt.on() {
        st.stage(scope, stage::IMPOSTORS, None, || {
            // The build's scan when there is one; a scan that fails here is left to the stage,
            // which then scans (and fails) where it always did.
            let worlds = cx.scan.get(&cx.p.load_order).ok();
            crate::impostors::build_stage_in(&cx.p, &impostor_dir, &cx.out, world, &a.seasons, &a.impostor_opts, &std::collections::HashSet::new(), worlds).map(|_| ())
        });
    }
    // Object LOD that ends early (no DynDOLOD configuration, no such worldspace, a failed
    // export) is skipped for this worldspace only: the underside below is still made. Tree LOD
    // is not (`objects_missing`): which trees it leaves out comes from the export, and an
    // earlier build's object LOD may still be in the output.
    let objects_missing = !a.no_objects && !object_stages(cx, st, world, &impostor_dir);
    if !a.no_trees {
        let dyndolod = cx.cfg.as_ref().map(|c| c.dir.clone());
        let exclude = cx.tree_exclude.remove(world).unwrap_or_default();
        let args = crate::tree_lod::Args { profile: a.profile.clone(), world: world.to_string(), seasons: a.seasons.clone(), out: cx.out.clone(), placeholder_billboards: None, golden: None, list_missing: false, dyndolod, exclude };
        st.stage(scope, stage::TREES, None, || {
            if objects_missing {
                Err(anyhow::anyhow!("not made: this worldspace has no object LOD export, which says the trees to leave out"))
            } else if cx.cfg.as_ref().is_some_and(|c| c.ultra) {
                // Ultra: the trees are in object LOD; empty lists switch the game's tree LOD off.
                crate::tree_lod::write_empty_lists_in(&args, cx.scan.get(&cx.p.load_order)?)
            } else {
                crate::tree_lod::run_with_worlds(&cx.p, &args, cx.scan.get(&cx.p.load_order)?)
            }
        });
    }
    if !a.no_objects
        && !a.dyn_opts.no_underside
        && let Some(c) = &cx.cfg
        && crate::dyndolod_build::wants_underside(c, world)
    {
        let args = crate::terrain_underside::Args { profile: a.profile.clone(), world: world.to_string(), out: cx.out.clone(), quality: 10.0, from_export: None, golden: None, dyndolod: Some(c.dir.clone()), no_lod_fill: a.no_lod_fill };
        if let Some(l) = &cx.lane {
            l.wait_meshes(world);
        }
        let built = st
            .stage(scope, stage::UNDERSIDE, None, || {
                let total = Instant::now();
                crate::terrain_underside::run_in(&cx.p, cx.scan.get(&cx.p.load_order)?, &args, total)
            })
            .is_some();
        if built {
            cx.undersides.insert(world.to_string());
        }
    }
}

/// The object LOD stages of one worldspace: export, (runtime mode) impostors and trees files,
/// far LOD models, grass, atlas, linear textures, atlas pages, object LOD, far grass. `false`
/// when the worldspace got no object LOD export (no configuration, not in the load order, a
/// failed export or atlas stage).
fn object_stages(cx: &mut Ctx<'_>, st: &mut Stages, world: &str, impostor_dir: &std::path::Path) -> bool {
    let a = cx.a;
    let scope = Scope::World(world);
    if cx.cfg.is_none() {
        return false;
    }
    let scanned = cx.scan.loaded();
    let Some(index) = scanned.iter().position(|w| w.editor_id.eq_ignore_ascii_case(world)) else { return false };
    let parent = scanned[index].parent.and_then(|pid| scanned.iter().position(|w| w.form_id == pid));
    let mut w = WorldObjects {
        index,
        parent,
        seasons: a.seasons.iter().filter_map(|s| crate::object_export::season_from_code(s)).collect(),
        export_dir: cx.work.join(world),
        pending: None,
        exports: None,
        layout: None,
        world_mini: cx.mini_rows.clone(),
        mini_written: Vec::new(),
        rt_refs: Default::default(),
        rt_bases: Default::default(),
        rt_rows: Vec::new(),
        grass_inputs: None,
    };
    st.stage(scope, stage::DYNDOLOD_EXPORT, None, || export_stage(cx, world, &mut w));
    // Runtime mode: impostors for every tree the runtime draws, then the trees files typed
    // by the impostor set (docs/runtime/instance-formats.md section 5).
    if cx.rt.form_names.is_some() && w.pending.is_some() {
        let mut set: Option<crate::impostors::SetReport> = None;
        st.stage(scope, stage::IMPOSTORS, None, || {
            let worlds = cx.scan.get(&cx.p.load_order).ok();
            set = Some(crate::impostors::build_stage_in(&cx.p, impostor_dir, &cx.out, world, &a.seasons, &a.impostor_opts, &w.rt_bases, worlds)?);
            Ok(())
        });
        st.stage(scope, stage::RUNTIME_TREES, None, || runtime_trees_stage(cx, world, &mut w, set.as_ref()));
    }
    if !w.mini_written.is_empty() {
        cx.p.vfs.add_loose_files(&cx.out, w.mini_written.iter().map(String::as_str));
    }
    // LOD8/16 models rebuilt from the LOD4 model where the shipped far models switch to
    // a pre-baked texture of their own (mountain cliffs).
    if !a.keep_far_lod_models && w.pending.is_some() {
        let far_written = st.stage(scope, stage::FAR_LOD_MODELS, None, || Ok(far_lod_models_stage(cx, &mut w))).unwrap_or_default();
        if !far_written.is_empty() {
            cx.p.vfs.add_loose_files(&cx.out, far_written.iter().map(String::as_str));
        }
    }
    // Grass placements and billboards before the atlas: the billboard views go on the
    // `_Alpha` page like the tree billboards (DynDOLOD's map), so the atlas has to know
    // them and the VFS has to hold them when the pages are rendered.
    if a.dyn_opts.grass == crate::dyndolod_build::GrassMode::Bto {
        st.stage(scope, stage::GRASS, None, || grass_stage(cx, &mut w));
        if let Some(g) = &w.grass_inputs {
            cx.p.vfs.add_loose_files(&cx.out, g.files.iter().map(String::as_str));
        }
    }
    let grass_views: Vec<String> = w.grass_inputs.as_ref().map(|g| crate::dyndolod_build::grass_billboard_views(&g.files)).unwrap_or_default();
    st.stage(scope, stage::DYNDOLOD_ATLAS, None, || atlas_stage(cx, world, &mut w, &grass_views));
    // (A failed export or atlas: no object LOD for this worldspace.)
    let Some(paths) = w.exports.take() else { return false };
    // The `...linear.dds` copies of the PBR diffuses the AltTextures name (shared by every
    // worldspace; each is written once).
    cx.linear.retain(|n| !cx.linear_done.contains(n));
    if a.materials.pbr() && !cx.linear.is_empty() {
        // One texture that cannot be made (a missing source) fails the stage but not the
        // textures after it; what was tried is not tried again for the next worldspace.
        let mut tried = false;
        st.stage(scope, stage::PBR_LINEAR, None, || {
            let gpu = lodforge_gpu::Gpu::shared()?;
            let (written, not_written) = crate::pbr_linear::write_each(&cx.p.vfs, &gpu, &cx.linear, &cx.linear_opaque, &cx.out);
            tried = true;
            if !a.json {
                println!("  {} of {} PBR linear textures written", written.len(), cx.linear.len());
            }
            for (_, e) in not_written.iter().take(10) {
                eprintln!("  pbr-linear: {e}");
            }
            crate::pbr_linear::failures(&not_written)
        });
        if tried {
            cx.linear_done.append(&mut cx.linear);
        }
    }
    if let (Some(atlas), Some(c)) = (&w.layout, &cx.cfg)
        && !atlas.pages.is_empty()
    {
        st.stage(scope, stage::OBJECTS_ATLAS, None, || {
            let gpu = lodforge_gpu::Gpu::shared()?;
            let pages = crate::object_atlas::render(&cx.p.vfs, atlas, &gpu, &crate::dyndolod_build::AtlasSettings::from_config(c).formats())?;
            crate::object_atlas::write(&cx.out, &pages)?;
            // The new pages invalidate season BTOs an earlier run left for seasons this
            // run does not build.
            let stale = crate::object_atlas::remove_stale_season_btos(&cx.out, world, &a.seasons)?;
            if stale > 0 {
                println!("  removed {stale} season object LOD files of an earlier build (seasons not built now; they used the previous atlas layout)");
            }
            Ok(())
        });
    }
    let mut args = object_lod_args(a, &cx.out, paths, crate::object_lod::FlavorArg::Dyndolod);
    if let Some(g) = w.grass_inputs.take() {
        args.grass = Some(g.dir);
        args.grass_map = Some(g.map);
        args.grass_flat = Some(g.flat);
        args.grass_density = a.dyn_opts.grass_density;
    }
    // Clipped against this worldspace's fresh terrain meshes.
    if let Some(l) = &cx.lane {
        l.wait_meshes(world);
    }
    if let Some(names) = &cx.rt.form_names {
        let world_id = cx.scan.loaded()[w.index].form_id;
        let child_copy_ids = cx.rt.copy_ids.as_ref().and_then(|ci| ci.world(world_id)).cloned().map(std::sync::Arc::new).unwrap_or_default();
        args.runtime = Some(crate::instances::RuntimeObjects { refs: std::mem::take(&mut w.rt_refs), tree_models: a.rt.runtime_tree_statics, snow: !a.rt.runtime_no_static_snow, min_copies: a.rt.runtime_min_copies, large_refs_always: !a.rt.runtime_no_large_refs, model_masks: a.rt.runtime_model_masks.clone(), names: names.clone(), child_copy_ids, write: a.rt.write_options(), full_models: cx.rt.full_models.clone(), snow_variants: cx.rt.snow_variants.clone(), alt_variants: cx.rt.alt_variants.clone(), snow_pbr_variants: cx.rt.snow_pbr_variants.clone(), near_min_radius: if a.rt.no_near_tier { 0.0 } else { a.rt.near_tier_min_radius } });
    }
    // The scan is the one the configuration stage made (there is no object LOD without it), so
    // the stage has no scan of its own left to fail.
    st.stage(scope, stage::OBJECTS, None, || crate::object_lod::run_with_worlds(&cx.p, &args, cx.scan.loaded()));
    if let (Some(l), Some(c)) = (&cx.occ_lane, &cx.cfg) {
        l.send(world, crate::dyndolod_build::OcclusionInputs::new(c, world));
    }
    if a.rt.on() && !a.rt.runtime_no_grass {
        st.stage(scope, stage::RUNTIME_GRASS, None, || {
            for r in crate::grass_far::build(&cx.p, world, &a.seasons, a.rt.runtime_grass_cache.as_deref(), &cx.out, a.rt.write_options())? {
                if !a.json {
                    print!("{}", r.summary());
                }
            }
            Ok(())
        });
    }
    true
}

/// The object LOD export of one worldspace for every season, its side files and the mini
/// atlases DynDOLOD makes itself; leaves the export in `w.pending`.
fn export_stage(cx: &mut Ctx<'_>, world: &str, w: &mut WorldObjects) -> Result<()> {
    let a = cx.a;
    let Some(c) = cx.cfg.as_ref() else { return Ok(()) };
    let (p, out) = (&cx.p, &cx.out);
    let scanned = cx.scan.loaded();
    let ws = &scanned[w.index];
    let export_dir = &w.export_dir;
    // LODGen's input files are all written below; nothing of an earlier run stays.
    if export_dir.is_dir() {
        std::fs::remove_dir_all(export_dir).with_context(|| format!("clearing {}", export_dir.display()))?;
    }
    let export_text = format!("{}\\", export_dir.display()).replace('/', "\\");
    let path_output = format!("{}\\", out.join("meshes").join("terrain").join(world).join("Objects").display()).replace('/', "\\");
    let h = crate::dyndolod_build::header(p, c, ws, &export_text, &a.profile.game_dir().join("Data"), &path_output);
    let (seasons, rt_bases, resources_mod) = (&w.seasons, &mut w.rt_bases, &cx.resources_mod);
    let (mut we, tree_rows, floating) = crate::dyndolod_build::with_resolver(p, c, |r| -> Result<_> {
        let (copies, floating) = crate::child_copies::for_world_report(p, c, r, scanned, ws, &a.dyn_opts.child_parent);
        let we = crate::dyndolod_build::export_world(p, c, r, ws, seasons, &h, &copies)?;
        // What every tree got (docs: tree_report.rs), from the default season.
        let with = lodforge_dyndolod::childworld::with_copies(ws, &copies);
        // Runtime mode: every tree base the runtime will draw, for the impostor stage.
        if a.rt.on() {
            *rt_bases = crate::instances::runtime_bases(c, &with, &we.seasons);
        }
        let s = &we.seasons[0];
        let rows = crate::tree_report::rows(p, c, r, &with, &s.lines, &s.skipped, &a.profile.mods_dir(), resources_mod, &std::collections::HashMap::new());
        Ok((we, rows, floating.len()))
    })?;
    if a.rt.on() {
        // Written by `runtime-trees` with the runtime column.
        w.rt_rows = tree_rows;
    } else if !tree_rows.is_empty() {
        std::fs::write(out.join(format!("LODForge_TreeReport_{world}.csv")), crate::tree_report::csv(&tree_rows))?;
        if !a.json {
            print!("{}", crate::tree_report::summary(world, &tree_rows));
        }
    }
    if !a.json && !we.child_copies.is_empty() {
        println!("  {} child worldspace references copied in", we.child_copies.len());
    }
    if !a.json && floating > 0 {
        println!("  {floating} floating child-world copies left out (small models with no LOD surface under them; --child-keep-floating keeps them)");
    }
    // Runtime mode: the copies' DynDOLOD.esm reference ids, for the statics the
    // object LOD stage writes below (and for the plugin stage, which keeps them).
    if let Some(ci) = cx.rt.copy_ids.as_mut()
        && !we.child_copies.is_empty()
    {
        let before = (ci.kept, ci.reserved, ci.unresolved);
        ci.assign(&p.load_order, ws, we.child_copies.iter().map(|(cp, _)| cp));
        if !a.json {
            println!(
                "  runtime statics: {} child copies named by their DynDOLOD.esm reference ({} kept, {} new), {} without one (synthetic)",
                ci.kept + ci.reserved - before.0 - before.1,
                ci.kept - before.0,
                ci.reserved - before.1,
                ci.unresolved - before.2
            );
        }
    }
    if a.dyn_opts.grass == crate::dyndolod_build::GrassMode::Bto {
        let keys = crate::dyndolod_build::grass_header(c);
        for s in &mut we.seasons {
            if let Some(i) = s.text.find("\r\n") {
                s.text.insert_str(i + 2, &keys);
            }
        }
    }
    let requests = crate::dyndolod_build::add_side_files(p, c, &mut we);
    cx.linear.extend(we.seasons.iter().flat_map(|s| crate::pbr_linear::names_in(&s.alt_textures)));
    cx.linear_opaque.extend(we.linear_opaque.iter().cloned());
    if !cx.mini_rows.is_empty() {
        let dyndolod = dyndolod_dir(a);
        let has_row: std::collections::HashSet<String> = cx.mini_rows.iter().map(|r| r.source.to_lowercase()).collect();
        let per_season: Vec<Vec<lodforge_texgen::stitch::Atlas>> = requests.iter().map(|q| crate::texgen_stitched::mini_atlas_export(p, &dyndolod, q, |t| has_row.contains(t))).collect();
        std::fs::create_dir_all(export_dir)?;
        for (s, atlases) in we.seasons.iter().zip(&per_season) {
            if !atlases.is_empty() {
                std::fs::write(export_dir.join(format!("LODGen_SSE_MiniAtlasExport_{world}{}.txt", s.suffix())), crate::texgen_stitched::mini_atlas_export_text(atlases, out))?;
            }
        }
        let mut all: Vec<lodforge_texgen::stitch::Atlas> = Vec::new();
        for x in per_season.into_iter().flatten() {
            if !all.iter().any(|y| y.dest == x.dest) {
                all.push(x);
            }
        }
        if !all.is_empty() {
            let gpu = lodforge_gpu::Gpu::shared()?;
            let (written, skipped) = crate::texgen_stitched::stitch_atlases(p, &gpu, &all, out, a.materials.pbr())?;
            let made: Vec<lodforge_texgen::stitch::Rule> = all.iter().filter(|x| written.contains(&x.dest)).flat_map(|x| x.rules.iter().cloned()).collect();
            w.world_mini.extend(lodforge_texgen::stitch::atlas_map_rows(&made, lodforge_texgen::stitch::StitchParams::default().base, |_| false, |_| None));
            if !a.json {
                println!("  MiniAtlasExport: {} mini atlases ({} textures written)", all.len(), written.len());
                for s in &skipped {
                    println!("    skipped {s}");
                }
            }
            w.mini_written = written;
        }
    }
    w.pending = Some(we);
    Ok(())
}

/// Runtime mode: the trees files of every season, typed by the impostor set, and the tree
/// report with the runtime column.
fn runtime_trees_stage(cx: &mut Ctx<'_>, world: &str, w: &mut WorldObjects, set: Option<&crate::impostors::SetReport>) -> Result<()> {
    let a = cx.a;
    let (Some(c), Some(names)) = (cx.cfg.as_ref(), cx.rt.form_names.as_ref()) else { return Ok(()) };
    let (p, out) = (&cx.p, &cx.out);
    let ws = &cx.scan.loaded()[w.index];
    let Some(we) = w.pending.as_ref() else { return Ok(()) };
    let empty = crate::impostors::SetReport::default();
    let set = set.unwrap_or(&empty);
    let mut runtime_counts = std::collections::HashMap::new();
    for (k, s) in we.seasons.iter().enumerate() {
        let mut t = crate::instances::select_trees(c, ws, s, names, set);
        crate::instances::fill_meshes(p, out, &mut t.file, &mut cx.rt.tree_mesh_cache, &mut cx.rt.tex_index);
        if !a.json {
            let used: Vec<usize> = (0..t.file.types.len()).filter(|&i| t.file.types[i].references > 0).collect();
            let with = used.iter().filter(|&&i| !t.file.meshes[i].model.is_empty()).count();
            let refs_with: u32 = used.iter().filter(|&&i| !t.file.meshes[i].model.is_empty()).map(|&i| t.file.types[i].references).sum();
            let generated = used.iter().filter(|&&i| t.file.meshes[i].generated).count();
            let unresolved = used.iter().flat_map(|&i| &t.file.meshes[i].shapes).filter(|s| s.diffuse.is_empty()).count();
            println!("  near-tier meshes ({}): {with} of {} used types have a LOD4 3D model ({generated} generated), covering {refs_with} of {} trees; {unresolved} shapes without a diffuse", if t.file.common.season.is_empty() { "default" } else { &t.file.common.season }, used.len(), t.file.records());
        }
        let (path, size) = crate::instances::write_trees(out, &t, a.rt.write_options())?;
        if !a.json {
            println!("  runtime trees: {} references, {} types in {} cells; {} ({:.2} MB); kept in object LOD: {} tilted, {} large, {} child copies, {} in child-world bounds, {} without a plugin, {} without an impostor", t.file.records(), t.file.types.len(), t.file.cells.len(), path.file_name().and_then(|n| n.to_str()).unwrap_or_default(), size as f64 / 1e6, t.kept.tilted, t.kept.large, t.kept.copies, t.kept.bounds, t.kept.no_plugin, t.kept.no_impostor);
            if t.kept.no_impostor > 0 {
                println!("    without an impostor: {}", t.top_no_impostor(6));
            }
        }
        if k == 0 {
            runtime_counts = crate::instances::count_by_base(&s.lines, &t.refs);
        }
        w.rt_refs.insert(t.file.common.season.clone(), std::sync::Arc::new(t.ref_columns()));
    }
    for r in &mut w.rt_rows {
        r.runtime_refs = runtime_counts.get(&r.base).copied().unwrap_or(0);
    }
    if !w.rt_rows.is_empty() {
        std::fs::write(out.join(format!("LODForge_TreeReport_{world}.csv")), crate::tree_report::csv(&w.rt_rows))?;
        if !a.json {
            print!("{}", crate::tree_report::summary(world, &w.rt_rows));
        }
    }
    Ok(())
}

/// LOD8/16 models rebuilt from the LOD4 model (the export's lines are pointed at them); the
/// models written, Data-relative.
fn far_lod_models_stage(cx: &mut Ctx<'_>, w: &mut WorldObjects) -> Vec<String> {
    let a = cx.a;
    let Some(we) = w.pending.as_mut() else { return Vec::new() };
    let cache = lod_model_cache(a);
    let rep = crate::lod_models::far_from_lod0(&cx.p, we, &cx.out, Some(&cache));
    if !a.json {
        println!("  far LOD models from the LOD4 model: {} models, {} reference lines; {} failed", rep.written.len(), rep.lines, rep.failed.len());
        for (m, e) in rep.failed.iter().take(5) {
            println!("    {m}: {e}");
        }
    }
    rep.written
}

/// `--grass bto`: the grass placements and billboards of one worldspace.
fn grass_stage(cx: &mut Ctx<'_>, w: &mut WorldObjects) -> Result<()> {
    let Some(c) = cx.cfg.as_ref() else { return Ok(()) };
    let ws = &cx.scan.loaded()[w.index];
    let Some(g) = crate::dyndolod_build::prepare_grass(&cx.p, c, &cx.prof, ws, &cx.work, &cx.out)? else {
        if !cx.a.json {
            println!("  grass: no NGIO grass cache files for {}, no grass LOD", ws.editor_id);
        }
        return Ok(());
    };
    if !cx.a.json {
        println!("  grass placements: {} cache files ({} with form ids fixed for this load order)", g.cached, g.remapped);
    }
    w.grass_inputs = Some(g);
    Ok(())
}

/// The object LOD atlas layout and LODGen's input files of one worldspace; takes the export out
/// of `w.pending` and leaves what the later stages need of it in the context.
fn atlas_stage(cx: &mut Ctx<'_>, world: &str, w: &mut WorldObjects, grass_views: &[String]) -> Result<()> {
    let a = cx.a;
    let Some(c) = cx.cfg.as_ref() else { return Ok(()) };
    let (p, out) = (&cx.p, &cx.out);
    let scanned = cx.scan.loaded();
    let ws = &scanned[w.index];
    let parent = w.parent.map(|i| &scanned[i]);
    let Some(we) = w.pending.take() else { return Ok(()) };
    let atlas = crate::dyndolod_build::atlas(p, c, ws, &we, &w.world_mini, grass_views, &cx.tree_billboards, (a.lod_texture_tone == LodTextureTone::Flat && a.far_lod_match > 0.0).then_some((out.as_path(), a.far_lod_match.min(1.0))))?;
    let bin = crate::dyndolod_build::terrain_bin(&p.load_order, ws, parent)?;
    let paths = crate::dyndolod_build::write_world_files(&w.export_dir, world, &we, &bin, &atlas)?;
    std::fs::copy(cx.work.join("LODGen_SSE_FlatTextures.txt"), w.export_dir.join("LODGen_SSE_FlatTextures.txt"))?;
    if !a.json {
        println!("  {} reference lines, {} dynamic LOD references, atlas {} textures on {} page(s)", we.seasons[0].lines.len(), we.dynamic.len(), atlas.entries.len(), atlas.pages.len());
    }
    // References the export left out because their placement is not a number.
    let non_finite = we.seasons[0].skipped.values().filter(|s| matches!(s, lodforge_dyndolod::export::Skip::NonFinite)).count();
    if non_finite > 0 {
        eprintln!("  warning: {world}: {non_finite} references with a NaN or infinite position, rotation or scale got no LOD");
    }
    let skipped = we.seasons[0].skipped.iter().filter(|(_, s)| matches!(s, lodforge_dyndolod::export::Skip::ReferenceRule)).map(|(id, _)| *id);
    // Tree LOD leaves out what the export keeps in object or dynamic LOD (tilted, large, child-world bounds).
    if a.rt.on() {
        let cl = crate::dyn_export::child_bound_lines(c, scanned, ws, &we.seasons[0].lines);
        cx.rt.child_variants.insert(world.to_string(), crate::dyn_export::variants(p, &we.seasons[0], &cl));
        cx.rt.child_lines.insert(world.to_string(), cl);
        let lc = cx.rt.large_columns.entry(world.to_string()).or_default();
        for l in &we.seasons[0].lines {
            if ws.large_ref_cells.contains_key(&l.ref_id) {
                let bits = (0..3).filter(|&i| !l.columns[i].is_empty()).fold(0u16, |b, i| b | (1 << i));
                *lc.entry(l.ref_id).or_default() |= bits;
            }
        }
    }
    let in_object_lod = we.seasons[0].lines.iter().map(|l| l.ref_id);
    cx.tree_exclude.insert(world.to_string(), we.dynamic.iter().map(|d| d.ref_id).chain(skipped).chain(in_object_lod).collect());
    cx.results.push(WorldResult { world: world.to_string(), dynamic: we.dynamic, seasonal: we.seasonal_dynamic, child_copies: we.child_copies, lod_refs: we.lod_refs, lod_bases: we.lod_bases });
    w.exports = Some(paths);
    w.layout = Some(atlas);
    Ok(())
}

/// Runtime mode, after the worldspaces: the `.dyn.bin` files, the detail bake and the mesh
/// packs; and the Grass Optimizations meshes of `--grass go`.
fn runtime_stages(cx: &mut Ctx<'_>, st: &mut Stages) {
    let a = cx.a;
    if a.rt.on()
        && let (Some(c), Some(names)) = (&cx.cfg, &cx.rt.form_names)
    {
        // Dynamic LOD for LODForge Runtime (`.dyn.bin`), before the static pack takes its models.
        st.stage(Scope::All, stage::RUNTIME_DYN, None, || {
            let scanned = cx.scan.loaded();
            let inputs: Vec<crate::dyn_export::DynWorld<'_>> = cx
                .results
                .iter()
                .filter_map(|r| {
                    let w = &r.world;
                    scanned.iter().find(|x| x.editor_id.eq_ignore_ascii_case(w)).map(|world| crate::dyn_export::DynWorld { world, dynamic: &r.dynamic, seasonal: &r.seasonal, child_copies: &r.child_copies, lod_refs: &r.lod_refs, lod_bases: &r.lod_bases, large_columns: cx.rt.large_columns.get(w), lines: cx.rt.child_lines.get(w).map_or(&[][..], Vec::as_slice), variants: cx.rt.child_variants.get(w) })
                })
                .collect();
            let flags = crate::dyn_export::WriteFlags { large_refs_instanced: !a.rt.runtime_no_large_refs, workarounds: crate::dyndolod_build::workarounds_on(c, &a.dyn_opts) };
            let r = crate::dyn_export::write(&crate::dyn_export::WriteParams { p: &cx.p, c, worlds: &inputs, all_worlds: scanned, undersides: &cx.undersides, names, out: &cx.out, opts: a.rt.write_options(), flags, impostor_root: &cx.out })?;
            if !a.json {
                println!("  {}", r.summary());
            }
            Ok(())
        });
    }
    if a.rt.on() && !a.rt.no_detail_bake {
        // Rock and mountain LOD models get textures baked from their full models; the statics
        // entries are pointed at the baked models before the static pack reads them.
        st.stage(Scope::All, stage::DETAIL_BAKE, None, || {
            if let Err(e) = own_output(&mut cx.p, &cx.out, &cx.before) {
                eprintln!("detail-bake: {e:#}");
            }
            let full_of = cx.rt.full_models.lock().unwrap().clone();
            let r = crate::detail_bake::run(&cx.p, &cx.out, &full_of, a.rt.write_options(), a.rt.pbr_lod_pages)?;
            if !a.json {
                println!("  {}", r.summary());
                for (m, e) in r.failed.iter().take(8) {
                    println!("    failed {m}: {e}");
                }
                for s in &r.shared_examples {
                    println!("    shared {s}");
                }
            }
            Ok(())
        });
    }
    if a.rt.on() {
        // The near-tier mesh pack of every worldspace's trees files (shared atlas + clusters).
        st.stage(Scope::All, stage::TREE_PACK, None, || {
            // Every texture this build wrote (mini atlases, PBR copies, ...) is a pack input.
            if let Err(e) = own_output(&mut cx.p, &cx.out, &cx.before) {
                eprintln!("tree-pack: {e:#}");
            }
            let rep = crate::tree_pack::build(&cx.p, &cx.out, &crate::tree_pack::Settings::default(), a.rt.write_options())?;
            // Static pack: instanced statics, large references and the dynamic LOD models.
            let statics = if a.rt.runtime_min_copies > 0 || !a.rt.runtime_no_large_refs || cx.cfg.is_some() { Some(crate::tree_pack::build_statics(&cx.p, &cx.out, &crate::tree_pack::Settings::default(), a.rt.write_options())?) } else { None };
            // Far grass: the grass types of the `.lfg` files this build wrote.
            let has_lfg = std::fs::read_dir(crate::instances::out_dir(&cx.out)).map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().to_ascii_lowercase().ends_with(".lfg"))).unwrap_or(false);
            if has_lfg {
                let g = crate::grass_pack::build(&mut cx.p, &cx.out, &crate::tree_pack::Settings::default(), a.rt.write_options())?;
                if !a.json {
                    println!("  grass {} ({} cards rendered as billboards)", g.summary(), g.rendered_cards);
                }
            }
            if !a.json {
                println!("  tree {}", rep.summary());
                if let Some(s) = statics {
                    println!("  static {}", s.summary());
                }
            }
            Ok(())
        });
    }
    if a.dyn_opts.grass == crate::dyndolod_build::GrassMode::Go {
        // Grass LOD meshes are per grass model, not per worldspace.
        st.stage(Scope::All, stage::GRASS_LOD1, None, || {
            let scanned = cx.scan.get(&cx.p.load_order)?;
            let ws = scanned.iter().find(|w| cx.worlds.first().is_some_and(|n| w.editor_id.eq_ignore_ascii_case(n))).context("no worldspace for the grass tables")?;
            let (n, present) = crate::dyndolod_build::write_grass_lod1(&cx.p, &cx.prof, ws, &cx.work, &cx.out)?;
            if !a.json {
                println!("  grass LOD meshes (Grass Optimizations _lod1): {n} written, {present} already in the load order");
            }
            Ok(())
        });
    }
}

/// The last stages, once the terrain lane is done: DynDOLOD.esm/.esp with the DLL NG data, and
/// Occlusion.esp.
fn plugin_stages(cx: &mut Ctx<'_>, st: &mut Stages) -> Result<()> {
    let a = cx.a;
    // Everything after this reads the terrain LOD through the VFS: the lane must be done.
    if let Some(l) = cx.lane.take() {
        l.finish(&mut st.failed);
    }
    if cx.cfg.is_none() {
        return Ok(());
    }
    // The DynDOLOD stages read the build's own terrain LOD and plugins.
    own_output(&mut cx.p, &cx.out, &cx.before)?;
    if writes_plugins(a) {
        plugins_stage(cx, st);
    }
    if !a.dyn_opts.no_occlusion {
        st.stage(Scope::All, stage::OCCLUSION, None, || {
            let Some(c) = cx.cfg.as_ref() else { return Ok(()) };
            let mut pre = cx.occ_lane.take().map(|l| l.finish()).unwrap_or_default();
            let done = crate::dyndolod_build::write_occlusion_with(&cx.p, c, &cx.worlds, &cx.out, &mut pre)?;
            if !a.json {
                let cells: usize = done.iter().map(|d| d.1).sum();
                println!("  Occlusion.esp: {cells} cells in {} worldspace(s)", done.len());
            }
            Ok(())
        });
    }
    Ok(())
}

/// DynDOLOD.esm/.esp and the DLL NG data files, then the linear textures only their texture
/// sets use (a failure there is listed on its own and does not fail the stage).
fn plugins_stage(cx: &mut Ctx<'_>, st: &mut Stages) {
    let a = cx.a;
    let Some(c) = cx.cfg.as_ref() else { return };
    let run = st.begin(Scope::All, stage::PLUGINS, None);
    let scanned = cx.scan.loaded();
    let refs: Vec<crate::dyndolod_build::PluginWorld<'_>> = cx
        .results
        .drain(..)
        .filter_map(|r| scanned.iter().find(|x| x.editor_id.eq_ignore_ascii_case(&r.world)).map(|world| crate::dyndolod_build::PluginWorld { world, dynamic: r.dynamic, seasonal: r.seasonal, child_copies: r.child_copies, lod_refs: r.lod_refs, lod_bases: r.lod_bases }))
        .collect();
    match crate::dyndolod_build::write_plugins(&cx.p, c, &a.dyn_opts, &refs, scanned, &cx.undersides, crate::dyndolod_build::large_ref_margin(&a.profile), &cx.out, cx.rt.copy_ids.as_ref()) {
        Ok((n, w, mut used)) => {
            if !a.json {
                println!("  DynDOLOD.esm/.esp: {n} dynamic LOD references in {w} worldspace(s)");
            }
            // Linear copies only the plugins' texture sets use (child copies, dynamic LOD).
            used.retain(|n| !cx.linear_done.contains(n));
            if a.materials.pbr() && !used.is_empty() {
                let written = (|| -> Result<usize> {
                    let gpu = lodforge_gpu::Gpu::shared()?;
                    let (written, not_written) = crate::pbr_linear::write_each(&cx.p.vfs, &gpu, &used, &cx.linear_opaque, &cx.out);
                    for (_, e) in not_written.iter().take(10) {
                        eprintln!("  plugins: linear textures: {e}");
                    }
                    crate::pbr_linear::failures(&not_written)?;
                    Ok(written.len())
                })();
                match written {
                    Ok(k) => {
                        if !a.json {
                            println!("  {k} of {} PBR linear textures written for the plugins' texture sets", used.len());
                        }
                        cx.linear_done.append(&mut used);
                    }
                    Err(e) => st.failure("plugins: linear textures", &e),
                }
            }
            st.done(run);
        }
        Err(e) => st.fail(run, e),
    }
}

/// Makes the files this build has written into `out` so far visible to the later stages: those
/// new or changed since `before` (the folder's state when the build started). An earlier
/// build's output in the same folder is never an input (see [`run`]).
fn own_output(p: &mut Profile, out: &std::path::Path, before: &lodforge_archive::DirSnapshot) -> Result<()> {
    p.vfs.add_loose_root_since(out, before).with_context(|| format!("listing {}", out.display()))?;
    Ok(())
}

/// TexGen stage: tree billboards, their report and the rendered trunk billboards, written into
/// `out` (`textures\terrain\lodgen\...`, `textures\DynDOLOD\LOD\trees\...`).
fn texgen_stage(a: &Args, p: &Profile, out: &std::path::Path, scan: &WorldScan) -> Result<()> {
    use crate::texgen_billboards as tg;
    let gpu = lodforge_gpu::Gpu::shared()?;
    let renderer = lodforge_texgen::Renderer::new(&gpu);
    let dyndolod = dyndolod_dir(a);
    let lo = &p.load_order;
    let bases = lodforge_dyndolod::bases::read_bases(lo)?;
    let max_scale = tg::max_ref_scales_in(scan.get(lo)?);
    let cands = tg::discover_trees(p, &bases, &dyndolod);
    let accepted: Vec<&tg::Candidate> = cands.iter().filter(|c| c.accepted).collect();
    let report = out.join(r"textures\terrain\lodgen\TexGen_SSE_Tree_Billboards.txt");
    std::fs::create_dir_all(report.parent().unwrap())?;
    std::fs::write(&report, tg::tree_report(&cands))?;
    let trees = tg::tree_billboards(p, &gpu, &renderer, &dyndolod, &accepted, &max_scale, false, |tb| tg::write_tree_billboard(&gpu, out, &tb))?;
    let trunks = tg::trunk_billboards(p, &gpu, &renderer, &dyndolod, None, |tb| tg::write_rendered(&gpu, &out.join(&tb.out_rel), &tb.stem, &tb.billboard, None, &tb.source))?;
    if !a.json {
        println!("texgen: {} candidates, {trees} tree billboards, {trunks} trunk billboards", cands.len());
    }
    Ok(())
}

/// `object-lod` arguments for one worldspace of the build: the command's defaults with the
/// build's profile, export files, output folder and flavour (the caller adds grass and the
/// runtime instancing).
fn object_lod_args(a: &Args, out: &std::path::Path, export: Vec<PathBuf>, flavor: crate::object_lod::FlavorArg) -> crate::object_lod::Args {
    crate::object_lod::Args { profile: a.profile.clone(), export, out: out.to_path_buf(), flavor, ..Default::default() }
}

/// One option of `lodforge build`, as [`describe`] lists it.
#[derive(serde::Serialize)]
struct DescribedOption {
    /// The long flag, with its dashes (`--preset`).
    flag: String,
    /// `flag` (takes no value), `enum` (one of `values`), `path`, `integer`, `number` or
    /// `string`.
    kind: &'static str,
    /// The option takes several values (comma separated, or given more than once).
    list: bool,
    required: bool,
    /// A `lodforge` option that every command takes (`--bc7 ...`); it may follow `build`.
    global: bool,
    /// The default as it would be typed (lists comma separated); `null` without one.
    default: Option<String>,
    /// The values an `enum` option takes.
    values: Vec<String>,
    /// The first paragraph of the option's help.
    help: String,
}

/// What `lodforge build --describe` prints ([`describe`]).
#[derive(serde::Serialize)]
struct Described {
    command: &'static str,
    version: &'static str,
    options: Vec<DescribedOption>,
    /// The stage ids of the `--json` events ([`stage::ALL`]).
    stages: Vec<&'static str>,
}

/// `lodforge build --describe`: one JSON document, on one line, that a front end can build its
/// form and its argument check from instead of reading `--help`:
///
/// ```text
/// {"command":"build","version":"<lodforge version>",
///  "options":[{"flag":"--preset","kind":"string","list":false,"required":false,
///              "global":false,"default":"Medium","values":[],"help":"..."}, ...],
///  "stages":["texgen","texgen-stitched", ...]}
/// ```
///
/// `options` holds every option `build` takes, in the order of `build --help`, taken from the
/// same clap definitions the parser uses (hidden options and `--help` / `--version` left out);
/// see [`DescribedOption`] for the members. `stages` is every stage id a `--json` event can
/// name. The command reads no profile and needs none of the options a build requires.
pub fn describe() -> String {
    let mut cmd = <crate::Cli as clap::CommandFactory>::command();
    cmd.build();
    let mut options = Vec::new();
    for arg in cmd.find_subcommand("build").into_iter().flat_map(|c| c.get_arguments()) {
        let Some(long) = arg.get_long() else { continue };
        if arg.is_hide_set() || matches!(long, "help" | "version") {
            continue;
        }
        let action = arg.get_action();
        let values: Vec<String> = if action.takes_values() { arg.get_possible_values().iter().filter(|v| !v.is_hide_set()).map(|v| v.get_name().to_string()).collect() } else { Vec::new() };
        let kind = if !action.takes_values() {
            "flag"
        } else if !values.is_empty() {
            "enum"
        } else {
            let id = arg.get_value_parser().type_id();
            let is = |t: std::any::TypeId| id == t;
            use std::any::TypeId;
            if is(TypeId::of::<PathBuf>()) {
                "path"
            } else if is(TypeId::of::<f32>()) || is(TypeId::of::<f64>()) {
                "number"
            } else if is(TypeId::of::<u32>()) || is(TypeId::of::<i32>()) || is(TypeId::of::<u64>()) || is(TypeId::of::<i64>()) || is(TypeId::of::<usize>()) || is(TypeId::of::<u16>()) || is(TypeId::of::<u8>()) {
                "integer"
            } else {
                "string"
            }
        };
        let defaults: Vec<String> = arg.get_default_values().iter().map(|v| v.to_string_lossy().into_owned()).collect();
        options.push(DescribedOption {
            flag: format!("--{long}"),
            kind,
            list: action.takes_values() && (arg.get_value_delimiter().is_some() || matches!(action, clap::ArgAction::Append)),
            required: arg.is_required_set(),
            global: arg.is_global_set(),
            default: (action.takes_values() && !defaults.is_empty()).then(|| defaults.join(",")),
            values,
            help: arg.get_help().map(|h| h.to_string()).unwrap_or_default(),
        });
    }
    js(&Described { command: "build", version: env!("CARGO_PKG_VERSION"), options, stages: stage::ALL.to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[test]
    fn enabling_a_mod_keeps_the_rest_of_the_list() {
        let list = "# This file was automatically generated by Mod Organizer.\r\n+Top Mod\r\n-LODForge Output\r\n-Other\r\n*DLC: Dawnguard\r\n";
        // On top (highest priority), the disabled line replaced, every other line kept.
        assert_eq!(modlist_with_enabled(list, "LODForge Output").as_deref(), Some("# This file was automatically generated by Mod Organizer.\r\n+LODForge Output\r\n+Top Mod\r\n-Other\r\n*DLC: Dawnguard\r\n"));
        // Already enabled: nothing to write.
        assert_eq!(modlist_with_enabled("+LODForge Output\r\n+Top Mod\r\n", "LODForge Output"), None);
        // A list of comments only gets the line at the end.
        assert_eq!(modlist_with_enabled("# comment\r\n", "X").as_deref(), Some("# comment\r\n+X\r\n"));
    }

    /// The event lines as the build wrote them before they went through serde_json (the
    /// `format!` calls of the baseline, verbatim).
    mod baseline {
        pub fn begin(world: &str, stage: &str, season: Option<&str>, t: u128) -> String {
            format!("{{\"event\":\"begin\",\"world\":\"{world}\",\"stage\":\"{stage}\",\"season\":{},\"t\":{t}}}", season.map(|s| format!("\"{s}\"")).unwrap_or_else(|| "null".into()))
        }
        pub fn stage(world: &str, stage: &str, season: Option<&str>, ms: u128, t: u128, (bs, bpx, bn): (f64, u64, u64)) -> String {
            format!("{{\"event\":\"stage\",\"world\":\"{world}\",\"stage\":\"{stage}\",\"season\":{},\"ms\":{ms},\"t\":{t},\"bc7_s\":{bs:.2},\"bc7_mpx\":{},\"bc7_calls\":{bn}}}", season.map(|s| format!("\"{s}\"")).unwrap_or_else(|| "null".into()), bpx / 1_000_000)
        }
        pub fn done(ms: u128, failed: usize) -> String {
            format!("{{\"event\":\"done\",\"ms\":{ms},\"failed\":{failed}}}")
        }
        pub fn timing_log(path: &str) -> String {
            format!("{{\"event\":\"timing-log\",\"path\":\"{}\"}}", path.replace('\\', "\\\\"))
        }
        pub fn start(version: &str, args: &[&str]) -> String {
            let args: Vec<String> = args.iter().map(|a| a.replace('\\', "\\\\").replace('"', "\\\"")).collect();
            format!("{{\"event\":\"start\",\"version\":\"{version}\",\"args\":[\"{}\"]}}", args.join("\",\""))
        }
        pub fn lane(world: &str, ms: u128) -> String {
            format!("{{\"event\":\"lane\",\"world\":\"{world}\",\"stage\":\"occlusion-compute\",\"ms\":{ms}}}")
        }
    }

    #[test]
    fn event_lines_are_the_baseline_text() {
        // Exact text, member order included.
        assert_eq!(begin_line("Tamriel", "objects", None, 1234), r#"{"event":"begin","world":"Tamriel","stage":"objects","season":null,"t":1234}"#);
        assert_eq!(stage_line("all", "plugins", None, 7900, 654321, (12.3449, 2_999_999, 17)), r#"{"event":"stage","world":"all","stage":"plugins","season":null,"ms":7900,"t":654321,"bc7_s":12.34,"bc7_mpx":2,"bc7_calls":17}"#);
        assert_eq!(done_line(3600000, 2), r#"{"event":"done","ms":3600000,"failed":2}"#);
        for (world, stage, season) in [("Tamriel", "terrain-textures", Some("WIN")), ("all", "texgen", None), ("DLC2SolstheimWorld", "dyndolod-export", None)] {
            for t in [0u128, 17, 86_400_000] {
                assert_eq!(begin_line(world, stage, season, t), baseline::begin(world, stage, season, t));
                for bc7 in [(0.0, 0, 0), (0.004, 999_999, 1), (1234.5, 123_456_789_012, 98765), (0.1 + 0.2, 1_000_000, 3)] {
                    assert_eq!(stage_line(world, stage, season, t / 3, t, bc7), baseline::stage(world, stage, season, t / 3, t, bc7));
                }
            }
        }
        for (ms, failed) in [(0u128, 0usize), (5, 1), (u128::from(u64::MAX), 26)] {
            assert_eq!(done_line(ms, failed), baseline::done(ms, failed));
        }
        let path = r"C:\Users\x\AppData\Local\LODForge\logs\build-1790000000.jsonl";
        assert_eq!(finish_lines(true, 5, 0.005, &[], Some(std::path::Path::new(path))), vec![baseline::done(5, 0), baseline::timing_log(path)]);
        let args = ["build", "--json", "--instance", r"D:\MO2 instance", "--worlds", "Tamriel,Blackreach", "--mo2-mod", "LODForge \"Output\""];
        assert_eq!(start_line("0.5.0", &args.map(String::from)), baseline::start("0.5.0", &args));
        assert_eq!(lane_line("Tamriel", "occlusion-compute", 517000), baseline::lane("Tamriel", 517000));
    }

    /// A runner that records what it would print.
    fn recorder() -> (Stages, Rc<RefCell<Vec<String>>>) {
        let log = Rc::new(RefCell::new(Vec::new()));
        let sink = log.clone();
        let st = Stages::with_sink(Box::new(move |e| {
            sink.borrow_mut().push(match e {
                Emit::Begin { world, stage, season } => format!("begin {world} {stage} {season:?}"),
                Emit::Done { world, stage, season, .. } => format!("done {world} {stage} {season:?}"),
                Emit::Failed { label, error } => format!("failed {label}: {error:#}"),
            })
        }));
        (st, log)
    }

    #[test]
    fn the_runner_reports_stages_in_order_and_lists_failures() {
        let (mut st, log) = recorder();
        assert_eq!(st.stage(Scope::All, stage::TEXGEN, None, || Ok(7)), Some(7));
        // A failed stage: no `stage` event, a line in the list, and the build goes on.
        assert_eq!(st.stage(Scope::World("Tamriel"), stage::OBJECTS, None, || -> Result<()> { Err(anyhow::anyhow!("no export").context("reading")) }), None);
        assert_eq!(st.stage(Scope::World("Tamriel"), stage::TERRAIN_TEXTURES, Some("WIN"), || Ok(())), Some(()));
        // A stage with a stage of its own inside, ended by hand; a part of it fails on its own.
        let outer = st.begin(Scope::All, stage::PLUGINS, None);
        st.stage(Scope::All, stage::LOD_MODELS, None, || Ok(()));
        st.failure("plugins: linear textures", &anyhow::anyhow!("missing source"));
        st.done(outer);
        let run = st.begin(Scope::All, stage::OCCLUSION, None);
        st.fail(run, anyhow::anyhow!("no cells"));
        assert_eq!(
            *log.borrow(),
            [
                "begin all texgen None",
                "done all texgen None",
                "begin Tamriel objects None",
                "failed Tamriel objects: reading: no export",
                "begin Tamriel terrain-textures Some(\"WIN\")",
                "done Tamriel terrain-textures Some(\"WIN\")",
                "begin all plugins None",
                "begin all lod-models None",
                "done all lod-models None",
                "failed plugins: linear textures: missing source",
                "done all plugins None",
                "begin all occlusion None",
                "failed occlusion: no cells",
            ]
        );
        // The list holds the outermost message of each failure, as the build's last lines show it.
        assert_eq!(st.failed(), ["Tamriel objects: reading", "plugins: linear textures: missing source", "occlusion: no cells"]);
    }

    #[test]
    fn done_is_printed_once() {
        let failed = vec!["Tamriel objects: reading".to_string()];
        for timing in [None, Some(std::path::Path::new("build-1.jsonl"))] {
            let json = finish_lines(true, 1500, 1.5, &failed, timing);
            assert_eq!(json.iter().filter(|l| l.contains("\"event\":\"done\"")).count(), 1);
            assert_eq!(json[0], r#"{"event":"done","ms":1500,"failed":1}"#);
            let text = finish_lines(false, 1500, 1.5, &failed, timing);
            assert_eq!(text.iter().filter(|l| l.starts_with("LODForge build finished")).count(), 1);
            assert_eq!(&text[text.len() - 2..], ["LODForge build finished in 1.5 s; 1 failed stage(s)", "  Tamriel objects: reading"]);
        }
    }

    #[test]
    fn object_lod_arguments_keep_the_command_defaults() {
        // The fields the build leaves to `object_lod::Args::default()` have the values it set by
        // hand before.
        let d = crate::object_lod::Args::default();
        assert!(d.seasons.is_empty() && d.explain.is_empty());
        assert!(d.atlas.is_none() && d.terrain.is_none() && d.hidden_rule.is_none() && d.golden.is_none() && d.level.is_none() && d.only.is_none() && d.compare_only.is_none() && d.side_files.is_none());
        assert!(!d.no_hidden && !d.reuv && !d.loose_atlas_uv && !d.hidden_study && !d.dry_run && !d.tolerant && !d.geometry_only);
        assert_eq!(d.grid, 0.1);
        assert!(d.grass.is_none() && d.grass_map.is_none() && d.grass_flat.is_none() && d.grass_density.is_none() && d.runtime.is_none());
    }

    #[test]
    fn stage_ids_are_distinct() {
        let ids: std::collections::HashSet<&str> = stage::ALL.into_iter().collect();
        assert_eq!(ids.len(), stage::ALL.len());
    }

    #[test]
    fn describe_lists_the_build_options_and_stages() {
        let d: serde_json::Value = serde_json::from_str(&describe()).unwrap();
        assert_eq!(d["command"], "build");
        assert_eq!(d["stages"].as_array().unwrap().len(), stage::ALL.len());
        let option = |flag: &str| d["options"].as_array().unwrap().iter().find(|o| o["flag"] == flag).unwrap_or_else(|| panic!("{flag} is not listed")).clone();
        let instance = option("--instance");
        assert_eq!((instance["kind"].as_str(), instance["required"].as_bool()), (Some("path"), Some(true)));
        let preset = option("--preset");
        assert_eq!((preset["kind"].as_str(), preset["default"].as_str()), (Some("string"), Some("Medium")));
        let grass = option("--grass");
        assert_eq!(grass["kind"], "enum");
        assert_eq!(grass["values"], serde_json::json!(["off", "bto", "go"]));
        assert_eq!(option("--json")["kind"], "flag");
        assert!(option("--json")["default"].is_null());
        assert_eq!(option("--worlds")["list"], true);
        assert_eq!(option("--far-lod-match")["kind"], "number");
        assert_eq!(option("--runtime-min-copies")["kind"], "integer");
        // The options of `lodforge` itself that a build takes too.
        assert_eq!(option("--bc7")["global"], true);
        assert_eq!(option("--mode")["values"], serde_json::json!(["dyndolod"]));
        assert!(!option("--texgen")["help"].as_str().unwrap().is_empty());
    }
}
