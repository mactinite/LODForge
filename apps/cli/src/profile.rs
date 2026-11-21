//! Opening an MO2 profile: VFS (loose + archives) and load order.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};

use lodforge_archive::{archive_load_order, ini_archive_list, Mo2Layout, Vfs};
use lodforge_esp::{mo2_active_plugins, LoadOrder};

pub struct Profile {
    pub game_dir: PathBuf,
    pub vfs: Vfs,
    pub plugin_names: Vec<String>,
    pub load_order: LoadOrder,
    pub missing_archives: Vec<String>,
    pub timings_ms: [u128; 3],
    /// The game's language, lower case ([`game_language`]).
    pub language: String,
}

#[derive(clap::Args, Clone)]
pub struct ProfileArgs {
    /// MO2 instance root (contains ModOrganizer.exe, mods\, profiles\).
    #[arg(long)]
    pub instance: PathBuf,
    #[arg(long, default_value = "Default")]
    pub profile: String,
    /// Game folder (contains Data\ and Skyrim.ccc). Defaults to `<instance>\Stock Game`.
    #[arg(long)]
    pub game: Option<PathBuf>,
    /// Leave these enabled mods out of the input (comma separated), e.g. earlier LOD output.
    #[arg(long, value_delimiter = ',')]
    pub exclude_mod: Vec<String>,
    /// Leave these active plugins out of the load order (comma separated).
    #[arg(long, value_delimiter = ',')]
    pub exclude_plugin: Vec<String>,
}

impl ProfileArgs {
    pub fn game_dir(&self) -> PathBuf {
        self.game.clone().unwrap_or_else(|| self.instance.join("Stock Game"))
    }

    pub fn open(&self) -> Result<Profile> {
        open_filtered(&self.instance, &self.profile, &self.game_dir(), &self.exclude_mod, &self.exclude_plugin)
    }

    /// The profile's folder (`<instance>\profiles\<profile>`).
    pub fn profile_dir(&self) -> PathBuf {
        self.instance.join("profiles").join(&self.profile)
    }

    /// `<instance>\mods`.
    pub fn mods_dir(&self) -> PathBuf {
        self.instance.join("mods")
    }

    /// Where DynDOLOD is expected when no folder is given: `<instance>\tools\DynDOLOD`.
    pub fn dyndolod_dir(&self) -> PathBuf {
        self.instance.join("tools").join("DynDOLOD")
    }

    /// DynDOLOD's configuration folder when none is given:
    /// `<instance>\tools\DynDOLOD\Edit Scripts\DynDOLOD`.
    pub fn dyndolod_config_dir(&self) -> PathBuf {
        self.dyndolod_dir().join("Edit Scripts").join("DynDOLOD")
    }
}

/// Load-order slot shared by light plugins.
pub const LIGHT_SLOT: u32 = 0xFE;

/// Object id of a load-order form id without its load-order slot (light plugins keep the low 12
/// bits).
pub fn object_id(id: u32) -> u32 {
    if id >> 24 == LIGHT_SLOT { id & 0xFFF } else { id & 0x00FF_FFFF }
}

/// Game units per exterior cell side.
pub const CELL_UNITS: f32 = 4096.0;

/// The exterior cell a position lies in.
pub fn cell_at(pos: [f32; 3]) -> (i32, i32) {
    ((pos[0] / CELL_UNITS).floor() as i32, (pos[1] / CELL_UNITS).floor() as i32)
}

/// WRLD `PNAM` bits: the child worldspace uses its parent's land / LOD data.
pub const PARENT_USE_LAND: u8 = 0x01;
pub const PARENT_USE_LOD: u8 = 0x02;

/// REFR record flags: initially disabled, Is Full LOD.
pub const REF_INITIALLY_DISABLED: u32 = 0x800;
pub const REF_IS_FULL_LOD: u32 = 0x10000;

/// Season codes in the game's order.
pub const SEASON_CODES: [&str; 4] = ["SPR", "SUM", "AUT", "WIN"];

/// Cache folder for generated files that outlive a build (`%LOCALAPPDATA%\LODForge\cache\<kind>`;
/// the temp folder without `LOCALAPPDATA`).
pub fn default_cache_dir(kind: &str) -> PathBuf {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("LODForge").join("cache").join(kind)
}

/// The game INIs of a profile, later files overriding earlier ones (`skyrimprefs.ini`,
/// `skyrim.ini`, `skyrimcustom.ini`): the profile's own when it has local INIs, else the ones in
/// `Documents\My Games\Skyrim Special Edition`.
pub fn game_inis(profile_dir: &Path) -> Vec<lodforge_dyndolod::ini::Ini> {
    game_ini_dir(profile_dir).map(|dir| GAME_INI_FILES.iter().filter_map(|f| lodforge_dyndolod::ini::Ini::read(&dir.join(f)).ok()).collect()).unwrap_or_default()
}

const PREFS_INI: &str = "skyrimprefs.ini";
const GAME_INI_FILES: [&str; 3] = [PREFS_INI, "skyrim.ini", "skyrimcustom.ini"];

/// The folder [`game_inis`] reads: the profile's when it holds any game INI, else Documents.
fn game_ini_dir(profile_dir: &Path) -> Option<PathBuf> {
    if GAME_INI_FILES.iter().any(|f| profile_dir.join(f).is_file()) {
        return Some(profile_dir.to_path_buf());
    }
    std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join("Documents").join("My Games").join("Skyrim Special Edition"))
}

/// `[section] key` of `skyrimprefs.ini` alone: for a setting the game keeps there, a stale copy
/// in `skyrim.ini` must not win.
pub fn prefs_ini_value(profile_dir: &Path, section: &str, key: &str) -> Option<String> {
    let ini = lodforge_dyndolod::ini::Ini::read(&game_ini_dir(profile_dir)?.join(PREFS_INI)).ok()?;
    ini.get(section, key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// `[section] key` of the game INIs ([`game_inis`] order: the last file that has it wins);
/// section and key are matched without case.
pub fn game_ini_value(inis: &[lodforge_dyndolod::ini::Ini], section: &str, key: &str) -> Option<String> {
    inis.iter().rev().find_map(|ini| ini.get(section, key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
}

pub const DEFAULT_LANGUAGE: &str = "english";

/// The game's language (`[General] sLanguage`, lower case; `english` without one): the suffix of
/// the string tables a localized plugin reads (`strings\<plugin>_<language>.strings`).
pub fn game_language(profile_dir: &Path) -> String {
    game_ini_value(&game_inis(profile_dir), "General", "sLanguage").map(|l| l.to_ascii_lowercase()).unwrap_or_else(|| DEFAULT_LANGUAGE.into())
}

pub fn open(instance: &Path, profile: &str, game: &Path) -> Result<Profile> {
    open_filtered(instance, profile, game, &[], &[])
}

/// Opens a profile without the named mods (loose files and their plugins' archives) and plugins.
pub fn open_filtered(instance: &Path, profile: &str, game: &Path, exclude_mods: &[String], exclude_plugins: &[String]) -> Result<Profile> {
    // Edited DynDOLOD config files from the UI (lodforge_dyndolod::overlay), unless excluded.
    let overlay = lodforge_dyndolod::overlay::for_instance(instance);
    let excluded = exclude_mods.iter().any(|m| m.eq_ignore_ascii_case(lodforge_dyndolod::overlay::MOD_NAME));
    lodforge_dyndolod::overlay::set((overlay.is_dir() && !excluded).then_some(overlay));
    let layout = Mo2Layout::portable(instance, profile, &game.join("Data"));

    let t = Instant::now();
    let mut vfs = if exclude_mods.is_empty() {
        Vfs::mo2(&layout).context("building VFS")?
    } else {
        let mut roots = vec![layout.game_data.clone()];
        let mods = layout.enabled_mods().context("reading modlist.txt")?;
        roots.extend(mods.into_iter().filter(|m| !exclude_mods.iter().any(|x| x.eq_ignore_ascii_case(m))).map(|m| layout.mods_dir.join(m)).filter(|p| p.is_dir()));
        if layout.overwrite_dir.is_dir() {
            roots.push(layout.overwrite_dir.clone());
        }
        Vfs::from_roots(roots).context("building VFS")?
    };
    let vfs_ms = t.elapsed().as_millis();

    let t = Instant::now();
    let mut plugin_names = mo2_active_plugins(&layout.profile_dir, Some(&game.join("Skyrim.ccc"))).context("reading load order")?;
    // Plugins that only an excluded mod provided are gone from the VFS too.
    plugin_names.retain(|n| !exclude_plugins.iter().any(|x| x.eq_ignore_ascii_case(n)) && vfs.loose_path(n).is_some());
    let (skipped, kept): (Vec<String>, Vec<String>) = plugin_names.into_iter().partition(|n| is_generated_lod_plugin(n));
    plugin_names = kept;
    if !skipped.is_empty() {
        eprintln!("note: ignoring generated LOD plugins in the load order: {} (output of an earlier LOD run, never an input)", skipped.join(", "));
    }
    let load_order = LoadOrder::open(&plugin_names, |n| vfs.loose_path(n).map(|p| p.to_owned())).context("opening plugins")?;
    let plugins_ms = t.elapsed().as_millis();

    let t = Instant::now();
    // MO2 profiles with local INIs keep them in the profile folder.
    let inis: Vec<PathBuf> = ["skyrim.ini", "skyrimcustom.ini"].iter().map(|n| layout.profile_dir.join(n)).collect();
    let order = archive_load_order(&ini_archive_list(&inis), &plugin_names, &vfs);
    let missing_archives = vfs.add_archives(&order).context("opening archives")?;
    let archives_ms = t.elapsed().as_millis();

    Ok(Profile { game_dir: game.to_path_buf(), vfs, plugin_names, load_order, missing_archives, timings_ms: [vfs_ms, plugins_ms, archives_ms], language: game_language(&layout.profile_dir) })
}

/// Enabled mods of a profile that hold earlier LOD output: mods LODForge created (meta.ini
/// comment) and DynDOLOD output (DynDOLOD.esm or Occlusion.esp in the mod root). A build must not
/// read its own previous results.
pub fn generated_lod_mods(instance: &Path, profile: &str) -> Vec<String> {
    let layout = Mo2Layout::portable(instance, profile, Path::new(""));
    let Ok(mods) = layout.enabled_mods() else { return Vec::new() };
    mods.into_iter()
        .filter(|m| {
            let dir = layout.mods_dir.join(m);
            let ours = std::fs::read_to_string(dir.join("meta.ini")).is_ok_and(|t| t.lines().any(|l| l.trim() == "comments=Generated by LODForge"));
            ours || ["DynDOLOD.esm", "Occlusion.esp"].iter().any(|n| dir.join(n).is_file())
        })
        .collect()
}

/// Plugins a LOD generator writes (DynDOLOD's, or LODForge's own in DynDOLOD mode). DynDOLOD refuses
/// to run while its previous output is active; LODForge leaves them out of the load order it reads,
/// so a profile with an old LOD output enabled builds the same LOD as one without (in LODForge-E2E,
/// DynDOLOD.esm's tree copies otherwise showed up as 3 trees without billboards).
pub fn is_generated_lod_plugin(name: &str) -> bool {
    ["DynDOLOD.esm", "DynDOLOD.esp", "Occlusion.esp"].iter().any(|g| name.eq_ignore_ascii_case(g))
}

#[cfg(test)]
mod tests {
    #[test]
    fn generated_lod_plugins() {
        assert!(super::is_generated_lod_plugin("dyndolod.esm"));
        assert!(super::is_generated_lod_plugin("Occlusion.esp"));
        assert!(!super::is_generated_lod_plugin("DynDOLOD Resources.esp"));
        assert!(!super::is_generated_lod_plugin("Skyrim.esm"));
    }

    #[test]
    fn object_ids_and_cells() {
        assert_eq!(super::object_id(0x0512_3456), 0x12_3456);
        assert_eq!(super::object_id(0xFE01_2ABC), 0xABC);
        assert_eq!(super::cell_at([-1.0, 4096.0, 0.0]), (-1, 1));
    }

    #[test]
    fn game_ini_values() {
        use lodforge_dyndolod::ini::Ini;
        let inis = [Ini::parse("[General]\nuLargeRefLODGridSize=11\n"), Ini::parse("[general]\nugridstoload = 5\nsLanguage=GERMAN\n"), Ini::parse("[Display]\nuGridsToLoad=9\n[General]\nuGridsToLoad=7\n")];
        // Section and key without case, spaces around `=`, the last file wins, other sections ignored.
        assert_eq!(super::game_ini_value(&inis, "General", "uGridsToLoad").as_deref(), Some("7"));
        assert_eq!(super::game_ini_value(&inis[..2], "General", "uGridsToLoad").as_deref(), Some("5"));
        assert_eq!(super::game_ini_value(&inis, "General", "uLargeRefLODGridSize").as_deref(), Some("11"));
        assert_eq!(super::game_ini_value(&inis, "General", "sLanguage").as_deref(), Some("GERMAN"));
        assert_eq!(super::game_ini_value(&inis, "General", "missing"), None);
    }
}
