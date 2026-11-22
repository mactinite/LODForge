// The Tauri backend (apps/ui/src/main.rs) runs the lodforge CLI. In a plain browser (dev preview)
// a mock stands in, so every screen can be developed and checked without Tauri.

export type Unlisten = () => void;

/** The backend's commands (the `#[tauri::command]` functions of main.rs). */
export const COMMANDS = {
  launchArgs: "launch_args",
  listProfiles: "list_profiles",
  mo2Running: "mo2_running",
  profileInfo: "profile_info",
  buildCatalogue: "build_catalogue",
  startBuild: "start_build",
  cancelBuild: "cancel_build",
  openViewer: "open_viewer",
  configFiles: "config_files",
  readConfig: "read_config",
  writeConfig: "write_config",
  resetConfig: "reset_config",
  readReport: "read_report",
} as const;

/** The backend's events (the `EVENT_*` constants of main.rs). */
export const EVENTS = {
  /** One line of the build's standard output (JSON stage events among them). */
  buildLine: "build-line",
  /** One line of the build's error stream. */
  buildError: "build-error",
  /** The build ended; sent once, after its last output line (`BuildExit`). */
  buildExit: "build-exit",
  /** The viewer ended with an error (its last error lines as text). */
  viewerError: "viewer-error",
} as const;

/** Payload of `build-exit`. */
export interface BuildExit {
  /** Process exit code (-1 when it has none). */
  code: number;
  /** The build was cancelled from the UI. */
  cancelled: boolean;
}

interface TauriGlobal {
  core: { invoke: <T>(cmd: string, args?: Record<string, unknown>) => Promise<T> };
  event: { listen: (name: string, h: (e: { payload: unknown }) => void) => Promise<Unlisten> };
}

declare global {
  interface Window {
    __TAURI__?: TauriGlobal;
  }
}

export interface ProfileInfo {
  plugins: number;
  worlds: string[];
  seasons: string[];
  missing_archives: number;
  /** SKSE\Plugins\LODForgeRuntime.dll is in the load order (older CLIs leave it out). */
  runtime_plugin?: boolean;
  /** NGIO grass cache files (Grass\*.cgid) in the load order. */
  grass_cache?: number;
  /** SKSE\Plugins\DynDOLOD.DLL (DynDOLOD DLL NG) is in the load order. */
  dyndolod_dll?: boolean;
  ms: number;
}

/** One config file LODForge reads (see `config_files` in main.rs). */
export interface ConfigFile {
  /** Path below the DynDOLOD folder, e.g. `Configs\DynDOLOD_SSE_mod_world_ignore.txt`. */
  name: string;
  /** Format id, see configFormats.ts. */
  format: string;
  /** Where the file in use comes from: `overlay` (LODForge Config mod) or `dyndolod`. */
  source: "overlay" | "dyndolod";
  size: number;
  /** Read by the LODForge build (the rest are DynDOLOD/TexGen-only). */
  used: boolean;
}

export interface BuildEvent {
  event: string;
  world?: string;
  stage?: string;
  season?: string | null;
  ms?: number;
  [k: string]: unknown;
}

const mock = (() => {
  const handlers: Record<string, ((e: { payload: unknown }) => void)[]> = {};
  const fire = (name: string, payload: unknown) => (handlers[name] || []).forEach((h) => h({ payload }));
  let timers: ReturnType<typeof setTimeout>[] = [];
  const later = (f: () => void, ms: number) => timers.push(setTimeout(f, ms));
  const overlay: Record<string, string> = {};
  const files: Record<string, string> = {
    "Configs\\DynDOLOD_SSE_mod_world_ignore.txt": "// ignore all references added by mod to worldspace\r\nJKs Skyrim.esp=MarkarthWorld,SolitudeWorld,WindhelmWorld\r\n",
    "Configs\\DynDOLOD_SSE_childworldfull.txt": "; references whose copies keep the full model\r\nSkyrim.esm;000E0B6C\r\nSkyrim.esm;000E0B6D\r\n",
    "Configs\\DynDOLOD_SSE_ChildworldMatches.txt": "skyrim.esm;000E73A4;skyrim.esm;000F4FEE;SCastleWall06\r\n",
    "Configs\\DynDOLOD_SSE_mesh_crc32.txt": "// crc32 of meshes\r\nmeshes\\landscape\\trees\\treepineforest01.nif;6F2D14FB\r\n",
    "Rules\\DynDOLOD_SSE_High.ini": "[Skyrim LODGen]\r\nLODGen1=roadchunk,Static LOD4,Static LOD8,Static LOD16,,Unchanged,1\r\nLODGen2=sovngardestatue0,,,,Far LOD,Unchanged,0\r\nLODGen3=\\,Static LOD4,Static LOD8,Static LOD16,Far LOD,Unchanged,1\r\n",
  };
  const formatOf = (n: string) =>
    n.includes("mod_world_ignore") ? "mod_world_ignore" : n.includes("childworldfull") ? "plugin_formid" : n.includes("ChildworldMatches") ? "childworld_matches" : n.includes("mesh_crc32") ? "mesh_crc" : n.startsWith("Rules") ? "rules" : "text";
  const treeReport =
    "plugin,form_id,editor_id,model,model_crc32,references,lod4,lod8,lod16,lod4_model,lod4_source,note,generator_candidate\r\n" +
    "Skyrim.esm,07614B,TreeAspen05,Meshes\\Landscape\\Trees\\srg_oak5.nif,476F9698,1757,3d,billboard,billboard,meshes\\dyndolod\\lod\\trees\\srg_oak5_476f9698passthru_lod.nif,Mod: LODForge Output,,yes\r\n" +
    "Skyrim.esm,05C06E,TreePineForestSnow05,Meshes\\Landscape\\Trees\\TreePineForestSnow05.nif,11223344,1481,3d,billboard,billboard,x,Mod: LODForge Output,,yes\r\n" +
    "Skyrim.esm,0A7329,TreeThicket01,Meshes\\Landscape\\Plants\\Thicket01.nif,,11988,none,none,none,,,no LOD (no billboard),no\r\n" +
    "Skyrim.esm,0ABD65,TreeThicket01Snow,Meshes\\Landscape\\Plants\\Thicket01Snow.nif,,6532,billboard,billboard,billboard,t.dds,,no 3D LOD model installed,no\r\n";
  return {
    invoke: async <T>(cmd: string, args: Record<string, unknown> = {}): Promise<T> => {
      const r = (v: unknown) => v as T;
      switch (cmd) {
        case COMMANDS.launchArgs: {
          const q = new URLSearchParams(location.search);
          return r({ instance: q.get("instance"), profile: q.get("profile") });
        }
        case COMMANDS.listProfiles:
          return r(["Default", "Testing"]);
        case COMMANDS.profileInfo:
          return r({ plugins: 236, worlds: ["Tamriel", "MarkarthWorld", "Blackreach", "DLC2SolstheimWorld"], seasons: ["SPR", "SUM", "AUT", "WIN"], missing_archives: 0, runtime_plugin: true, grass_cache: 0, dyndolod_dll: false, ms: 212 });
        case COMMANDS.buildCatalogue:
          // The preview has no CLI to ask: the option table stands unchecked.
          return r(null);
        case COMMANDS.mo2Running:
          return r(false);
        case COMMANDS.configFiles:
          return r(Object.keys(files).map((name) => ({ name, format: formatOf(name), source: overlay[name] !== undefined ? "overlay" : "dyndolod", size: (overlay[name] ?? files[name]).length, used: true })));
        case COMMANDS.readConfig:
          return r(overlay[args.name as string] ?? files[args.name as string] ?? "");
        case COMMANDS.writeConfig:
          overlay[args.name as string] = args.text as string;
          return r(null);
        case COMMANDS.resetConfig:
          delete overlay[args.name as string];
          return r(null);
        case COMMANDS.readReport:
          return r(treeReport);
        case COMMANDS.startBuild: {
          // Same check as main.rs check_build_args.
          const a = (args.args as string[]) ?? [];
          if (a[0] !== "build") throw "the command must start with `build`";
          if (a.some((x, i) => x === "--mode" && a[i + 1] !== "dyndolod")) throw "the UI builds DynDOLOD style only (--mode dyndolod)";
          timers.forEach(clearTimeout);
          timers = [];
          const stages: [string, string, string | null, number][] = [
            ["Tamriel", "terrain-meshes", null, 3600], ["all", "texgen", null, 20000], ["all", "tree-models", null, 105000],
            ["Tamriel", "terrain-textures", null, 17500], ["Tamriel", "dyndolod-export", null, 3300], ["Tamriel", "objects", null, 131000],
            ["all", "plugins", null, 7900], ["all", "occlusion", null, 517000],
          ];
          stages.forEach(([world, stage, season, ms], i) => {
            later(() => fire(EVENTS.buildLine, JSON.stringify({ event: "begin", world, stage, season })), 600 * i + 50);
            later(() => fire(EVENTS.buildLine, JSON.stringify({ event: "stage", world, stage, season, ms })), 600 * (i + 1));
          });
          // The CLI's last line, then the exit the backend reports after the output ended.
          later(() => fire(EVENTS.buildLine, JSON.stringify({ event: "done", ms: 600 * stages.length, failed: 0 })), 600 * stages.length + 100);
          later(() => fire(EVENTS.buildExit, { code: 0, cancelled: false }), 600 * stages.length + 300);
          // One of each kind of log line the UI grades (stages.ts classify).
          const lines: [string, string][] = [
            [EVENTS.buildError, "note: ignoring generated LOD plugins in the load order: DynDOLOD.esm (output of an earlier LOD run, never an input)"],
            [EVENTS.buildLine, "Tamriel: 543 impostor types (543 from cache), 95 pages, 2467.9 MiB"],
            [EVENTS.buildError, "occlusion: MarkarthWorld: no cell lies in a Border Region, +Border dropped"],
            [EVENTS.buildError, "warning: Tamriel: 120 of 5697 cells have no NGIO grass cache file"],
            [EVENTS.buildError, "Tamriel objects: reading meshes\\terrain\\Tamriel\\Tamriel.4.0.0.btr: file not found"],
          ];
          lines.forEach(([ev, text], i) => later(() => fire(ev, text), 700 + 600 * i));
          return r(null);
        }
        case COMMANDS.cancelBuild:
          timers.forEach(clearTimeout);
          timers = [];
          fire(EVENTS.buildExit, { code: 1, cancelled: true });
          return r(null);
        default:
          return r(null);
      }
    },
    listen: async (name: string, h: (e: { payload: unknown }) => void): Promise<Unlisten> => {
      (handlers[name] ||= []).push(h);
      return () => {
        handlers[name] = (handlers[name] || []).filter((x) => x !== h);
      };
    },
  };
})();

export const isTauri = !!window.__TAURI__;

export function invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  return window.__TAURI__ ? window.__TAURI__.core.invoke<T>(cmd, args) : mock.invoke<T>(cmd, args);
}

export function listen(name: string, h: (payload: unknown) => void): Promise<Unlisten> {
  const wrap = (e: { payload: unknown }) => h(e.payload);
  return window.__TAURI__ ? window.__TAURI__.event.listen(name, wrap) : mock.listen(name, wrap);
}
