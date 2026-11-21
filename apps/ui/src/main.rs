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

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{Emitter, Manager, State, Window};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// Events sent to the window (the names the frontend listens for, `backend.ts` `EVENTS`).
const EVENT_BUILD_LINE: &str = "build-line";
const EVENT_BUILD_ERROR: &str = "build-error";
const EVENT_BUILD_EXIT: &str = "build-exit";
const EVENT_VIEWER_ERROR: &str = "viewer-error";

/// Windows process creation flag: no console window for a console child.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How often the build's exit is looked for once its output has ended.
const EXIT_POLL: Duration = Duration::from_millis(50);
/// How long closing the UI waits for a killed build to go before it removes its work folder.
const EXIT_KILL_WAIT: Duration = Duration::from_secs(3);
/// Lines of a failed viewer's error output shown in the window.
const VIEWER_ERROR_LINES: usize = 12;

/// The build in progress.
struct Build {
    child: Arc<Mutex<Child>>,
    /// Holds the build and every process it started; closing it (also when this process ends,
    /// however it ends) kills them.
    #[cfg(windows)]
    job: Option<job::Job>,
    /// The CLI's automatic work folder (`.lodforge-work-<pid>` next to the output), which a
    /// killed build cannot remove itself. `None` when the command line names its own.
    work_dir: Option<PathBuf>,
    cancelled: bool,
}

impl Build {
    /// Kills the build with the processes it started.
    fn kill(&self) {
        #[cfg(windows)]
        if let Some(j) = &self.job {
            j.terminate();
        }
        let _ = self.child.lock().unwrap().kill();
    }
}

/// Running build, so it can be cancelled.
#[derive(Default)]
struct Running(Mutex<Option<Build>>);

/// A Windows job object that kills its processes when its last handle closes. The build is put
/// into one, so a cancel takes the whole process tree and a UI that exits (or crashes) leaves no
/// build behind.
#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;

    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: i32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimitInformation {
        per_process_user_time_limit: i64,
        per_job_user_time_limit: i64,
        limit_flags: u32,
        minimum_working_set_size: usize,
        maximum_working_set_size: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct IoCounters {
        counts: [u64; 6],
    }

    /// `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`.
    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimitInformation {
        basic: BasicLimitInformation,
        io: IoCounters,
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory_used: usize,
        peak_job_memory_used: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn TerminateJobObject(job: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }

    pub struct Job(*mut c_void);

    // SAFETY: a job handle is a process-wide kernel handle; the calls made on it are thread-safe.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// A kill-on-close job holding `child`; `None` when Windows refuses one (the build then
        /// runs without it and a cancel kills the CLI process alone).
        pub fn holding(child: &Child) -> Option<Job> {
            // SAFETY: no attributes and no name; a null result is checked.
            let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if handle.is_null() {
                return None;
            }
            let job = Job(handle);
            let mut info = ExtendedLimitInformation::default();
            info.basic.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: `info` is the structure the class names, with its size; the child's handle
            // is open for as long as `child` lives.
            let ok = unsafe {
                SetInformationJobObject(job.0, JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS, (&raw const info).cast(), size_of::<ExtendedLimitInformation>() as u32) != 0
                    && AssignProcessToJobObject(job.0, child.as_raw_handle().cast()) != 0
            };
            ok.then_some(job)
        }

        /// Ends every process in the job.
        pub fn terminate(&self) {
            // SAFETY: the handle is open until `self` drops.
            unsafe { TerminateJobObject(self.0, 1) };
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by `holding` and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn extended_limit_information_layout() {
            // The size Windows expects for the class on 64-bit targets.
            #[cfg(target_pointer_width = "64")]
            assert_eq!(size_of::<super::ExtendedLimitInformation>(), 144);
        }

        /// Ending the job ends the child and the process the child started.
        #[test]
        fn terminate_ends_the_process_tree() {
            use std::process::{Command, Stdio};
            let mut child = Command::new("cmd").args(["/C", "ping -n 60 127.0.0.1"]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("cmd starts");
            let job = super::Job::holding(&child).expect("a job object");
            // Let cmd start ping, so the job holds two processes.
            std::thread::sleep(std::time::Duration::from_millis(500));
            let start = std::time::Instant::now();
            job.terminate();
            let status = child.wait().expect("the child ends");
            assert_eq!(status.code(), Some(1));
            assert!(start.elapsed() < std::time::Duration::from_secs(10));
        }
    }
}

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
fn log(msg: &str) {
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

/// Called by the frontend at start to prefill the instance and profile.
#[tauri::command]
fn launch_args(args: State<'_, LaunchArgs>) -> LaunchArgs {
    args.inner().clone()
}

/// The CLI next to this executable (same cargo target folder), or `LODFORGE_CLI`.
fn cli() -> PathBuf {
    if let Ok(p) = std::env::var("LODFORGE_CLI") {
        return PathBuf::from(p);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    exe.with_file_name("lodforge.exe")
}

/// Keeps a console child from opening a console window.
fn no_window(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

fn command() -> Command {
    let mut c = Command::new(cli());
    no_window(&mut c);
    c
}

// The commands below read files or run processes, so they are `async` commands: Tauri runs
// plain ones on the main thread, where they would freeze the window meanwhile.

#[tauri::command(async)]
fn list_profiles(instance: String) -> Result<Vec<String>, String> {
    let dir = Path::new(&instance).join("profiles");
    let mut out: Vec<String> = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?.filter_map(|e| e.ok()).filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    out.sort();
    Ok(out)
}

#[tauri::command(async)]
fn mo2_running() -> bool {
    no_window(Command::new("tasklist").args(["/FI", "IMAGENAME eq ModOrganizer.exe", "/NH"])).output().map(|o| String::from_utf8_lossy(&o.stdout).contains("ModOrganizer.exe")).unwrap_or(false)
}

/// Scans the profile (`lodforge info --json`); the scan takes seconds, so it runs on a blocking
/// thread.
#[tauri::command]
async fn profile_info(instance: String, profile: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move || scan_profile(&instance, &profile)).await.map_err(|e| e.to_string())?
}

fn scan_profile(instance: &str, profile: &str) -> Result<serde_json::Value, String> {
    let out = command().args(["info", "--json", "--instance", instance, "--profile", profile]).output().map_err(|e| format!("running {}: {e}", cli().display()))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().rev().find(|l| l.trim_start().starts_with('{')).ok_or("no JSON from lodforge info")?;
    serde_json::from_str(line).map_err(|e| e.to_string())
}

/// The flags `lodforge build --help` lists, read once: `start_build` refuses anything else.
fn build_flags() -> Result<&'static std::collections::HashSet<String>, String> {
    static FLAGS: std::sync::OnceLock<std::collections::HashSet<String>> = std::sync::OnceLock::new();
    if let Some(f) = FLAGS.get() {
        return Ok(f);
    }
    let out = command().args(["build", "--help"]).output().map_err(|e| format!("running {}: {e}", cli().display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut set = std::collections::HashSet::new();
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')) {
        if word.len() > 2 && word.starts_with("--") {
            set.insert(word.to_string());
        }
    }
    if set.is_empty() {
        return Err("lodforge build --help listed no flags".into());
    }
    Ok(FLAGS.get_or_init(|| set))
}

/// Checks a `build` command line from the frontend: `build` first, every `--flag` one the CLI
/// knows, DynDOLOD style only.
fn check_build_args(args: &[String], known: &std::collections::HashSet<String>) -> Result<(), String> {
    if args.first().map(String::as_str) != Some("build") {
        return Err("the command must start with `build`".into());
    }
    for (i, a) in args.iter().enumerate().skip(1) {
        if a.starts_with("--") {
            let flag = a.split_once('=').map_or(a.as_str(), |(f, _)| f);
            if !known.contains(flag) {
                return Err(format!("unknown build option {flag}"));
            }
            if flag == "--mode" && args.get(i + 1).map(String::as_str) != Some("dyndolod") {
                return Err("the UI builds DynDOLOD style only (--mode dyndolod)".into());
            }
        }
    }
    Ok(())
}

/// The value of `--flag value` or `--flag=value` in a command line.
fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter().enumerate().find_map(|(i, a)| match a.strip_prefix(flag) {
        Some("") => args.get(i + 1).map(String::as_str),
        Some(rest) => rest.strip_prefix('='),
        None => None,
    })
}

/// The work folder `lodforge build` makes for itself and removes at its end, as
/// `scratch_parent` in apps/cli/src/build.rs places it: `.lodforge-work-<pid>` in the MO2
/// instance when the output is a mod (`--mo2-mod`), else next to the `--out` folder. `None`
/// when the command line names a work folder (the CLI keeps that one) or no output.
fn auto_work_dir(args: &[String], pid: u32) -> Option<PathBuf> {
    if arg_value(args, "--work-dir").is_some() {
        return None;
    }
    let parent = match (arg_value(args, "--mo2-mod"), arg_value(args, "--instance"), arg_value(args, "--out")) {
        (Some(_), Some(instance), _) => PathBuf::from(instance),
        (None, _, Some(out)) => {
            let out = Path::new(out);
            out.parent().unwrap_or(out).to_path_buf()
        }
        _ => return None,
    };
    Some(parent.join(format!(".lodforge-work-{pid}")))
}

/// Removes the work folder of a killed build; its files can stay locked for a moment after the
/// processes are gone.
fn remove_work_dir(dir: &Path) {
    for _ in 0..10 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return log(&format!("removed {}", dir.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    log(&format!("could not remove {}", dir.display()));
}

/// Sends every line of a child's output stream to the window, until the stream ends. Bytes
/// that are not UTF-8 are replaced, so one odd line cannot stop the reading (and with it the
/// child, once its pipe is full).
fn forward_lines(stream: impl Read, window: &Window, event: &str) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                let _ = window.emit(event, text.trim_end_matches(['\r', '\n']));
            }
        }
    }
}

/// Waits for the child's exit without holding its lock (a cancel needs it); `limit` bounds
/// the wait.
fn wait_exit(child: &Mutex<Child>, limit: Option<Duration>) -> Option<i32> {
    let start = Instant::now();
    loop {
        match child.lock().unwrap().try_wait() {
            Ok(Some(status)) => return Some(status.code().unwrap_or(-1)),
            Ok(None) => {}
            Err(_) => return Some(-1),
        }
        if limit.is_some_and(|l| start.elapsed() >= l) {
            return None;
        }
        std::thread::sleep(EXIT_POLL);
    }
}

/// What `build-exit` carries.
#[derive(Clone, Serialize)]
struct BuildExit {
    /// The process exit code (-1 when it has none).
    code: i32,
    /// The build was cancelled from the UI.
    cancelled: bool,
}

/// Runs `lodforge <args>` (a `build --json ...` command line from the frontend's option catalog)
/// and forwards its output lines as `build-line` / `build-error` events. The build's end is one
/// `build-exit` event, sent after both streams were read to their end, so no line of a finished
/// build arrives after it.
#[tauri::command(async)]
fn start_build(window: Window, running: State<'_, Running>, args: Vec<String>) -> Result<(), String> {
    let mut guard = running.0.lock().unwrap();
    if guard.is_some() {
        return Err("a build is already running".into());
    }
    check_build_args(&args, build_flags()?)?;
    log(&format!("build {args:?}"));
    let mut c = command();
    c.args(&args);
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("running {}: {e}", cli().display()))?;
    #[cfg(windows)]
    let job = job::Job::holding(&child);
    #[cfg(windows)]
    if job.is_none() {
        log("no job object for the build; a cancel will end the CLI process alone");
    }
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let work_dir = auto_work_dir(&args, child.id());
    let child = Arc::new(Mutex::new(child));
    *guard = Some(Build {
        child: child.clone(),
        #[cfg(windows)]
        job,
        work_dir,
        cancelled: false,
    });
    drop(guard);
    let w = window.clone();
    let out_reader = std::thread::spawn(move || forward_lines(stdout, &w, EVENT_BUILD_LINE));
    let w = window.clone();
    let err_reader = std::thread::spawn(move || forward_lines(stderr, &w, EVENT_BUILD_ERROR));
    std::thread::spawn(move || {
        let _ = out_reader.join();
        let _ = err_reader.join();
        let code = wait_exit(&child, None).unwrap_or(-1);
        let build = window.state::<Running>().0.lock().unwrap().take();
        let cancelled = build.as_ref().is_some_and(|b| b.cancelled);
        if let Some(dir) = build.as_ref().filter(|b| b.cancelled).and_then(|b| b.work_dir.as_deref()) {
            remove_work_dir(dir);
        }
        // Closes the job only now, after the work folder is gone.
        drop(build);
        log(&format!("build exit {code}{}", if cancelled { " (cancelled)" } else { "" }));
        let _ = window.emit(EVENT_BUILD_EXIT, BuildExit { code, cancelled });
    });
    Ok(())
}

const OVERLAY_MOD: &str = "LODForge Config";

/// DynDOLOD's `Edit Scripts\DynDOLOD` folder in the instance.
fn dyndolod_dir(instance: &Path) -> PathBuf {
    instance.join(r"tools\DynDOLOD\Edit Scripts\DynDOLOD")
}

/// The overlay folder the CLI reads first (lodforge_dyndolod::overlay).
fn overlay_dir(instance: &Path) -> PathBuf {
    instance.join("mods").join(OVERLAY_MOD).join("DynDOLOD")
}

/// Format id for the frontend's table editors (configFormats.ts), from the file name.
fn config_format(name: &str) -> &'static str {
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
fn check_config_name(name: &str) -> Result<(), String> {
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
fn config_used(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("rules\\")
        || n == "dyndolod_sse.ini"
        || ["mod_world_ignore", "childworldfull", "childworld_", "childworldmatches", "mesh_crc32", "xesplod", "misnamed", "flat_normals"].iter().any(|k| n.contains(&format!("dyndolod_sse_{k}")))
}

#[derive(Serialize)]
struct ConfigFile {
    name: String,
    format: &'static str,
    source: &'static str,
    size: u64,
    used: bool,
}

/// Every config file LODForge reads: DynDOLOD's `Configs\*.txt|ini`, `Rules\*.ini` and
/// DynDOLOD_SSE.ini, merged with the overlay's copies (case-insensitive names).
#[tauri::command(async)]
fn config_files(instance: String) -> Result<Vec<ConfigFile>, String> {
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
fn resolve_config(instance: &Path, name: &str) -> Option<PathBuf> {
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
#[tauri::command(async)]
fn read_config(instance: String, name: String) -> Result<String, String> {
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
#[tauri::command(async)]
fn write_config(instance: String, name: String, text: String) -> Result<(), String> {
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
#[tauri::command(async)]
fn reset_config(instance: String, name: String) -> Result<(), String> {
    check_config_name(&name)?;
    let instance = PathBuf::from(instance);
    let p = overlay_dir(&instance).join(name.replace('/', "\\"));
    if p.is_file() {
        std::fs::remove_file(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    Ok(())
}

/// A report the build wrote into its output (`LODForge_TreeReport_<World>.csv`).
#[tauri::command(async)]
fn read_report(instance: String, out: Option<String>, mo2_mod: Option<String>, name: String) -> Result<String, String> {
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

/// The Done screen's "Inspect LODs": opens the viewer (`lodforge view`) on the build's output.
#[derive(Deserialize)]
struct ViewerRequest {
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
#[tauri::command(async)]
fn open_viewer(window: Window, req: ViewerRequest) -> Result<(), String> {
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
                let _ = window.emit(EVENT_VIEWER_ERROR, message);
            }
            Err(e) => log(&format!("waiting for the viewer: {e}")),
        }
    });
    Ok(())
}

/// Kills the build (with the processes it started). The reader threads then reach the end of
/// its output and `build-exit` follows, marked cancelled, once its work folder is removed.
#[tauri::command]
fn cancel_build(running: State<'_, Running>) {
    if let Some(b) = running.0.lock().unwrap().as_mut() {
        b.cancelled = true;
        b.kill();
    }
}

/// The UI is closing: a build still running is killed and its work folder removed, since
/// nothing would read its output or show its result.
fn stop_build_on_exit(running: &Running) {
    let Some(b) = running.0.lock().unwrap().take() else { return };
    log("closing with a build running: killing it");
    b.kill();
    if wait_exit(&b.child, Some(EXIT_KILL_WAIT)).is_some() {
        if let Some(dir) = &b.work_dir {
            remove_work_dir(dir);
        }
    }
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
    tauri::Builder::default()
        .manage(Running::default())
        .manage(args)
        .invoke_handler(tauri::generate_handler![launch_args, list_profiles, mo2_running, profile_info, start_build, cancel_build, open_viewer, config_files, read_config, write_config, reset_config, read_report])
        .build(tauri::generate_context!())
        .expect("error while running LODForge UI")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                stop_build_on_exit(&app.state::<Running>());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{arg_value, auto_work_dir, check_build_args, check_config_name, config_format, LaunchArgs};
    use std::path::Path;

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

    #[test]
    fn build_args_and_config_names() {
        let known: std::collections::HashSet<String> = ["--json", "--mode", "--instance"].iter().map(|s| s.to_string()).collect();
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(check_build_args(&a(&["build", "--json", "--mode", "dyndolod", "--instance", "D:/x"]), &known).is_ok());
        assert!(check_build_args(&a(&["info", "--json"]), &known).is_err());
        assert!(check_build_args(&a(&["build", "--evil"]), &known).is_err());
        assert!(check_build_args(&a(&["build", "--mode", "xlodgen"]), &known).is_err());
        assert!(check_config_name(r"Configs\DynDOLOD_SSE_mod_world_ignore.txt").is_ok());
        assert!(check_config_name("DynDOLOD_SSE.ini").is_ok());
        assert!(check_config_name(r"Configs\..\..\x.txt").is_err());
        assert!(check_config_name(r"C:\x.ini").is_err());
        assert_eq!(config_format(r"Rules\DynDOLOD_SSE_High.ini"), "rules");
        assert_eq!(config_format(r"Configs\DynDOLOD_SSE_xesplod.txt"), "plugin_formid");
        assert!(super::config_used(r"Configs\DynDOLOD_SSE_childworld_MarkarthWorld.ini"));
        assert!(super::config_used(r"Configs\DynDOLOD_SSE_ChildworldMatches.txt"));
        assert!(!super::config_used(r"Configs\DynDOLOD_SSE_TexGen_copy_skyrimesm.txt"));
    }

    #[test]
    fn work_folder_of_a_build() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let folder = a(&["build", "--json", "--instance", "D:/inst", "--out", "D:/LOD/Data"]);
        assert_eq!(arg_value(&folder, "--out"), Some("D:/LOD/Data"));
        assert_eq!(auto_work_dir(&folder, 42).as_deref(), Some(Path::new("D:/LOD").join(".lodforge-work-42").as_path()));
        let mo2 = a(&["build", "--instance=D:/inst", "--mo2-mod", "LODForge Output", "--enable"]);
        assert_eq!(arg_value(&mo2, "--instance"), Some("D:/inst"));
        assert_eq!(auto_work_dir(&mo2, 7).as_deref(), Some(Path::new("D:/inst").join(".lodforge-work-7").as_path()));
        // A work folder the command line names is the CLI's to keep; no output, no folder.
        assert_eq!(auto_work_dir(&a(&["build", "--out", "x", "--work-dir", "w"]), 1), None);
        assert_eq!(auto_work_dir(&a(&["build", "--json"]), 1), None);
        // `--output-x` is another flag.
        assert_eq!(arg_value(&a(&["build", "--outdoor", "y"]), "--out"), None);
    }
}
