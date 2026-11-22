//! Configuration of the child worldspace copies: the childworld INI of a child, the
//! `mod_world_ignore`, `childworldfull` and `ChildworldMatches` lists.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::ini::{Ini, decode};

/// Settings of one child worldspace for its parent.
#[derive(Debug, Clone, Default)]
pub struct ChildSettings {
    pub scan_child: bool,
    /// `IgnoreChildEDID<Preset>`, lower-case substrings of base EditorIDs.
    pub ignore_edid: Vec<String>,
    /// Plugins whose references `mod_world_ignore.txt` ignores in this child (lower-case).
    pub ignore_plugins: HashSet<String>,
}

/// `Configs\DynDOLOD_SSE_mod_world_ignore.txt` ("ignore all references added by mod to
/// worldspace"): `plugin=World,World` lines, `//` comments. A reference in a listed worldspace is
/// ignored when the listed plugin defines it or holds its winning record (golden Ultra run,
/// skyrim-cs-base 2026-10-22: `JKs Skyrim.esp=MarkarthWorld,SolitudeWorld,WindhelmWorld` skipped
/// 1329 references JK's Skyrim adds there, 24 Skyrim.esm ones it overrides and 6 of its own
/// that a patch overrides; its Whiterun and Riften references were copied).
#[derive(Debug, Clone, Default)]
pub struct ModWorldIgnore(pub HashMap<String, HashSet<String>>);

impl ModWorldIgnore {
    pub fn parse(text: &str) -> ModWorldIgnore {
        let mut m: HashMap<String, HashSet<String>> = HashMap::new();
        for line in text.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with("//") || l.starts_with(';') {
                continue;
            }
            if let Some((plugin, worlds)) = l.split_once('=') {
                let set = m.entry(plugin.trim().to_ascii_lowercase()).or_default();
                set.extend(worlds.split(',').map(|w| w.trim().to_ascii_lowercase()).filter(|w| !w.is_empty()));
            }
        }
        ModWorldIgnore(m)
    }

    pub fn read(dir: &Path) -> ModWorldIgnore {
        std::fs::read(crate::overlay::path(dir, r"Configs\DynDOLOD_SSE_mod_world_ignore.txt")).map(|b| ModWorldIgnore::parse(&decode(&b))).unwrap_or_default()
    }

    /// The plugins (lower-case) whose references are ignored in worldspace `world` (EditorID).
    pub fn plugins_for(&self, world: &str) -> HashSet<String> {
        let w = world.to_ascii_lowercase();
        self.0.iter().filter(|(_, ws)| ws.contains(&w)).map(|(p, _)| p.clone()).collect()
    }
}

/// Whether a reference defined by `owner` whose winning record is in `winner` (both lower-case)
/// is ignored by a [`ModWorldIgnore::plugins_for`] set.
pub fn mod_world_ignored(ignore: &HashSet<String>, owner: &str, winner: &str) -> bool {
    !ignore.is_empty() && (ignore.contains(owner) || ignore.contains(winner))
}

/// References (`plugin` lower-case, object id) of `Configs\DynDOLOD_SSE_childworldfull.txt`.
pub fn full_model_refs(dir: &Path) -> HashSet<(String, u32)> {
    let Ok(b) = std::fs::read(crate::overlay::path(dir, r"Configs\DynDOLOD_SSE_childworldfull.txt")) else { return HashSet::new() };
    decode(&b)
        .lines()
        .filter(|l| !l.trim_start().starts_with(';'))
        .filter_map(|l| {
            let mut p = l.split(';');
            let plugin = p.next()?.trim().to_ascii_lowercase();
            Some((plugin, u32::from_str_radix(p.next()?.trim(), 16).ok()? & 0x00FF_FFFF))
        })
        .collect()
}

/// Reads `Configs\DynDOLOD_SSE_childworld_<child>.ini`, section `[<parent>]`; `None` when the
/// file or section is missing or a `NoScan...IfPluginExists` plugin is loaded.
pub fn settings(dir: &Path, child: &str, parent: &str, preset: &str, plugins: &[String]) -> Option<ChildSettings> {
    let ini = Ini::read(&crate::overlay::path(dir, &format!(r"Configs\DynDOLOD_SSE_childworld_{child}.ini"))).ok()?;
    let get = |k: &str| ini.get(parent, k).map(str::trim);
    get("ScanChild")?;
    let loaded: HashSet<String> = plugins.iter().map(|p| p.to_ascii_lowercase()).collect();
    for k in ["NoScanIfPluginExists", "NoScanChildIfPluginExists"] {
        if get(k).is_some_and(|v| v.split(',').any(|p| loaded.contains(&p.trim().to_ascii_lowercase()))) {
            return None;
        }
    }
    let list = |k: &str| -> Vec<String> { get(k).unwrap_or("").split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()).collect() };
    Some(ChildSettings { scan_child: get("ScanChild") == Some("1"), ignore_edid: list(&format!("IgnoreChildEDID{preset}")), ignore_plugins: ModWorldIgnore::read(dir).plugins_for(child) })
}

/// Known child/parent pairs of `Configs\DynDOLOD_SSE_ChildworldMatches.txt`: child side
/// (`plugin` lower-case, object id) -> parent sides.
pub fn known_matches(dir: &Path) -> HashMap<(String, u32), Vec<(String, u32)>> {
    let mut out: HashMap<(String, u32), Vec<(String, u32)>> = HashMap::new();
    let Ok(b) = std::fs::read(crate::overlay::path(dir, r"Configs\DynDOLOD_SSE_ChildworldMatches.txt")) else { return out };
    for l in decode(&b).lines().filter(|l| !l.trim_start().starts_with(';')) {
        let p: Vec<&str> = l.splitn(5, ';').collect();
        if p.len() < 4 {
            continue;
        }
        let id = |s: &str| u32::from_str_radix(s.trim(), 16).ok().map(|v| v & 0x00FF_FFFF);
        if let (Some(c), Some(pa)) = (id(p[1]), id(p[3])) {
            out.entry((p[0].trim().to_ascii_lowercase(), c)).or_default().push((p[2].trim().to_ascii_lowercase(), pa));
        }
    }
    out
}
