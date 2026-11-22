// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The `lodforge` CLI this UI drives, and how its child processes are started.

use std::path::PathBuf;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Windows process creation flag: no console window for a console child.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The CLI next to this executable (same cargo target folder), or `LODFORGE_CLI`.
pub(crate) fn cli() -> PathBuf {
    if let Ok(p) = std::env::var("LODFORGE_CLI") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("lodforge.exe")
}

/// Keeps a console child from opening a console window.
pub(crate) fn no_window(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

pub(crate) fn command() -> Command {
    let mut c = Command::new(cli());
    no_window(&mut c);
    c
}
