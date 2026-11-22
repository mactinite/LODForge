// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The DynDOLOD config files LODForge reads, and their edited copies in the LODForge Config
//! overlay mod of an instance.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::log;

pub(crate) const OVERLAY_MOD: &str = "LODForge Config";

/// DynDOLOD's `Edit Scripts\DynDOLOD` folder in the instance.
pub(crate) fn dyndolod_dir(instance: &Path) -> PathBuf {
    instance.join(r"tools\DynDOLOD\Edit Scripts\DynDOLOD")
}

/// The overlay folder the CLI reads first (lodforge_dyndolod::overlay).
pub(crate) fn overlay_dir(instance: &Path) -> PathBuf {
    instance.join("mods").join(OVERLAY_MOD).join("DynDOLOD")
}

/// Format id for the frontend's table editors (configFormats.ts), from the file name.
pub(crate) fn config_format(name: &str) -> &'static str {
    let n = name.to_ascii_lowercase();
    if n.starts_with("rules\\") {
        "rules"
    } else if n.contains("mod_world_ignore") {
        "mod_world_ignore"
    } else if n.contains("childworldfull") || n.contains("xesplod") {
        "plugin_formid"
    } else if n.contains("childworldmatches") {
        "childworld_matches"
    } else if n.contains("mesh_crc32") {
        "mesh_crc"
    } else if n.contains("worldspace_ignore") {
        "plugin_formid"
    } else if n.contains("misnamed") || n.contains("default_lod") {
        "path_list"
    } else if n.contains("mesh_replace") {
        "mesh_replace"
    } else if n.contains("texgen_copy") {
        "texture_copy"
    } else if n.contains("texgen_billboards") || n.contains("required_billboards") {
        "texgen_billboards"
    } else if n.ends_with(".ini") {
        "ini"
    } else {
        "text"
    }
}

/// A config name from the frontend: a relative path below the DynDOLOD folder, in `Configs` or
/// `Rules` (or DynDOLOD_SSE.ini), with no `..`.
pub(crate) fn check_config_name(name: &str) -> Result<(), String> {
    let n = name.replace('/', "\\");
    let lower = n.to_ascii_lowercase();
    let ok_dir = lower.starts_with("configs\\") || lower.starts_with("rules\\") || lower == "dyndolod_sse.ini";
    let ok_ext = lower.ends_with(".txt") || lower.ends_with(".ini");
    if !ok_dir || !ok_ext || n.split('\\').any(|p| p == ".." || p.is_empty()) || n.contains(':') {
        return Err(format!("not a DynDOLOD config file: {name}"));
    }
    Ok(())
}

/// Whether the LODForge build reads this file (the others are DynDOLOD/TexGen-only).
pub(crate) fn config_used(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("rules\\")
        || n == "dyndolod_sse.ini"
        || ["mod_world_ignore", "childworldfull", "childworld_", "childworldmatches", "mesh_crc32", "xesplod", "misnamed", "flat_normals"].iter().any(|k| n.contains(&format!("dyndolod_sse_{k}")))
}

#[derive(Serialize)]
pub(crate) struct ConfigFile {
    name: String,
    format: &'static str,
    source: &'static str,
    size: u64,
    used: bool,
}

/// Every config file LODForge reads: DynDOLOD's `Configs\*.txt|ini`, `Rules\*.ini` and
/// DynDOLOD_SSE.ini, merged with the overlay's copies (case-insensitive names).
pub(crate) fn config_files(instance: String) -> Result<Vec<ConfigFile>, String> {
    let instance = PathBuf::from(instance);
    let (dd, ov) = (dyndolod_dir(&instance), overlay_dir(&instance));
    let mut by_name: std::collections::BTreeMap<String, ConfigFile> = std::collections::BTreeMap::new();
    for (root, source) in [(&dd, "dyndolod"), (&ov, "overlay")] {
        let mut add = |rel: String, path: &Path| {
            // Only Skyrim SE's files (DynDOLOD also ships Enderal, Fallout 4 and TES5 ones).
            let file = rel.rsplit('\\').next().unwrap_or(&rel).to_ascii_lowercase();
            if check_config_name(&rel).is_err() || !file.starts_with("dyndolod_sse") {
                return;
            }
            let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            by_name.insert(rel.to_ascii_lowercase(), ConfigFile { format: config_format(&rel), used: config_used(&rel), name: rel, source, size });
        };
        for sub in ["Configs", "Rules"] {
            if let Ok(rd) = std::fs::read_dir(root.join(sub)) {
                for e in rd.flatten().filter(|e| e.path().is_file()) {
                    add(format!("{sub}\\{}", e.file_name().to_string_lossy()), &e.path());
                }
            }
        }
        let ini = root.join("DynDOLOD_SSE.ini");
        if ini.is_file() {
            add("DynDOLOD_SSE.ini".into(), &ini);
        }
    }
    if by_name.is_empty() {
        return Err(format!("no DynDOLOD config files in {}", dd.display()));
    }
    Ok(by_name.into_values().collect())
}

/// The file in use for `name`: the overlay's copy, else DynDOLOD's (case-insensitive lookup).
pub(crate) fn resolve_config(instance: &Path, name: &str) -> Option<PathBuf> {
    for root in [overlay_dir(instance), dyndolod_dir(instance)] {
        let p = root.join(name);
        if p.is_file() {
            return Some(p);
        }
        let (dir, file) = match name.rsplit_once('\\') {
            Some((d, f)) => (root.join(d), f),
            None => (root.clone(), name),
        };
        if let Ok(rd) = std::fs::read_dir(dir) {
            if let Some(e) = rd.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(file)) {
                return Some(e.path());
            }
        }
    }
    None
}

/// Config text, decoded as UTF-8 or else Latin-1 (DynDOLOD's files are ANSI).
pub(crate) fn read_config(instance: String, name: String) -> Result<String, String> {
    check_config_name(&name)?;
    let instance = PathBuf::from(instance);
    let p = resolve_config(&instance, &name.replace('/', "\\")).ok_or_else(|| format!("{name} not found"))?;
    let bytes = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s.trim_start_matches('\u{feff}').to_string(),
        Err(e) => e.into_bytes().iter().map(|&b| b as char).collect(),
    })
}

/// Saves an edited copy into the LODForge Config mod (created with a meta.ini on first save).
pub(crate) fn write_config(instance: String, name: String, text: String) -> Result<(), String> {
    check_config_name(&name)?;
    let instance = PathBuf::from(instance);
    let p = overlay_dir(&instance).join(name.replace('/', "\\"));
    std::fs::create_dir_all(p.parent().unwrap()).map_err(|e| format!("{}: {e}", p.display()))?;
    let meta = instance.join("mods").join(OVERLAY_MOD).join("meta.ini");
    if !meta.exists() {
        let _ = std::fs::write(&meta, "[General]\r\nmodid=0\r\nversion=\r\ncomments=Edited DynDOLOD config files from the LODForge UI. LODForge reads these first; DynDOLOD itself does not.\r\n");
    }
    std::fs::write(&p, text).map_err(|e| format!("{}: {e}", p.display()))?;
    log(&format!("saved {}", p.display()));
    Ok(())
}

/// Deletes the overlay's copy, so DynDOLOD's file is used again.
pub(crate) fn reset_config(instance: String, name: String) -> Result<(), String> {
    check_config_name(&name)?;
    let instance = PathBuf::from(instance);
    let p = overlay_dir(&instance).join(name.replace('/', "\\"));
    if p.is_file() {
        std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}


#[cfg(test)]
mod tests {
    use super::{check_config_name, config_format, config_used};

    #[test]
    fn config_names_and_formats() {
        assert!(check_config_name(r"Configs\DynDOLOD_SSE_mod_world_ignore.txt").is_ok());
        assert!(check_config_name("DynDOLOD_SSE.ini").is_ok());
        assert!(check_config_name(r"Configs\..\..\x.txt").is_err());
        assert!(check_config_name(r"C:\x.ini").is_err());
        assert_eq!(config_format(r"Rules\DynDOLOD_SSE_High.ini"), "rules");
        assert_eq!(config_format(r"Configs\DynDOLOD_SSE_xesplod.txt"), "plugin_formid");
        assert!(config_used(r"Configs\DynDOLOD_SSE_childworld_MarkarthWorld.ini"));
        assert!(config_used(r"Configs\DynDOLOD_SSE_ChildworldMatches.txt"));
        assert!(!config_used(r"Configs\DynDOLOD_SSE_TexGen_copy_skyrimesm.txt"));
    }
}
