# Build options, input files and reports

Every `lodforge build` option by area, the flat files a build reads, the `--json` events and the
reports it writes. `lodforge build --help` has the full text of each option. Sources:
`apps/cli/src/main.rs`, `build.rs`, `dyndolod_build.rs`, `instances.rs`, `profile.rs`. The UI
exposes a subset through its option catalog, `apps/ui/web/src/options.ts`.

## Build options by area

- **General:** `--instance`, `--profile`, `--game`, `--exclude-mod`, `--exclude-plugin`,
  `--worlds`, `--seasons`, `--mode dyndolod` (the only mode; accepted for existing command lines), `--materials pbr|standard`,
  `--keep-lod-mods`, `--no-terrain/--no-objects/--no-trees`, `--json`.
- **DynDOLOD:** `--preset Low|Medium|High`, `--child-parent Low|Medium|High`,
  `--dyndolod-config`, `--dyndolod`, `--static-lod`, `--no-plugins`, `--no-occlusion`,
  `--new-token`, `--renumber`, `--no-large-ref-workarounds`, `--windows`, `--work-dir`.
- **Terrain:** `--no-lod-fill`, `--terrain-mips full|golden|none`, `--terrain-filter hq|xlodgen`,
  `--lod32 step|golden`, `--terrain-pbr-scale` (default: `--pbr-scale`), `--no-underside`.
- **Objects / atlas:** `--pbr-scale` (PBR LOD brightness, default 0.65 as DynDOLOD; 1 keeps the
  albedo), `--atlas-max-tile`, `--atlas-full-max-tile` (pow2 64..4096),
  `--lod-texture-tone flat|dyndolod`, `--far-lod-match` (0..1), `--keep-far-lod-models`,
  `--lod-models`, `--lod-model-cache`, `--lod-model-min-size` (3 sizes),
  `--level-coverage auto|rules|keep` (auto = keep with `--preset High`: generated LOD8/16 models
  down to 128/256 units, billboard levels of non-tree models without a billboard take model
  levels; `--lod-model-min-size` still wins).
- **Trees:** `--texgen`, `--tree-lod classic|ultra`, `--tree-models off|generate|all`,
  `--tree-model-levels keep:area:bark:floor[:max_scale]`×3, `--tree-model-crown cloud|prune`,
  global `--billboard-scale`, `--billboard-supersample 1..8`, `--installed-billboards
  render|keep`, `--billboard-density 0.1..1`, `--billboard-soft`.
- **Grass:** `--grass off|bto|go`, `--grass-source auto|cache`, `--grass-density` (%).
- **LODForge Runtime (UI group "LODForge Runtime"):** `--runtime none|lodforge`,
  `--impostor-units-per-px`, `--impostor-max-frame`, `--impostor-large-frame`,
  `--impostor-alpha coverage|binary`, `--runtime-no-grass`, `--runtime-grass-cache`,
  `--runtime-no-large-refs`, `--runtime-min-copies`, `--runtime-no-dyndolod-plugins`. In runtime
  mode the UI hides `--tree-lod` (the runtime keeps every tree) and `--grass` (`bto` is refused;
  far grass comes from `.lfg`). Not exposed: `--runtime-model-masks`, `--runtime-tree-statics`,
  `--runtime-no-static-snow`, `--runtime-zstd`, the impostor grid/frame/page/cache/snow-grade
  and calibration options. `lodforge info --json` reports `runtime_plugin` (LODForgeRuntime.dll
  in the profile) and `grass_cache` (Grass\*.cgid count) for the Guided view.
- **Textures / output:** global `--bc7 fast|high|best`, `--out` | `--mo2-mod` [`--enable`].

## Files read at build time

`<cfg>` = `tools\DynDOLOD\Edit Scripts\DynDOLOD` (`--dyndolod-config`).

| File | Format | Controls | Override |
|---|---|---|---|
| `<cfg>\DynDOLOD_SSE.ini` `[DynDOLOD]` | `key=value` | atlas, grids, occlusion, grass, flat LOD colours, ignore lists | none |
| `<cfg>\Rules\DynDOLOD_SSE_<Preset>.ini`, `_all*.ini`, per plugin | `LODGen<n>=mask,LOD4,LOD8,LOD16[,LOD32],Grid,Reference,Flags` | LOD per mesh / reference | `Data\DynDOLOD\<name>` via VFS |
| `Configs\DynDOLOD_SSE_mesh_crc32.txt` | `meshes\x.nif;CRC` | replaced vanilla meshes | none |
| `Configs\DynDOLOD_SSE_xesplod.txt` | `Plugin;FormID` | enable parents treated as absent | none |
| `Configs\DynDOLOD_SSE_misnamed.txt` | Data path per line | excluded LOD models | none |
| `Configs\DynDOLOD_SSE_mod_world_ignore.txt` | `plugin=World,World` | refs a plugin adds/overrides in worlds | none |
| `Configs\DynDOLOD_SSE_childworld_<Child>.ini` | INI `[Parent]` keys | child world copies | none |
| `Configs\DynDOLOD_SSE_childworldfull.txt` | `plugin;FORMID` | copies keep full model | none |
| `Configs\DynDOLOD_SSE_ChildworldMatches.txt` | `childPlugin;childID;parentPlugin;parentID;...` | known pairs | none |
| `Configs\DynDOLOD_SSE_TexGen_{Billboards,Required_Billboards}_<plugin>.txt` | `Plugin;FORMID[;EDID][,True\|False][,Scale=x]` | billboard selection | VFS |
| `Configs\DynDOLOD_SSE_TexGen_{noalpha,alpha,copy}_<plugin>.txt` | tab-separated stitch rows | mini atlases | VFS |

`TexGen_SSE.ini` is not read. Also read: MO2 profile files, `lodsettings\*.lod`, `seasons\*.ini`,
`ParallaxGen_Diff.json`, NGIO `grass\*.cgid`, the previous `DynDOLOD.esm/.esp`,
`LODForge_TreeModels.txt`.

## `build --json` events

`begin {world, stage, season}`, `stage {world, stage, season, ms}`, `done {ms, failed}`. A
`begin` without a `stage` = the stage failed (stderr has the error). Some plain lines are not
JSON; ignore lines not starting with `{`.

## Reports a build writes

`LODForge_TreeReport_<World>.csv` (`plugin,form_id,editor_id,model,model_crc32,references,lod4,
lod8,lod16,lod4_model,lod4_source,note,generator_candidate`), `LODForge_TreeModels.txt`,
`textures\terrain\lodgen\TexGen_SSE_Tree_Billboards.txt`.
