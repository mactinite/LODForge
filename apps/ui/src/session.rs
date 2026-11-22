// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! A build of the CLI as the UI runs it. [`BuildSession`] owns the process, the job object that
//! holds its process tree, the threads that read its output and the one event that ends it;
//! [`Builds`] is the single slot a session runs in (one build at a time), with the start, cancel
//! and shutdown the commands call.
//!
//! A session reports through an [`Emit`] function, so it knows nothing of the window: the line
//! events as they are read, then exactly one [`BuildEvent::Exit`] after both output streams
//! reached their end and the process has exited.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::cli::{cli, command};
use crate::log;

/// How often the build's exit is looked for once its output has ended.
const EXIT_POLL: Duration = Duration::from_millis(50);
/// How long closing the UI waits for a killed build to go before it removes its work folder.
const EXIT_KILL_WAIT: Duration = Duration::from_secs(3);

/// The flags `lodforge build --help` lists, read once: `start_build` refuses anything else.
pub(crate) fn build_flags() -> Result<&'static std::collections::HashSet<String>, String> {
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
pub(crate) fn check_build_args(args: &[String], known: &std::collections::HashSet<String>) -> Result<(), String> {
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
pub(crate) fn arg_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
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
pub(crate) fn auto_work_dir(args: &[String], pid: u32) -> Option<PathBuf> {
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
pub(crate) fn remove_work_dir(dir: &Path) {
    for _ in 0..10 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return log(&format!("removed {}", dir.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    }
    log(&format!("could not remove {}", dir.display()));
}

/// Hands every line of a child's output stream to `line_out`, until the stream ends. Bytes
/// that are not UTF-8 are replaced, so one odd line cannot stop the reading (and with it the
/// child, once its pipe is full).
pub(crate) fn forward_lines(stream: impl Read, line_out: impl Fn(String)) {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                let text = String::from_utf8_lossy(&line);
                line_out(text.trim_end_matches(['\r', '\n']).to_string());
            }
        }
    }
}

/// Waits for the child's exit without holding its lock (a cancel needs it); `limit` bounds
/// the wait.
pub(crate) fn wait_exit(child: &Mutex<Child>, limit: Option<Duration>) -> Option<i32> {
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
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct BuildExit {
    /// The process exit code (-1 when it has none).
    code: i32,
    /// The build was cancelled from the UI.
    cancelled: bool,
}

/// What a build tells its listener.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum BuildEvent {
    /// One line of standard output (JSON stage events among them).
    Line(String),
    /// One line of the error stream.
    ErrorLine(String),
    /// The end: sent once, after the last line.
    Exit(BuildExit),
}

/// Where a session's events go.
pub(crate) type Emit = Arc<dyn Fn(BuildEvent) + Send + Sync>;

/// The command line of a build the frontend asked for, checked against the CLI's own flags
/// (this runs `lodforge build --help` the first time): the command to spawn and its arguments.
pub(crate) fn build_command(args: Vec<String>) -> Result<(Command, Vec<String>), String> {
    check_build_args(&args, build_flags()?)?;
    log(&format!("build {args:?}"));
    let mut c = command();
    c.args(&args);
    Ok((c, args))
}

/// One running build.
pub(crate) struct BuildSession {
    child: Mutex<Child>,
    /// Holds the build and every process it started; closing it (also when this process ends,
    /// however it ends) kills them.
    #[cfg(windows)]
    job: Option<crate::job::Job>,
    /// The CLI's automatic work folder (`.lodforge-work-<pid>`), which a killed build cannot
    /// remove itself. `None` when the command line names its own.
    work_dir: Option<PathBuf>,
    cancelled: AtomicBool,
    /// The threads reading the two output streams, until [`BuildSession::supervise`] joins them.
    readers: Mutex<Vec<JoinHandle<()>>>,
    emit: Emit,
}

impl BuildSession {
    /// Starts `command` (a `lodforge build` with `args`) with its output read line by line into
    /// `emit`. The exit is reported once [`BuildSession::supervise`] is called.
    pub(crate) fn spawn(mut command: Command, args: &[String], emit: Emit) -> Result<Arc<BuildSession>, String> {
        let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("running {}: {e}", Path::new(command.get_program()).display()))?;
        #[cfg(windows)]
        let job = crate::job::Job::holding(&child);
        #[cfg(windows)]
        if job.is_none() {
            log("no job object for the build; a cancel will end the CLI process alone");
        }
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let work_dir = auto_work_dir(args, child.id());
        let (out, err) = (emit.clone(), emit.clone());
        let readers = vec![
            std::thread::spawn(move || forward_lines(stdout, |line| out(BuildEvent::Line(line)))),
            std::thread::spawn(move || forward_lines(stderr, |line| err(BuildEvent::ErrorLine(line)))),
        ];
        Ok(Arc::new(BuildSession {
            child: Mutex::new(child),
            #[cfg(windows)]
            job,
            work_dir,
            cancelled: AtomicBool::new(false),
            readers: Mutex::new(readers),
            emit,
        }))
    }

    /// Kills the build with the processes it started.
    fn kill(&self) {
        #[cfg(windows)]
        if let Some(j) = &self.job {
            j.terminate();
        }
        let _ = self.child.lock().unwrap().kill();
    }

    /// Kills the build; its exit is then reported as cancelled, after its work folder is gone.
    pub(crate) fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.kill();
    }

    /// Waits (on a thread of its own) for the output to end and the process to exit, then calls
    /// `on_exit`, removes the work folder of a cancelled build and emits [`BuildEvent::Exit`].
    pub(crate) fn supervise(self: &Arc<Self>, on_exit: impl FnOnce() + Send + 'static) {
        let session = self.clone();
        std::thread::spawn(move || {
            for reader in std::mem::take(&mut *session.readers.lock().unwrap()) {
                let _ = reader.join();
            }
            let code = wait_exit(&session.child, None).unwrap_or(-1);
            on_exit();
            let cancelled = session.cancelled.load(Ordering::SeqCst);
            if let Some(dir) = session.work_dir.as_deref().filter(|_| cancelled) {
                remove_work_dir(dir);
            }
            log(&format!("build exit {code}{}", if cancelled { " (cancelled)" } else { "" }));
            (session.emit)(BuildEvent::Exit(BuildExit { code, cancelled }));
        });
    }

    /// The UI is closing: kills the build and removes its work folder, since nothing would read
    /// its output or show its result.
    fn stop(&self) {
        self.kill();
        if wait_exit(&self.child, Some(EXIT_KILL_WAIT)).is_some() {
            if let Some(dir) = &self.work_dir {
                remove_work_dir(dir);
            }
        }
    }
}

/// What the one build slot holds.
#[derive(Default)]
enum Slot {
    #[default]
    Idle,
    /// A build is being started (its command line checked, its process spawned); `cancelled`:
    /// a cancel arrived meanwhile.
    Starting { cancelled: bool },
    Running(Arc<BuildSession>),
}

/// The UI's builds: one at a time.
#[derive(Default)]
pub(crate) struct Builds(Mutex<Slot>);

impl Builds {
    /// Starts a build. `launch` makes the command and its arguments (and may take a while or
    /// fail); the slot is reserved first and not locked while `launch` and the spawn run, so a
    /// cancel in that time is noted at once and carried out as soon as the process exists.
    pub(crate) fn start(self: &Arc<Self>, launch: impl FnOnce() -> Result<(Command, Vec<String>), String>, emit: Emit) -> Result<(), String> {
        {
            let mut slot = self.0.lock().unwrap();
            if !matches!(*slot, Slot::Idle) {
                return Err("a build is already running".into());
            }
            *slot = Slot::Starting { cancelled: false };
        }
        let session = match launch().and_then(|(command, args)| BuildSession::spawn(command, &args, emit)) {
            Ok(session) => session,
            Err(e) => {
                *self.0.lock().unwrap() = Slot::Idle;
                return Err(e);
            }
        };
        let before = std::mem::replace(&mut *self.0.lock().unwrap(), Slot::Running(session.clone()));
        if matches!(before, Slot::Starting { cancelled: true }) {
            session.cancel();
        }
        // Only now can the exit be reported: it frees the slot this session is in.
        let builds = self.clone();
        session.supervise(move || *builds.0.lock().unwrap() = Slot::Idle);
        Ok(())
    }

    /// Cancels the build that is running or being started (nothing otherwise).
    pub(crate) fn cancel(&self) {
        match &mut *self.0.lock().unwrap() {
            Slot::Idle => {}
            Slot::Starting { cancelled } => *cancelled = true,
            Slot::Running(session) => session.cancel(),
        }
    }

    /// The UI is closing: a build still running is killed and its work folder removed.
    pub(crate) fn stop_on_exit(&self) {
        let slot = std::mem::take(&mut *self.0.lock().unwrap());
        if let Slot::Running(session) = slot {
            log("closing with a build running: killing it");
            session.stop();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_args() {
        let known: std::collections::HashSet<String> = ["--json", "--mode", "--instance"].iter().map(|s| s.to_string()).collect();
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(check_build_args(&a(&["build", "--json", "--mode", "dyndolod", "--instance", "D:/x"]), &known).is_ok());
        assert!(check_build_args(&a(&["info", "--json"]), &known).is_err());
        assert!(check_build_args(&a(&["build", "--evil"]), &known).is_err());
        assert!(check_build_args(&a(&["build", "--mode", "xlodgen"]), &known).is_err());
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

    /// Sessions over real processes (`cmd`), with the events collected in order.
    #[cfg(windows)]
    mod sessions {
        use super::super::*;
        use std::sync::mpsc::{Receiver, channel};

        /// An `Emit` that records every event and signals the exit.
        fn recorder() -> (Emit, Arc<Mutex<Vec<BuildEvent>>>, Receiver<()>) {
            let events = Arc::new(Mutex::new(Vec::new()));
            let (tx, rx) = channel();
            let (log, tx) = (events.clone(), Mutex::new(tx));
            let emit: Emit = Arc::new(move |e| {
                let exit = matches!(e, BuildEvent::Exit(_));
                log.lock().unwrap().push(e);
                if exit {
                    let _ = tx.lock().unwrap().send(());
                }
            });
            (emit, events, rx)
        }

        fn cmd(script: &str) -> Result<(Command, Vec<String>), String> {
            let mut c = Command::new("cmd");
            c.args(["/C", script]);
            Ok((c, Vec::new()))
        }

        const LIMIT: Duration = Duration::from_secs(20);

        fn idle(builds: &Builds) -> bool {
            matches!(*builds.0.lock().unwrap(), Slot::Idle)
        }

        /// Every line arrives before the one exit event, which carries the exit code; the slot
        /// is free again by then.
        #[test]
        fn lines_then_one_exit() {
            let builds = Arc::new(Builds::default());
            let (emit, events, done) = recorder();
            builds.start(|| cmd("echo one& echo two 1>&2& echo three& exit 3"), emit).unwrap();
            done.recv_timeout(LIMIT).expect("the exit event");
            assert!(idle(&builds));
            // Nothing follows the exit.
            std::thread::sleep(Duration::from_millis(200));
            let events = events.lock().unwrap().clone();
            assert_eq!(events.last(), Some(&BuildEvent::Exit(BuildExit { code: 3, cancelled: false })));
            assert_eq!(events.iter().filter(|e| matches!(e, BuildEvent::Exit(_))).count(), 1);
            let out: Vec<&BuildEvent> = events.iter().filter(|e| matches!(e, BuildEvent::Line(_))).collect();
            assert_eq!(out, [&BuildEvent::Line("one".into()), &BuildEvent::Line("three".into())]);
            assert!(events.contains(&BuildEvent::ErrorLine("two ".into())) || events.contains(&BuildEvent::ErrorLine("two".into())), "{events:?}");
        }

        /// One build at a time; a cancel kills the process tree and the exit says so.
        #[test]
        fn cancel_ends_the_build() {
            let builds = Arc::new(Builds::default());
            let (emit, events, done) = recorder();
            builds.start(|| cmd("ping -n 60 127.0.0.1"), emit.clone()).unwrap();
            assert_eq!(builds.start(|| cmd("echo no"), emit).unwrap_err(), "a build is already running");
            std::thread::sleep(Duration::from_millis(500));
            let start = Instant::now();
            builds.cancel();
            done.recv_timeout(LIMIT).expect("the exit event");
            assert!(start.elapsed() < Duration::from_secs(10));
            assert!(idle(&builds));
            let events = events.lock().unwrap();
            assert!(matches!(events.last(), Some(BuildEvent::Exit(BuildExit { cancelled: true, .. }))), "{:?}", events.last());
        }

        /// A cancel while the build is still being started returns at once (the slot is not
        /// locked meanwhile) and ends the build as soon as its process exists.
        #[test]
        fn cancel_while_starting() {
            let builds = Arc::new(Builds::default());
            let (emit, events, done) = recorder();
            let (in_launch, launch_reached) = channel();
            let (release, released) = channel::<()>();
            let starter = {
                let builds = builds.clone();
                std::thread::spawn(move || {
                    builds.start(
                        move || {
                            in_launch.send(()).unwrap();
                            released.recv().unwrap();
                            cmd("ping -n 60 127.0.0.1")
                        },
                        emit,
                    )
                })
            };
            launch_reached.recv_timeout(LIMIT).expect("the launch began");
            let start = Instant::now();
            builds.cancel();
            assert!(start.elapsed() < Duration::from_secs(1), "the cancel waited for the start");
            release.send(()).unwrap();
            assert!(starter.join().unwrap().is_ok());
            done.recv_timeout(LIMIT).expect("the exit event");
            assert!(matches!(events.lock().unwrap().last(), Some(BuildEvent::Exit(BuildExit { cancelled: true, .. }))));
            assert!(idle(&builds));
        }

        /// A build that does not start frees the slot and reports why.
        #[test]
        fn failed_start_frees_the_slot() {
            let builds = Arc::new(Builds::default());
            let (emit, events, done) = recorder();
            assert_eq!(builds.start(|| Err("unknown build option --evil".into()), emit.clone()).unwrap_err(), "unknown build option --evil");
            assert!(idle(&builds));
            let missing = builds.start(|| Ok((Command::new("lodforge-no-such-program"), Vec::new())), emit.clone()).unwrap_err();
            assert!(missing.starts_with("running lodforge-no-such-program: "), "{missing}");
            assert!(idle(&builds) && events.lock().unwrap().is_empty());
            builds.start(|| cmd("exit 0"), emit).unwrap();
            done.recv_timeout(LIMIT).expect("the exit event");
            assert_eq!(events.lock().unwrap().last(), Some(&BuildEvent::Exit(BuildExit { code: 0, cancelled: false })));
        }
    }
}
