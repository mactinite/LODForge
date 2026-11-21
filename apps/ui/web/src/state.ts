import { useCallback, useEffect, useRef, useState } from "react";

import { BuildEvent, BuildExit, COMMANDS, EVENTS, invoke, listen } from "./backend";
import { Values, toArgs } from "./options";
import { LogLine, classify } from "./stages";

/** A value kept in localStorage under `lodforge.<key>` (ignored when storage is unavailable). */
export function useStored<T>(key: string, initial: T): [T, (v: T | ((p: T) => T)) => void] {
  const [value, setValue] = useState<T>(() => {
    try {
      const s = localStorage.getItem("lodforge." + key);
      return s === null ? initial : (JSON.parse(s) as T);
    } catch {
      return initial;
    }
  });
  useEffect(() => {
    try {
      localStorage.setItem("lodforge." + key, JSON.stringify(value));
    } catch {
      /* private window or blocked storage */
    }
  }, [key, value]);
  return [value, setValue];
}

export interface Output {
  dest: "mo2" | "folder";
  modName: string;
  folder: string;
  enable: boolean;
}

/** Whether the output names somewhere to build into (both views' Start buttons ask this). */
export function outputReady(o: Output): boolean {
  return o.dest === "mo2" ? !!o.modName.trim() : !!o.folder.trim();
}

export interface Target {
  instance: string;
  profile: string;
  worlds: string[];
  seasons: string[];
}

export interface StageRow {
  key: string;
  world: string;
  stage: string;
  season: string;
  ms: number | null;
  state: "running" | "done" | "failed";
  /** ms since the build started, for the timeline. */
  startedAt: number;
}

export interface BuildState {
  running: boolean;
  stages: StageRow[];
  log: LogLine[];
  /** Lines that report a failed stage or a crash. */
  errors: number;
  warnings: number;
  exitCode: number | null;
  /** Failed stages as the CLI's final `done` event counts them (null: no `done` event came). */
  doneFailed: number | null;
  /** The build was cancelled here. */
  cancelled: boolean;
  startedAt: number;
  finishedAt: number | null;
}

const empty: BuildState = { running: false, stages: [], log: [], errors: 0, warnings: 0, exitCode: null, doneFailed: null, cancelled: false, startedAt: 0, finishedAt: null };

/** How often buffered output lines reach the screen (ms). */
const LOG_FLUSH_MS = 200;
/** Lines of build output kept (the oldest go first); the log view shows the last 3000. */
const LOG_KEEP = 20000;

/**
 * Whether a finished build succeeded: the process exit code and the CLI's own count of failed
 * stages decide. Lines of the error stream only say which stage row a failure belongs to.
 */
export function buildOk(s: BuildState): boolean {
  return !s.running && s.exitCode === 0 && (s.doneFailed ?? 0) === 0;
}

/** The command line a build runs (shown in the UI and sent to the backend). */
export function buildArgs(t: Target, v: Values, o: Output): string[] {
  const args = ["build", "--json", "--instance", t.instance, "--profile", t.profile, "--mode", "dyndolod"];
  if (t.worlds.length) args.push("--worlds", t.worlds.join(","));
  if (t.seasons.length) args.push("--seasons", t.seasons.join(","));
  args.push(...toArgs(v));
  if (o.dest === "mo2") {
    args.push("--mo2-mod", o.modName);
    if (o.enable) args.push("--enable");
  } else {
    args.push("--out", o.folder);
  }
  return args;
}

/** One line of build output as it arrived. */
interface Pending {
  line: string;
  stderr: boolean;
  /** ms since the build started. */
  at: number;
}

/** The build state after the buffered lines, in the order they arrived. */
function applyLines(s: BuildState, lines: Pending[]): BuildState {
  if (!lines.length) return s;
  let { errors, warnings, doneFailed } = s;
  let log = s.log.concat(lines.map((l) => classify(l.line, l.stderr)));
  const added = log.slice(log.length - lines.length);
  if (log.length > LOG_KEEP) log = log.slice(log.length - LOG_KEEP);
  const stages = [...s.stages];
  lines.forEach((l, n) => {
    const entry = added[n];
    if (entry.level === "error") errors++;
    if (entry.level === "warning") warnings++;
    if (l.stderr) {
      // A stage failure marks that stage's running row (the CLI sends no event for it).
      const f = entry.failed;
      if (f) stages.forEach((r, i) => r.state === "running" && r.stage === f.stage && (r.world === f.world || f.world === "all") && (stages[i] = { ...r, state: "failed" }));
      return;
    }
    if (!l.line.startsWith("{")) return;
    let ev: BuildEvent;
    try {
      ev = JSON.parse(l.line) as BuildEvent;
    } catch {
      return; /* not JSON */
    }
    if (ev.event === "done") {
      doneFailed = typeof ev.failed === "number" ? ev.failed : 0;
      return;
    }
    if (!ev.stage) return;
    const key = `${ev.world}|${ev.stage}|${ev.season ?? ""}`;
    const row = { key, world: ev.world ?? "", stage: ev.stage, season: ev.season ?? "" };
    if (ev.event === "begin") {
      stages.push({ ...row, ms: null, state: "running", startedAt: l.at });
    } else if (ev.event === "stage") {
      // The stage finished: its row is done, also one an error-stream line had marked failed.
      let i = -1;
      stages.forEach((r, j) => r.key === key && r.state !== "done" && (i = j));
      if (i >= 0) stages[i] = { ...stages[i], ms: ev.ms ?? 0, state: "done" };
      else stages.push({ ...row, ms: ev.ms ?? 0, state: "done", startedAt: l.at - (ev.ms ?? 0) });
    }
  });
  return { ...s, errors, warnings, doneFailed, log, stages };
}

export function useBuild() {
  const [state, setState] = useState<BuildState>(empty);
  const started = useRef(0);
  // Output lines wait here and reach the state in batches: a build prints thousands of lines,
  // and a render (and a copy of the log) per line would keep the window busy.
  const pending = useRef<Pending[]>([]);
  const latest = useRef(state);
  latest.current = state;

  useEffect(() => {
    const flush = () => {
      if (!pending.current.length) return;
      const lines = pending.current;
      pending.current = [];
      setState((s) => applyLines(s, lines));
    };
    const push = (stderr: boolean) => (p: unknown) => pending.current.push({ line: String(p), stderr, at: Date.now() - started.current });
    const timer = setInterval(flush, LOG_FLUSH_MS);
    const subs = [
      listen(EVENTS.buildLine, push(false)),
      listen(EVENTS.buildError, push(true)),
      // The backend sends this after both output streams ended, so every line is already here.
      listen(EVENTS.buildExit, (p) => {
        const exit = p as BuildExit;
        const lines = pending.current;
        pending.current = [];
        setState((prev) => {
          const s = applyLines(prev, lines);
          const now = Date.now();
          const ok = exit.code === 0 && (s.doneFailed ?? 0) === 0;
          // Rows without an end: finished with the build when it succeeded, failed otherwise.
          const stages = s.stages.map((r): StageRow => (r.state !== "running" ? r : ok ? { ...r, state: "done", ms: now - s.startedAt - r.startedAt } : { ...r, state: "failed" }));
          return { ...s, running: false, exitCode: exit.code, cancelled: exit.cancelled, finishedAt: now, stages };
        });
      }),
    ];
    return () => {
      clearInterval(timer);
      subs.forEach((u) => u.then((f) => f()));
    };
  }, []);

  const start = useCallback(async (args: string[]) => {
    const before = latest.current;
    started.current = Date.now();
    pending.current = [];
    setState({ ...empty, running: true, startedAt: started.current });
    try {
      await invoke(COMMANDS.startBuild, { args });
    } catch (e) {
      // Nothing is running: back to what was shown, so the build can be started again.
      setState(before);
      throw e;
    }
  }, []);

  const cancel = useCallback(() => invoke(COMMANDS.cancelBuild), []);
  return { state, start, cancel };
}
