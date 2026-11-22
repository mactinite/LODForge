// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! What the first step asks about an MO2 instance: its profiles, whether Mod Organizer is
//! running, and the profile's scan (`lodforge info --json`).

use std::path::Path;
use std::process::Command;

use crate::cli::{cli, command, no_window};

/// The profiles of an MO2 instance (the folders under `profiles`).
pub(crate) fn list_profiles(instance: String) -> Result<Vec<String>, String> {
    let dir = Path::new(&instance).join("profiles");
    let mut out: Vec<String> = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.filter_map(|e| e.ok()).filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    out.sort();
    Ok(out)
}

/// Whether Mod Organizer 2 is running (it rewrites `modlist.txt`, so `--enable` needs it closed).
pub(crate) fn mo2_running() -> bool {
    no_window(Command::new("tasklist").args(["/FI", "IMAGENAME eq ModOrganizer.exe", "/NH"])).output().map(|o| String::from_utf8_lossy(&o.stdout).contains("ModOrganizer.exe")).unwrap_or(false)
}

/// The profile summary `lodforge info --json` prints.
pub(crate) fn scan_profile(instance: &str, profile: &str) -> Result<serde_json::Value, String> {
    let out = command().args(["info", "--json", "--instance", instance, "--profile", profile]).output().map_err(|e| format!("running {}: {e}", cli().display()))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or("no JSON from lodforge info")?;
    serde_json::from_str(line).map_err(|e| e.to_string())
}
