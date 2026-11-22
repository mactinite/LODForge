// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! LODForge guided UI. The frontend (dist/) walks through instance -> worldspaces -> options ->
//! output -> build; the backend runs the `lodforge` CLI (`info --json`, `build --json`) and
//! forwards its output lines to the window as `build-line` / `build-error` events, then one
//! `build-exit` event once both streams are read to their end and the process has exited.
//!
//! `lodforge-ui.exe --instance <folder> [--profile <name>]` prefills step 0 and scans at start.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod catalogue;
mod cli;
mod config;
#[cfg(windows)]
mod job;
mod profile;
mod reports;
mod session;
mod viewer;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State, Window};

use session::{BuildEvent, Builds};

/// Events sent to the window (the names the frontend listens for, `backend.ts` `EVENTS`).
const EVENT_BUILD_LINE: &str = "build-line";
const EVENT_BUILD_ERROR: &str = "build-error";
const EVENT_BUILD_EXIT: &str = "build-exit";
const EVENT_VIEWER_ERROR: &str = "viewer-error";

/// `--instance` / `--profile` from the command line (or from the usvfs relaunch handoff).
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
struct LaunchArgs {
    instance: Option<String>,
    profile: Option<String>,
}

impl LaunchArgs {
    /// Accepts `--flag value` and `--flag=value`; anything else is logged and ignored.
    fn parse(args: impl IntoIterator<Item = String>) -> Self {
        let mut out = Self::default();
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            let (flag, inline) = match a.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (a.clone(), None),
            };
            let slot = match flag.as_str() {
                "--instance" => &mut out.instance,
                "--profile" => &mut out.profile,
                _ => {
                    log(&format!("ignoring argument {a:?}"));
                    continue;
                }
            };
            *slot = inline.or_else(|| it.next()).filter(|v| !v.trim().is_empty());
        }
        out
    }

    fn is_empty(&self) -> bool {
        self.instance.is_none() && self.profile.is_none()
    }
}

/// `LODFORGE_UI_LOG=<file>` appends one line per step; the UI has no console.
pub(crate) fn log(msg: &str) {
    if let Ok(p) = std::env::var("LODFORGE_UI_LOG") {
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Carries the arguments across the explorer.exe relaunch, which cannot pass any:
/// `%LOCALAPPDATA%\LODForge\launch-args.json`, taken once and only while fresh.
fn handoff_file() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("LODForge").join("launch-args.json"))
}

const HANDOFF_MAX_AGE_SECS: u64 = 60;

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[derive(Serialize, Deserialize)]
struct Handoff {
    /// Unix seconds when written.
    at: u64,
    args: LaunchArgs,
}

fn write_handoff(args: &LaunchArgs) {
    let Some(p) = handoff_file() else {
        return log("LOCALAPPDATA is not set; the launch arguments are lost");
    };
    let body = serde_json::to_string(&Handoff { at: now_secs(), args: args.clone() }).unwrap_or_default();
    let res = p.parent().map(std::fs::create_dir_all).transpose().and_then(|_| std::fs::write(&p, body));
    match res {
        Ok(()) => log(&format!("wrote launch arguments {args:?} to {}", p.display())),
        Err(e) => log(&format!("writing {} failed ({e}); the launch arguments are lost", p.display())),
    }
}

/// Reads and deletes the handoff file; a stale or unreadable one is deleted and ignored.
fn take_handoff() -> LaunchArgs {
    let Some(p) = handoff_file() else { return LaunchArgs::default() };
    let Ok(text) = std::fs::read_to_string(&p) else { return LaunchArgs::default() };
    let _ = std::fs::remove_file(&p);
    match serde_json::from_str::<Handoff>(&text) {
        Ok(h) if now_secs().saturating_sub(h.at) <= HANDOFF_MAX_AGE_SECS => {
            log(&format!("took launch arguments {:?} from {}", h.args, p.display()));
            h.args
        }
        Ok(h) => {
            log(&format!("ignored stale {} ({} s old)", p.display(), now_secs().saturating_sub(h.at)));
            LaunchArgs::default()
        }
        Err(e) => {
            log(&format!("ignored unreadable {} ({e})", p.display()));
            LaunchArgs::default()
        }
    }
}

// The commands: thin wrappers over the modules. Those that read files or run processes are
// `async` commands: Tauri runs plain ones on the main thread, where they would freeze the
// window meanwhile.

/// Called by the frontend at start to prefill the instance and profile.
#[tauri::command]
fn launch_args(args: State<'_, LaunchArgs>) -> LaunchArgs {
    args.inner().clone()
}

#[tauri::command(async)]
fn list_profiles(instance: String) -> Result<Vec<String>, String> {
    profile::list_profiles(instance)
}

#[tauri::command(async)]
fn mo2_running() -> bool {
    profile::mo2_running()
}

/// Scans the profile (`lodforge info --json`); the scan takes seconds, so it runs on a blocking
/// thread.
#[tauri::command]
async fn profile_info(instance: String, profile: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || profile::scan_profile(&instance, &profile)).await.map_err(|e| e.to_string())?
}

/// What `lodforge build --describe` says a build takes (options with their kinds and defaults,
/// stage ids), for the frontend to check its option table against; `null` from a lodforge.exe
/// that cannot describe itself. The CLI is asked once (see [`catalogue::known`]).
#[tauri::command(async)]
fn build_catalogue() -> Result<Option<catalogue::Catalogue>, String> {
    Ok(catalogue::known()?.catalogue().cloned())
}

/// A build's events as the window's: `build-line` / `build-error` with the line, `build-exit`
/// with [`session::BuildExit`].
fn build_events(window: Window) -> session::Emit {
    Arc::new(move |event| {
        let _ = match event {
            BuildEvent::Line(line) => window.emit(EVENT_BUILD_LINE, line),
            BuildEvent::ErrorLine(line) => window.emit(EVENT_BUILD_ERROR, line),
            BuildEvent::Exit(exit) => window.emit(EVENT_BUILD_EXIT, exit),
        };
    })
}

/// Runs `lodforge <args>` (a `build --json ...` command line from the frontend's option catalog)
/// and forwards its output lines as `build-line` / `build-error` events. The build's end is one
/// `build-exit` event, sent after both streams were read to their end, so no line of a finished
/// build arrives after it.
#[tauri::command(async)]
fn start_build(window: Window, builds: State<'_, Arc<Builds>>, args: Vec<String>) -> Result<(), String> {
    builds.start(move || session::build_command(args), build_events(window))
}

/// Kills the build (with the processes it started). The reader threads then reach the end of
/// its output and `build-exit` follows, marked cancelled, once its work folder is removed.
#[tauri::command]
fn cancel_build(builds: State<'_, Arc<Builds>>) {
    builds.cancel();
}

/// Every config file LODForge reads: DynDOLOD's `Configs\*.txt|ini`, `Rules\*.ini` and
/// DynDOLOD_SSE.ini, merged with the overlay's copies (case-insensitive names).
#[tauri::command(async)]
fn config_files(instance: String) -> Result<Vec<config::ConfigFile>, String> {
    config::config_files(instance)
}

#[tauri::command(async)]
fn read_config(instance: String, name: String) -> Result<String, String> {
    config::read_config(instance, name)
}

#[tauri::command(async)]
fn write_config(instance: String, name: String, text: String) -> Result<(), String> {
    config::write_config(instance, name, text)
}

#[tauri::command(async)]
fn reset_config(instance: String, name: String) -> Result<(), String> {
    config::reset_config(instance, name)
}

#[tauri::command(async)]
fn read_report(instance: String, out: Option<String>, mo2_mod: Option<String>, name: String) -> Result<String, String> {
    reports::read_report(instance, out, mo2_mod, name)
}

/// The Done screen's "Inspect LODs": opens the viewer (`lodforge view`) on the build's output.
#[tauri::command(async)]
fn open_viewer(window: Window, req: viewer::ViewerRequest) -> Result<(), String> {
    viewer::open_viewer(window, req)
}

/// Mod Organizer 2 starts its tools inside the usvfs virtual file system and injects its hook DLL
/// into every process they spawn. WebView2's helper processes (`msedgewebview2.exe`) do not
/// survive that injection, and the UI dies with them a few seconds after launch. LODForge reads
/// the MO2 instance folders directly and needs nothing from the VFS, so when this process finds
/// the hook DLL loaded it starts itself again through the desktop shell (`explorer.exe` hands the
/// launch to the already-running, unhooked shell process) and exits. The restarted UI runs
/// outside the VFS; the MO2 tool entry can point at `lodforge-ui.exe` as it would for any tool.
///
/// Verified on MO2 2.5.2 / usvfs 0.5.6.1 (2026-10-20). The alternative, calling usvfs's exported
/// `usvfsBlacklistExecutable` for the WebView2 runtime from inside the hooked process, faults
/// inside `usvfs_x64.dll`: that export is for the MO2 process that owns the parameters, not for
/// injected children. Adding `msedgewebview2.exe` to MO2's executables blacklist setting works
/// too, but has to be carried by every instance.
///
/// Explorer passes no arguments, so `args` cross the relaunch in the handoff file
/// ([`write_handoff`] here, [`take_handoff`] in the restarted UI).
/// The UI has no console; `LODFORGE_UI_LOG=<file>` appends one line per step for diagnosis.
#[cfg(windows)]
fn escape_usvfs(args: &LaunchArgs) {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> *mut c_void;
    }

    let dll: Vec<u16> = "usvfs_x64.dll".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: a NUL-terminated UTF-16 module name; a null result means the DLL is not loaded.
    if unsafe { GetModuleHandleW(dll.as_ptr()) }.is_null() {
        return;
    }
    log("usvfs_x64.dll is loaded: running inside MO2's virtual file system");
    if std::env::var_os("LODFORGE_UI_STAY_HOOKED").is_some() {
        log("LODFORGE_UI_STAY_HOOKED set; continuing inside the VFS");
        return;
    }
    match std::env::current_exe() {
        Ok(exe) => {
            if !args.is_empty() {
                write_handoff(args);
            }
            log("starting again outside the virtual file system through explorer.exe");
            match Command::new("explorer.exe").arg(&exe).spawn() {
                Ok(_) => std::process::exit(0),
                Err(e) => {
                    log(&format!("explorer.exe relaunch failed ({e}); continuing hooked"));
                    // This process keeps its own arguments; drop the file so a later start ignores it.
                    if !args.is_empty() {
                        let _ = take_handoff();
                    }
                }
            }
        }
        Err(e) => log(&format!("current_exe failed ({e}); continuing hooked")),
    }
}

fn main() {
    let mut args = LaunchArgs::parse(std::env::args().skip(1));
    if !args.is_empty() {
        log(&format!("launch arguments {args:?}"));
    }
    #[cfg(windows)]
    escape_usvfs(&args);
    if args.is_empty() {
        args = take_handoff();
    }
    // Asks the CLI what a build takes while the window opens, so neither the frontend's
    // question nor the first build waits for it.
    std::thread::spawn(|| {
        if let Err(e) = catalogue::known() {
            log(&format!("the build options of the CLI are not known yet: {e}"));
        }
    });
    tauri::Builder::default()
        .manage(Arc::new(Builds::default()))
        .manage(args)
        .invoke_handler(tauri::generate_handler![launch_args, list_profiles, mo2_running, profile_info, build_catalogue, start_build, cancel_build, open_viewer, config_files, read_config, write_config, reset_config, read_report])
        .build(tauri::generate_context!())
        .expect("error while running LODForge UI")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                app.state::<Arc<Builds>>().stop_on_exit();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::LaunchArgs;

    fn parse(a: &[&str]) -> LaunchArgs {
        LaunchArgs::parse(a.iter().map(|s| s.to_string()))
    }

    #[test]
    fn parses_instance_and_profile() {
        let a = parse(&["--instance", "D:/Modlists/skyrim-cs", "--profile=LODForge"]);
        assert_eq!(a.instance.as_deref(), Some("D:/Modlists/skyrim-cs"));
        assert_eq!(a.profile.as_deref(), Some("LODForge"));
        assert!(parse(&[]).is_empty());
        assert!(parse(&["--instance", "", "--stray"]).is_empty());
    }
}
