//! `lodforge info --json`: what a build can do for a profile: plugins, LOD worldspaces, seasons
//! with swap files. Used by the UI.

use std::time::Instant;

use anyhow::Result;

use crate::profile::ProfileArgs;

#[derive(clap::Args)]
pub struct Args {
    #[command(flatten)]
    pub profile: ProfileArgs,
    #[arg(long)]
    pub json: bool,
}

pub fn run(a: &Args) -> Result<()> {
    let t = Instant::now();
    let p = a.profile.open()?;
    let worlds = crate::build::lod_worlds(&p)?;
    let mut seasons: Vec<String> = Vec::new();
    for path in p.vfs.list_prefix("seasons\\") {
        let up = path.to_ascii_uppercase();
        for s in crate::profile::SEASON_CODES {
            if up.ends_with(&format!("{s}.INI")) && !seasons.iter().any(|x| x == s) {
                seasons.push(s.into());
            }
        }
    }
    seasons.sort_by_key(|s| crate::profile::SEASON_CODES.iter().position(|x| x == s));
    // LODForge Runtime: its SKSE plugin in the load order, and the NGIO grass cache far grass reads.
    let runtime_plugin = p.vfs.exists(r"skse\plugins\lodforgeruntime.dll");
    let grass_cache = p.vfs.list_prefix("grass\\").iter().filter(|f| f.ends_with(".cgid")).count();
    // DynDOLOD DLL NG: what the dynamic LOD of DynDOLOD.esm/.esp needs in game.
    let dyndolod_dll = p.vfs.loose_path(r"SKSE\Plugins\DynDOLOD.DLL").is_some();
    if a.json {
        println!("{}", info_line(&Info { plugins: p.plugin_names.len(), worlds: &worlds, seasons: &seasons, missing_archives: p.missing_archives.len(), runtime_plugin, grass_cache, dyndolod_dll, ms: t.elapsed().as_millis() }));
    } else {
        println!("{} plugins; LOD worldspaces: {worlds:?}; seasons with swap files: {seasons:?}; {} missing archives; LODForge Runtime plugin: {}; grass cache files: {grass_cache}; {} ms", p.plugin_names.len(), p.missing_archives.len(), if runtime_plugin { "yes" } else { "no" }, t.elapsed().as_millis());
    }
    Ok(())
}

/// What `info --json` reports.
struct Info<'a> {
    plugins: usize,
    worlds: &'a [String],
    seasons: &'a [String],
    missing_archives: usize,
    runtime_plugin: bool,
    grass_cache: usize,
    dyndolod_dll: bool,
    ms: u128,
}

/// The one JSON line of `info --json` (the UI reads it; the members keep their order).
fn info_line(i: &Info<'_>) -> String {
    use crate::build::{js, json_object};
    json_object(&[
        ("plugins", js(&i.plugins)),
        ("worlds", js(i.worlds)),
        ("seasons", js(i.seasons)),
        ("missing_archives", js(&i.missing_archives)),
        ("runtime_plugin", js(&i.runtime_plugin)),
        ("grass_cache", js(&i.grass_cache)),
        ("dyndolod_dll", js(&i.dyndolod_dll)),
        ("ms", js(&i.ms)),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_json_is_the_text_the_ui_has_read_so_far() {
        let worlds = ["Tamriel".to_string(), "DLC2SolstheimWorld".to_string()];
        let seasons = ["SPR".to_string(), "WIN".to_string()];
        let i = Info { plugins: 236, worlds: &worlds, seasons: &seasons, missing_archives: 0, runtime_plugin: true, grass_cache: 11234, dyndolod_dll: false, ms: 212 };
        assert_eq!(info_line(&i), r#"{"plugins":236,"worlds":["Tamriel","DLC2SolstheimWorld"],"seasons":["SPR","WIN"],"missing_archives":0,"runtime_plugin":true,"grass_cache":11234,"dyndolod_dll":false,"ms":212}"#);
        assert_eq!(info_line(&Info { worlds: &[], seasons: &[], ..i }), r#"{"plugins":236,"worlds":[],"seasons":[],"missing_archives":0,"runtime_plugin":true,"grass_cache":11234,"dyndolod_dll":false,"ms":212}"#);
    }
}
