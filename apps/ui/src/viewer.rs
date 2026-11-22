// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The LOD viewer (`lodforge view`), started on a build's output.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tauri::{Emitter, Window};

use crate::cli::{cli, command};
use crate::log;

/// Lines of a failed viewer's error output shown in the window.
const VIEWER_ERROR_LINES: usize = 12;

/// The Done screen's "Inspect LODs": opens the viewer (`lodforge view`) on the build's output.
#[derive(Deserialize)]
pub(crate) struct ViewerRequest {
    instance: String,
    profile: String,
    world: String,
    #[serde(default)]
    out: Option<String>,
    #[serde(default)]
    mo2_mod: Option<String>,
}

/// The viewer runs on its own; when it ends with an error (no LOD for the worldspace, no GPU,
/// a profile that does not open), the end of its error output goes to the window as a
/// `viewer-error` event.
pub(crate) fn open_viewer(window: Window, req: ViewerRequest) -> Result<(), String> {
    let out = match (&req.mo2_mod, &req.out) {
        (Some(m), _) => Path::new(&req.instance).join("mods").join(m),
        (None, Some(o)) => PathBuf::from(o),
        _ => return Err("no output folder to inspect".into()),
    };
    if !out.is_dir() {
        return Err(format!("{} is not a folder", out.display()));
    }
    let mut c = command();
    c.args(["view", "--out"]).arg(&out).args(["--world", &req.world, "--instance", &req.instance, "--profile", &req.profile]);
    let mut child = c.stdout(Stdio::null()).stderr(Stdio::piped()).spawn().map_err(|e| format!("running {}: {e}", cli().display()))?;
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        // Reads to the end (the viewer's lifetime), keeping the last lines.
        let mut last: std::collections::VecDeque<String> = std::collections::VecDeque::new();
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            if last.len() == VIEWER_ERROR_LINES {
                last.pop_front();
            }
            last.push_back(String::from_utf8_lossy(&line).trim_end().to_string());
            line.clear();
        }
        match child.wait() {
            Ok(status) if status.success() => {}
            Ok(status) => {
                let text = last.into_iter().collect::<Vec<_>>().join("\n");
                log(&format!("viewer exit {:?}: {text}", status.code()));
                let message = if text.trim().is_empty() { format!("the viewer ended with exit code {}", status.code().unwrap_or(-1)) } else { text };
                let _ = window.emit(crate::EVENT_VIEWER_ERROR, message);
            }
            Err(e) => log(&format!("waiting for the viewer: {e}")),
        }
    });
    Ok(())
}
