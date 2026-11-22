// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The reports a build writes into its output.

use std::path::{Path, PathBuf};

/// A report the build wrote into its output (`LODForge_TreeReport_<World>.csv`).
pub(crate) fn read_report(instance: String, out: Option<String>, mo2_mod: Option<String>, name: String) -> Result<String, String> {
    if name.contains(['\\', '/', ':']) || !name.starts_with("LODForge_") {
        return Err(format!("not a LODForge report: {name}"));
    }
    let dir = match (&mo2_mod, &out) {
        (Some(m), _) => Path::new(&instance).join("mods").join(m),
        (None, Some(o)) => PathBuf::from(o),
        _ => return Err("no output folder".into()),
    };
    let p = dir.join(&name);
    std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))
}
