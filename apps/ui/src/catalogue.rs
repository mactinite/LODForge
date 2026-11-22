// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! What the CLI next to this UI says a build takes: the catalogue `lodforge build --describe`
//! prints (every option with its kind and default, and the stage ids of the `--json` events;
//! the shape is documented on `build::describe` in apps/cli/src/build.rs). A build's command
//! line is checked against it, and the frontend checks its option table against it.
//!
//! A `lodforge.exe` from before `--describe` is still driven: the flags are then read from
//! `lodforge build --help`, as the UI did before, and the frontend gets no catalogue.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::cli::{cli, command};
use crate::log;

/// One option of `lodforge build`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct CatalogueOption {
    /// The long flag, with its dashes (`--preset`).
    pub(crate) flag: String,
    /// `flag` (takes no value), `enum` (one of `values`), `path`, `integer`, `number` or `string`.
    pub(crate) kind: String,
    /// The option takes several values (comma separated, or given more than once).
    #[serde(default)]
    pub(crate) list: bool,
    #[serde(default)]
    pub(crate) required: bool,
    /// A `lodforge` option that every command takes; it may follow `build`.
    #[serde(default)]
    pub(crate) global: bool,
    /// The default as it would be typed (lists comma separated); `None` without one.
    #[serde(default)]
    pub(crate) default: Option<String>,
    /// The values an `enum` option takes.
    #[serde(default)]
    pub(crate) values: Vec<String>,
    #[serde(default)]
    pub(crate) help: String,
}

/// What `lodforge build --describe` prints.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Catalogue {
    pub(crate) command: String,
    /// The CLI's version.
    #[serde(default)]
    pub(crate) version: String,
    /// Every option `build` takes, in the order of `build --help`.
    pub(crate) options: Vec<CatalogueOption>,
    /// Every stage id a `--json` event can name.
    #[serde(default)]
    pub(crate) stages: Vec<String>,
}

impl Catalogue {
    /// Reads the output of `lodforge build --describe`: the JSON document is its one line that
    /// starts with `{` (other lines, should the CLI print any, are passed over).
    pub(crate) fn parse(output: &str) -> Result<Catalogue, String> {
        let line = output.lines().map(str::trim).rev().find(|l| l.starts_with('{')).ok_or("no JSON in the output")?;
        let c: Catalogue = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if c.command != "build" {
            return Err(format!("the catalogue is of `{}`, not of `build`", c.command));
        }
        if c.options.is_empty() || c.options.iter().any(|o| !o.flag.starts_with("--") || o.flag.len() < 3) {
            return Err("the catalogue lists no options, or one without a long flag".into());
        }
        Ok(c)
    }
}

/// The build options of the CLI in use, from the best source it offers.
#[derive(Debug, PartialEq)]
pub(crate) enum Known {
    Catalogue(Catalogue),
    /// From a CLI without `--describe`: the long flags `lodforge build --help` names.
    HelpFlags(HashSet<String>),
}

impl Known {
    /// The long flags a build's command line may hold.
    pub(crate) fn flags(&self) -> HashSet<String> {
        match self {
            Known::Catalogue(c) => c.options.iter().map(|o| o.flag.clone()).collect(),
            Known::HelpFlags(f) => f.clone(),
        }
    }

    pub(crate) fn catalogue(&self) -> Option<&Catalogue> {
        match self {
            Known::Catalogue(c) => Some(c),
            Known::HelpFlags(_) => None,
        }
    }
}

/// The words of `--help` text that are long flags.
pub(crate) fn help_flags(text: &str) -> HashSet<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).filter(|w| w.len() > 2 && w.starts_with("--")).map(str::to_string).collect()
}

/// Asks the CLI through `run` (`lodforge build <argument>`: its exit code and standard output):
/// `build --describe`, or `build --help` when that gives no catalogue (an older lodforge.exe
/// answers `--describe` with a usage error).
fn ask(run: impl Fn(&str) -> Result<(i32, String), String>) -> Result<Known, String> {
    let (code, output) = run("--describe")?;
    let why = match (code == 0).then(|| Catalogue::parse(&output)) {
        Some(Ok(c)) => {
            log(&format!("lodforge {} describes {} build options and {} stages", c.version, c.options.len(), c.stages.len()));
            return Ok(Known::Catalogue(c));
        }
        Some(Err(e)) => e,
        None => format!("exit code {code}"),
    };
    log(&format!("`lodforge build --describe` gave no catalogue ({why}); this is an older lodforge.exe, its flags are read from `build --help` and the option table is not checked against it"));
    let flags = help_flags(&run("--help")?.1);
    if flags.is_empty() {
        return Err("lodforge build --help listed no flags".into());
    }
    Ok(Known::HelpFlags(flags))
}

/// `lodforge build <argument>` of the CLI in use.
fn run_cli(argument: &str) -> Result<(i32, String), String> {
    let out = command().args(["build", argument]).output().map_err(|e| format!("running {}: {e}", cli().display()))?;
    Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned()))
}

/// When the file was last written (`None`: not readable).
fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The answer of the CLI at a path, as of its modification time.
type Cached = (PathBuf, Option<SystemTime>, Arc<Known>);

/// The build options of the CLI in use. The CLI is asked once per executable (its path and
/// modification time): a lodforge.exe replaced while the UI runs is asked again. Callers that
/// arrive while it is being asked wait for that one answer; a failure is not remembered.
pub(crate) fn known() -> Result<Arc<Known>, String> {
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    let path = cli();
    let stamp = modified(&path);
    let mut cache = CACHE.lock().unwrap();
    if let Some((p, s, known)) = &*cache {
        if *p == path && *s == stamp {
            return Ok(known.clone());
        }
    }
    let known = Arc::new(ask(run_cli)?);
    *cache = Some((path, stamp, known.clone()));
    Ok(known)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESCRIBED: &str = r#"{"command":"build","version":"0.5.0","options":[{"flag":"--instance","kind":"path","list":false,"required":true,"global":false,"default":null,"values":[],"help":"MO2 instance"},{"flag":"--preset","kind":"string","list":false,"required":false,"global":false,"default":"Medium","values":[],"help":"Rule preset"},{"flag":"--tree-lod","kind":"enum","list":false,"required":false,"global":false,"default":"classic","values":["classic","ultra"],"help":"Tree LOD"},{"flag":"--exclude-mod","kind":"string","list":true,"required":false,"global":false,"default":null,"values":[],"help":""},{"flag":"--no-terrain","kind":"flag","list":false,"required":false,"global":false,"default":null,"values":[],"help":""},{"flag":"--bc7","kind":"enum","list":false,"required":false,"global":true,"default":"high","values":["fast","high","best"],"help":""}],"stages":["texgen","terrain-meshes","occlusion"]}"#;

    #[test]
    fn parses_the_described_build() {
        let c = Catalogue::parse(DESCRIBED).unwrap();
        assert_eq!((c.command.as_str(), c.version.as_str()), ("build", "0.5.0"));
        assert_eq!(c.options.len(), 6);
        let preset = &c.options[1];
        assert_eq!((preset.flag.as_str(), preset.kind.as_str(), preset.default.as_deref()), ("--preset", "string", Some("Medium")));
        assert!(c.options[0].required && c.options[0].default.is_none());
        assert_eq!(c.options[2].values, ["classic", "ultra"]);
        assert!(c.options[3].list && c.options[5].global);
        assert_eq!(c.stages, ["texgen", "terrain-meshes", "occlusion"]);
        // Other lines around the document are passed over.
        assert_eq!(Catalogue::parse(&format!("note: something\r\n{DESCRIBED}\r\n")).unwrap(), c);
        // What the frontend gets is what was read.
        assert_eq!(Catalogue::parse(&serde_json::to_string(&c).unwrap()).unwrap(), c);
        let flags = Known::Catalogue(c).flags();
        assert!(flags.contains("--tree-lod") && flags.contains("--bc7") && !flags.contains("--evil") && flags.len() == 6);
    }

    #[test]
    fn members_a_later_cli_adds_or_an_earlier_one_lacks() {
        // Unknown members are ignored; all but the flag and its kind may be missing.
        let c = Catalogue::parse(r#"{"command":"build","options":[{"flag":"--json","kind":"flag","since":"0.6"}],"profiles":3}"#).unwrap();
        assert_eq!(c.options[0], CatalogueOption { flag: "--json".into(), kind: "flag".into(), list: false, required: false, global: false, default: None, values: vec![], help: String::new() });
        assert!(c.stages.is_empty() && c.version.is_empty());
    }

    #[test]
    fn what_is_not_a_catalogue() {
        // An older CLI's usage error, another command's document, an empty or broken one.
        assert!(Catalogue::parse("error: unexpected argument '--describe' found\n\nUsage: lodforge build [OPTIONS]").is_err());
        assert!(Catalogue::parse(r#"{"command":"info","options":[{"flag":"--json","kind":"flag"}]}"#).is_err());
        assert!(Catalogue::parse(r#"{"command":"build","options":[]}"#).is_err());
        assert!(Catalogue::parse(r#"{"command":"build","options":[{"flag":"json","kind":"flag"}]}"#).is_err());
        assert!(Catalogue::parse(r#"{"command":"build","options":[{"flag":"--json""#).is_err());
        assert!(Catalogue::parse("").is_err());
    }

    /// A CLI that describes itself is believed; one that does not (an older lodforge.exe) is
    /// asked for its help text, and a build with it is still checked against its flags.
    #[test]
    fn older_cli_falls_back_to_help() {
        const HELP: &str = "Usage: lodforge build [OPTIONS]\n      --json\n      --mode <MODE>\n      --instance <INSTANCE>\n";
        let new_cli = |arg: &str| Ok(if arg == "--describe" { (0, DESCRIBED.to_string()) } else { (0, HELP.to_string()) });
        assert!(ask(new_cli).unwrap().catalogue().is_some());
        // clap's answer to an option it does not know: exit code 2, nothing on standard output.
        let old_cli = |arg: &str| Ok(if arg == "--describe" { (2, String::new()) } else { (0, HELP.to_string()) });
        let known = ask(old_cli).unwrap();
        assert!(known.catalogue().is_none());
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(crate::session::check_build_args(&a(&["build", "--json", "--mode", "dyndolod", "--instance", "D:/x"]), &known.flags()).is_ok());
        assert!(crate::session::check_build_args(&a(&["build", "--evil"]), &known.flags()).is_err());
        // Exit code 0 with something that is no catalogue counts as none, too.
        let odd_cli = |arg: &str| Ok(if arg == "--describe" { (0, "building...".to_string()) } else { (0, HELP.to_string()) });
        assert!(ask(odd_cli).unwrap().catalogue().is_none());
        // No CLI at all, or one that says nothing, is an error (and is asked again next time).
        assert!(ask(|_| Err("running lodforge.exe: not found".into())).is_err());
        assert!(ask(|_| Ok((2, String::new()))).is_err());
    }

    /// The CLI built beside these tests describes itself in a form this module reads, with the
    /// flags the UI always sends. Skipped when there is no lodforge.exe in the target folder.
    #[test]
    fn reads_the_real_cli() {
        let exe = std::env::current_exe().unwrap();
        let cli = exe.parent().and_then(Path::parent).map(|d| d.join("lodforge.exe")).filter(|p| p.is_file());
        let Some(cli) = cli else {
            eprintln!("no lodforge.exe beside the tests: reads_the_real_cli skipped");
            return;
        };
        let known = ask(|arg| {
            let out = std::process::Command::new(&cli).args(["build", arg]).output().map_err(|e| e.to_string())?;
            Ok((out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into_owned()))
        })
        .unwrap();
        let Some(c) = known.catalogue() else {
            eprintln!("{} does not describe itself (built before --describe): skipped", cli.display());
            return;
        };
        let flags = known.flags();
        for flag in ["--json", "--instance", "--profile", "--mode", "--worlds", "--seasons", "--mo2-mod", "--out", "--enable", "--preset", "--bc7", "--atlas-full-max-tile"] {
            assert!(flags.contains(flag), "{flag} is not in the catalogue");
        }
        assert!(c.stages.iter().any(|s| s == "occlusion") && c.options.iter().all(|o| ["flag", "enum", "path", "integer", "number", "string"].contains(&o.kind.as_str())));
    }

    #[test]
    fn flags_of_help_text() {
        let flags = help_flags("Usage: lodforge build [OPTIONS] --instance <INSTANCE>\n\n      --no-terrain\n          Skip terrain LOD\n      --tree-lod <TREE_LOD>  [default: classic] -- see --help\n  -h, --help");
        let mut sorted: Vec<&str> = flags.iter().map(String::as_str).collect();
        sorted.sort_unstable();
        assert_eq!(sorted, ["--help", "--instance", "--no-terrain", "--tree-lod"]);
        assert!(Known::HelpFlags(flags).catalogue().is_none());
    }
}
