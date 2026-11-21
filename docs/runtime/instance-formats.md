# LODForge Runtime instance formats (v1.7)

Status: **v1.7, 2026-10-24** (1.0-1.6 earlier the same day), text revised 2026-11-21 to describe what the 1.7 writer emits (see "History" at the end). Written by LODForge (`crates/instances`), read by the LODForge
Runtime SKSE plugin. This document is the contract between the two; when the code and this
document disagree, the document wins and the code is a bug. Changes follow the versioning rules in
section 2.

Three files, one container:

| File | Magic | Record | Sections | What it replaces |
|---|---|---|---|---|
| `<World>[.<SEASON>].trees.bin` | `LFTR` | 24 bytes | one per cell | trees in `.btt` / `.bto` (impostor tier, M2) |
| `<World>[.<SEASON>].statics.bin` | `LFST` | 32 bytes | one per LOD block and level | repeated meshes in `.bto` (3D tree LOD first, M3) |
| `<World>[.<SEASON>].lfg` | `LFGR` | 11 bytes (10 in older files) | one per cell | far grass (M4), LOD4 grass in `.bto` |

All live in `Data\SKSE\Plugins\LODForgeRuntime\`. `<World>` is the worldspace EditorID as the
plugins spell it (`Tamriel`, `DLC2SolstheimWorld`). `<SEASON>` is absent for the default season,
else one of `SPR`, `SUM`, `AUT`, `WIN` (upper case, as Seasons of Skyrim names its files). A season
file is complete on its own: the runtime loads the season's file instead of the default one, never
both. If a season file is missing the runtime uses the default file.

Reference implementation: `crates/instances/src/{container,trees,statics,grass,hash}.rs`. Its
round-trip tests and the test vectors in section 8 pin the byte layout.

## 1. Conventions

- **Little-endian** everywhere. No implicit padding: every offset below is explicit.
- `iN`/`uN`: two's-complement / unsigned integers of N bits. `f32`: IEEE 754 binary32. `f16`:
  IEEE 754 binary16 (round to nearest even when written).
- **Offsets** are absolute byte offsets from the start of the file.
- **str**: `u16 byte_length` followed by that many UTF-8 bytes; no terminator.
- **Paths** are Data-relative, lower case, with backslashes: `meshes\landscape\trees\treepineforest01.nif`.
- **Cells**: Skyrim exterior cells are 4096 units. Cell `(x, y)` covers world
  `[x*4096, x*4096+4096) x [y*4096, y*4096+4096)`; a position belongs to cell
  `(floor(px/4096), floor(py/4096))`.
- **Cell-relative position** (`qx`, `qy`, u16): `q = clamp(round((p - cell*4096) * 16), 0, 65535)`,
  so `p = cell*4096 + q/16` with 1/16-unit resolution. (A value that rounds to 65536 is stored as
  65535; the error is at most 1/16 unit.)
- **Angles** (u16): `a = round(radians / (2*pi) * 65536) mod 65536`; back: `radians = a * 2*pi/65536`.
  Angles are the reference's `DATA` rotation exactly as the plugin stores it (what
  `TESObjectREFR::GetAngleX/Y/Z` return), not negated or normalised by the writer.
- **Reference rotation**: the world transform of a reference is `v' = T(pos) * R * S(scale) * v`
  with `R = Rx(-ax) * Ry(-ay) * Rz(-az)`, column vectors, `Rz(t) = [c -s 0; s c 0; 0 0 1]` (the
  convention object LOD is built with, `crates/objlod/src/transform.rs`). For a tree, `R = Rz(-yaw)`.
- **Form identity**: a record names its reference as `(plugin, form)`: `plugin` is an index into the
  file's `PLUG` table (section 3.2), `form` is the *local* form id inside that plugin (the low 24
  bits for a full plugin, the low 12 bits for a light plugin; the load-order byte is never stored).
  The runtime resolves it with `TESDataHandler::LookupFormID(form, pluginName)` (or
  `LookupForm`). This survives load-order changes that keep the plugins. Synthetic references
  (none in v1.0) would use `plugin = 0xFFFF`. A child-world copy (a walled city's reference
  copied into its parent's LOD, `childworld.rs`) is named by its `_DynDOLOD_CHILD` reference in
  the build's DynDOLOD.esm (plugin `DynDOLOD.esm`, the record's object id) since 2026-10-27, so
  the runtime can follow the engine's own large reference of it (section 6); it is synthetic
  only when that plugin holds no such reference.

## 2. Versioning

- `major` changes when an existing field changes meaning or position. Readers **reject** a file
  whose major differs from theirs.
- `minor` grows when something is added that old readers can ignore: a new meta chunk, a new flag
  bit that is only an optimisation hint, a field in a reserved slot that was zero before. Readers
  accept any minor of their major; writers write the highest minor they implement.
- `header_size` and `record_size` are stored so a later minor can grow the header or append fields
  to a record. A reader uses the stored `record_size` as the stride and reads only the fields it
  knows. Readers reject a `record_size` smaller than the v1.0 size.
- Unknown meta chunk tags are skipped (their size is stored).

## 3. Container

### 3.1 File header (64 bytes)

| Offset | Type | Field | Notes |
|---|---|---|---|
| 0 | u8[4] | magic | `LFTR`, `LFST`, `LFGR`, `LFMP` or `LFDY` (ASCII) |
| 4 | u16 | major | 1 |
| 6 | u16 | minor | 7 |
| 8 | u32 | header_size | 64 |
| 12 | u32 | flags | bit 0: at least one section is zstd-compressed. Other bits 0. |
| 16 | u32 | record_size | 24 (trees), 32 (statics), 11 (grass; 10 in files without the shade byte, section 7), 28 (mesh packs), 64 (dynamic LOD) |
| 20 | u32 | section_count | |
| 24 | u64 | index_offset | section index, `section_count` entries of 32 bytes |
| 32 | u64 | meta_offset | meta block (section 3.2) |
| 40 | u32 | meta_size | bytes |
| 44 | i16 | min_x | smallest section x (0 when there are no sections) |
| 46 | i16 | min_y | |
| 48 | i16 | max_x | largest section x, inclusive |
| 50 | i16 | max_y | |
| 52 | u32 | data_crc32 | CRC-32 (IEEE, as zlib) of bytes `[64, file_size)`; 0 = not computed |
| 56 | u64 | total_records | sum of `record_count` over all sections |

The writer lays the file out as: header, meta block, section payloads, section index. Readers must
use the offsets, not this order.

### 3.2 Meta block

A sequence of chunks, `meta_size` bytes in total, starting at `meta_offset`. Each chunk:

| Offset | Type | Field |
|---|---|---|
| 0 | u8[4] | tag (ASCII) |
| 4 | u32 | size of the payload in bytes (excluding these 8 bytes and the padding) |
| 8 | u8[size] | payload |
| | | zero padding to the next multiple of 4 |

Chunks in v1.0 (each at most once; order as listed):

**`WRLD`** (all files): `str world` (EditorID), `str season` (`""`, `SPR`, `SUM`, `AUT`, `WIN`),
`str generator` (free text, e.g. `LODForge 0.2.0 runtime-exporters`).

**`PLUG`** (all files): `u32 count`, then `count` x `str file_name` (as in `plugins.txt`, e.g.
`Skyrim.esm`, `ccBGSSSE001-Fish.esm`). Record and type `plugin` fields index this table. The table
lists only the plugins some record, type or list uses, in the order the writer first needed them
(not load order; readers must go through the index). At most 65,534 entries: index 0xFFFF means
"no plugin".

**`PARM`** (all files): `str text`, `key=value` lines separated by `\n` (build parameters for
diagnostics, e.g. `min_copies=8`). Never needed to read the data.

**`TTYP`** (trees): the tree types. **They are the worldspace's impostor types, one entry per
`types[i]` of `textures\LODForge\Impostors\<World>\impostors.json`, in the same order**
(docs/runtime/impostors.md): a record's `type` is directly the impostor type index, and every
season file of the worldspace carries the same table (one impostor set covers all seasons).
`u32 count`, then per type:

| Offset | Type | Field |
|---|---|---|
| 0 | u32 | model_crc32 (CRC-32 of the rendered model file; = `impostors.json` `model_crc32`) |
| 4 | i16[6] | bounds: `OBND` of the type's first base used in this file (x1, y1, z1, x2, y2, z2), unscaled; zeros when no base of the type is used here |
| 16 | u32 | references (number of records of this type in the file) |
| 20 | u16 | base_count |
| 22 | u16 | flags: bit 0 some base is a `TREE` record (else `STAT`s with the has-tree-LOD flag) |
| 24 | str | name (= `impostors.json` `types[i].name`, e.g. `treepineforest01_1a2b3c4d`; check it to detect a mismatched impostor set) |
| | str | model (the rendered model, = `impostors.json` `model`) |
| | str | lod4 (the LOD4 column the object LOD would have used: the most used 3D LOD model among the type's references in this file, else the most used column (a billboard `.dds`), else `""`) |
| | (u16, u32)[base_count] | bases drawn with this type in this file: `PLUG` index, local form id |

A type with `references = 0` exists only to keep the indices aligned with the impostor set.
Trees whose base has no baked impostor type are not in the file; they stay in object LOD.

**`TMSH`** (trees, since 1.2): the **near tier**: each type's LOD4 3D tree model, which the
runtime draws instanced at the type's records (the same placements as the impostors; nothing is
duplicated in `.statics.bin`). Exactly one entry per `TTYP` entry, same order. `u32 count`, then
per type:

| Offset | Type | Field |
|---|---|---|
| 0 | u16 | flags: bit 0 the type has a mesh; bit 1 generated by this build (LODForge tree models, `--tree-models generate`); bit 2 passthru model (keeps its own full textures, no atlas) |
| 2 | u16 | shape_count |
| 4 | u32 | triangles (all shapes) |
| 8 | f32[6] | bounds: model-space AABB (min xyz, max xyz), node transforms applied |
| 32 | str | model: the LOD4 3D model (= `TTYP.lod4` when that is a `.nif`), `""` when the type has none (its LOD4 is a billboard or nothing: the runtime uses the impostor near too) |
| | shape[shape_count] | see below |

Shape:

| Offset | Type | Field |
|---|---|---|
| 0 | u16 | alpha_flags (`NiAlphaProperty` flags; 0 without one) |
| 2 | u8 | alpha_threshold |
| 3 | u8 | flags: bit 0 has an `NiAlphaProperty`; bit 1 has vertex colours |
| 4 | u32 | triangles |
| 8 | str | name (shape name in the model) |
| | str | diffuse: slot 0, Data-relative lower case, **resolved**: the path the model names if the load order has it, else the only texture in the load order with that file name, else `""` |
| | str | normal: slot 1, resolved the same way |

The model is transformed exactly like the impostor (section 1, `R = Rz(-yaw)`, uniform scale);
the tree models are authored at reference scale 1 around the trunk base, like the full tree.
`TMSH` is absent when no type has a mesh.

**`TMPK`** (trees, since 1.3): `u32 count` (= `TTYP` count), then per type a `u32`: the index of
the type's merged near-tier mesh in `TreeMeshes.bin` (section 7a), `0xFFFFFFFF` when it has none.
Present when the build wrote a mesh pack; the runtime then draws the near tier from the pack and
uses `TMSH` only for diagnostics.

**`MESH`** (statics): `u32 count`, then per mesh:

| Offset | Type | Field |
|---|---|---|
| 0 | f32[6] | bounds: AABB of the mesh's vertices in model space (min xyz, max xyz) after its own node transforms |
| 24 | u32 | flags: bit 0 a tree LOD model (used by tree references), bit 1 passthru (`PassThruMeshMask` / `passthru` in the name), bit 2 the mesh has vertex alpha < 255 somewhere, bit 3 (1.4) its instances are large references |
| 28 | u32 | triangles (all shapes of the mesh) |
| 32 | str | model (`meshes\...`, the LOD model path from the export's LOD column) |

Several `MESH` entries can name the same model (since 1.4): one per (model, large reference,
texture set). Records point at the entry, so a record's entry says whether it is a large reference
and which textures it uses.

**`MTEX`** (statics, since 1.4, present when some entry has textures): `u32 count` (= `MESH`
count), then per entry `u16 n` and `n` x (`str diffuse`, `str normal`): the textures of the model's
parts in order, from the reference's AltTextures entries (the model's own textures for parts
without one); `n = 0`: the model's own textures throughout.

**`MCLS`** (statics, since 1.5, present when some entry has snow/ash parts): `u32 count` (=
`MESH` count), then per entry `u16 n` and `n` x `u8`: per part, bits 0-6 the LOD material class (0
plain, 1 snow, 2 snowHD, 3 ash, 4 ashHD) and bit 7 set when the VC side file whitens the part's
vertex colours for this reference (RGB 255, alpha kept; already baked into the pack mesh, so
informational for the runtime); `n = 0`: all plain, colours as stored.

**`SMPK`** (statics, since 1.4): `u32 count` (= `MESH` count), then per entry a `u32`: its mesh in
`StaticMeshes.bin` (section 7a), `0xFFFFFFFF` for none. Entries that differ only by the large
reference flag share a pack mesh.

**`MSNO`** (statics, present when some entry has one): the directional (snow) material of the
entry's base records, as the engine gives their full models. `u32 count` (= `MESH` count), then
per entry a `u8` (0: none) followed, when it is not 0, by a 32-byte material:

| Offset | Type | Field |
|---|---|---|
| 0 | f32[4] | params: falloff scale, falloff bias, 1 / noise UV scale, cos(max angle) |
| 16 | f32[3] | the single-pass colour (RGB) |
| 28 | u32 | flags: bit 0 the material object's snow flag |

**`NEAR`** (statics, present when the file has any): big references that are not large
references; the runtime draws their full model between the loaded grid and the large-reference
grid. `u32 count`, then per reference:

| Type | Field |
|---|---|
| u16 | plugin (`PLUG` index of the reference) |
| u32 | form (local form id) |
| f32 | radius (world bounding radius) |
| str | model (the full model, `meshes\...`, lower case) |
| u8 | has a directional material (0 / 1), then, when 1, the 32-byte material of `MSNO` (the base's, as the engine gives the full model) |
| u8 | `n`: alternate textures of the base (at most 255) |
| n x | `str shape` (3D name), `u32 index` (3D index, two's complement), `u16 plugin`, `u32 form` (the TXST record) |
| u8 | has PBR material settings (0 / 1), then, when 1: `f32[3]` base colour scale, `f32` roughness, `f32` specular level, `u8` glint enabled, `f32[4]` glint (screen space scale, log microfacet density, microfacet roughness, density randomization) |

There is no padding between the fields: an entry's size depends on its strings and its two flags.


**`GTYP`** (grass): `u32 count`, then per grass type:

| Offset | Type | Field |
|---|---|---|
| 0 | u16 | plugin (`PLUG` index of the GRAS record's defining plugin; 0xFFFF if it could not be resolved in the build's load order) |
| 2 | u16 | flags: bit 0 fitsToSlope, bit 1 uniformScaling, bit 2 vertexLighting (as the `.cgid` stores them) |
| 4 | u32 | form (local form id of the GRAS record; the cache's load-order form id when `plugin` is 0xFFFF) |
| 8 | f32 | wave_period |
| 12 | str | model (`meshes\...`, lower case) |

**`GMPK`** (grass, since 1.6, present when the build wrote `GrassMeshes.bin`): `u32 count` (=
`GTYP` count), then per type 20 bytes:

| Offset | Type | Field |
|---|---|---|
| 0 | u32[3] | pack mesh per tier in `GrassMeshes.bin` (section 7a): 0 full grass model, 1 simplified, 2 card; `0xFFFFFFFF` for none |
| 12 | u8[4] | mean albedo of the type's covered diffuse texels (sRGB RGB; texels below alpha 128 skipped when the shape alpha-tests), A = covered share (0..255) |
| 16 | f32 | model height (bounds z extent), model units |

Tiers: **full** is the grass model as the game draws it (vertex colours and alpha test kept,
the threshold remapped onto the page's 128). **Simplified**: LODForge's mesh simplifier with
a 3-unit error limit, at least a third of the triangles kept. **Card**: the model rendered by the
billboard renderer from two directions (yaw 0 and 90; unlit albedo with the model's vertex
colours, alpha-tested coverage, normal map; 0.5 units per pixel, 32..256 px), placed on two
crossed, double-sided quads sized to each view's silhouette (quad 0 in the XZ plane, quad 1 in
YZ), alpha test 128, upward vertex normals; each view is its own tile (`texturesodforge\ngrasscards...`, a build-time name only). A model the renderer cannot draw falls back to the
first textured shape's whole diffuse on quads over its bounds. `GMPK` albedo is measured on
the rendered view 0 when there is one.

### 3.3 Section index

`section_count` entries of 32 bytes at `index_offset`, **sorted by (level, y, x)** ascending (signed
compare), so a reader can binary-search or fill a dense grid over `[min_x..max_x] x [min_y..max_y]`.
No two entries share (level, x, y).

| Offset | Type | Field |
|---|---|---|
| 0 | i16 | x (cell; for statics the block's south-west cell, as in `.bto` names) |
| 2 | i16 | y |
| 4 | u8 | level: 0 for trees and grass; 4, 8, 16 or 32 for statics |
| 5 | u8 | flags: bit 0 the payload is one zstd frame |
| 6 | u16 | reserved, 0 |
| 8 | u64 | offset of the payload |
| 16 | u32 | stored_size (bytes in the file) |
| 20 | u32 | raw_size (bytes after decompression; = stored_size when not compressed) |
| 24 | u32 | record_count |
| 28 | u32 | raw_crc32 of the uncompressed payload (0 = not computed) |

A compressed payload is a single standard zstd frame (any level; content size in the frame header
is optional). Payloads start at 4-byte-aligned offsets. Readers can map the whole file and stream
sections on a worker thread: one seek and one read per section.

## 4. Hashes

The runtime thins instances by hash: an instance is kept at density level `k` (fraction `2^-k`)
iff `hash < 2^(32-k)` (level 0 keeps everything). Every section stores its records **sorted by hash
ascending** (statics: by mesh, then hash), so the kept set of level `k` is a prefix (per mesh run
for statics) and the sets of higher levels nest inside those of lower levels.

```
fmix32(h):            // MurmurHash3 finaliser
  h ^= h >> 16; h *= 0x85EBCA6B; h ^= h >> 13; h *= 0xC2B2AE35; h ^= h >> 16; return h

fnv1a32(bytes):       // offset 0x811C9DC5, prime 0x01000193
  h = 0x811C9DC5; for b in bytes: h ^= b; h *= 0x01000193; return h

ref_hash(plugin_name, form) =                      // trees, statics
  fmix32(fnv1a32(ascii_lowercase(plugin_name)) ^ fmix32(form ^ 0x9E3779B9))

grass_hash(cell_x, cell_y, qx, qy) =               // grass
  fmix32(fmix32((u16(cell_x)) | (u16(cell_y) << 16)) ^ (qx | (qy << 16)) ^ 0x5BD1E995)
```

All arithmetic is u32 with wrap-around; `u16(v)` is the low 16 bits of the two's-complement cell
coordinate. `ref_hash` depends only on the plugin *name* and local form id, so it does not change
when the load order does; `grass_hash` depends only on the stored position, so the runtime can
recompute it from a record.

## 5. Trees (`LFTR`)

Every tree reference the runtime draws as an impostor. LODForge leaves these references out of the
`.bto` and `.btt` it writes in runtime mode; the runtime draws them until the reference's 3D loads.

**Which trees** (the same filters as the DynDOLOD-mode export and tree LOD): references of `TREE`
bases and of `STAT` bases with the has-tree-LOD flag, in the worldspace (after the season's base
swaps), that the export would give object or tree LOD, i.e. not deleted, not initially disabled,
not behind an enable parent (unless DynDOLOD's `xesplod` list allows the parent), not ignored by
EditorID, `mod_world_ignore` or a reference rule, with a rule that gives them some LOD; **and not**
tilted more than `TreeLODMaxTilt` on x or y, not a large reference, not a child-worldspace copy and
not inside a child worldspace's tree object-LOD bounds, **and its base has a baked impostor type**. Those stay in object LOD (their `.bto`
shapes are unchanged). Trees that DynDOLOD handles as dynamic LOD (enable-parent trees) are not in
the file.

Section payload: `record_count` records of 24 bytes, sorted by `hash` ascending.

| Offset | Type | Field |
|---|---|---|
| 0 | u16 | qx (cell-relative x, 1/16 unit) |
| 2 | u16 | qy |
| 4 | f32 | z (world) |
| 8 | u16 | yaw (angle encoding of the reference's z rotation) |
| 10 | f16 | scale (the reference's `XSCL`, 1.0 without one) |
| 12 | u16 | type (`TTYP` index = impostor type index in `impostors.json`) |
| 14 | u16 | plugin (`PLUG` index of the plugin that defines the reference form) |
| 16 | u32 | form (local form id of the reference) |
| 20 | u32 | hash (`ref_hash(PLUG[plugin], form)`) |

## 6. Repeated statics (`LFST`)

Meshes that LODForge exports as instances instead of merging them into the `.bto` of a block.
One section per object LOD block and level that has instances: `level` 4, 8, 16 or 32 and `(x, y)`
the block's south-west cell (the numbers in `<World>.<level>.<x>.<y>.bto`). The runtime shows a
section when the engine shows that block at that level (and hides it when the block is hidden or
split), so the instances swap together with the merged shapes of the same block.

**Which meshes** (`PARM` records the values used):
- References in `trees.bin` are never merged into the `.bto`. By default (since 1.2) they are not
  in `.statics.bin` either: their near tier is the trees file's `TMSH` mesh per type
  (`tree_refs=0`). With `build --runtime-tree-statics` their LOD models are written here per
  block and level as before (`tree_refs=1`). Billboard columns are always dropped (the impostor
  replaces them).
- Any other model placed at least `min_copies` times **in the worldspace** at that LOD level
  (since 1.4; default 8 in runtime mode; counted per worldspace and level, not per block), when its
  path contains one of `model_masks` (default: every model) and the reference is eligible:
  - material plain, passthru, or (since 1.5, default on) snow/ash; no material object. Each part
    gets a LOD material class (`MCLS`: plain, snow, snowHD, ash, ashHD; HD by the same rule as
    the `.bto` shape names) and lands on pages of that class (`MPPG.class`);
  - not a glow-window model, not a billboard;
  - vertex-colour overrides from the VC side file are allowed since 1.5: such references get
    their own entry with whitened parts (`MCLS` bit 7).
  Large references are eligible (their `MESH` entry has flag bit 3; the runtime hides such an
  instance while the reference's own 3D is loaded, as the engine does for object LOD). References
  with AltTextures entries are eligible: they get their own `MESH` entry carrying the textures
  (`MTEX`). `min_copies=0` disables this rule.
- **Child-world copies** (a walled city's references copied into the parent worldspace's LOD, as
  DynDOLOD does it; `childworld.rs`) are instanced like the parent's own references, with the
  model their copy shows. Their reference is the copy's `<plugin>&<id>_DynDOLOD_CHILD` REFR in
  the build's DynDOLOD.esm: `plugin` names `DynDOLOD.esm`, `form` is that record's object id,
  `hash` is `ref_hash("DynDOLOD.esm", form)`. The engine loads the large ones among them (the
  `WRLD RNAM` entries) across the whole large-reference grid, so this is what the runtime's
  per-reference hand-off follows; before 2026-10-27 they were synthetic (plugin 0xFFFF) and
  the engine's copy and the instance drew together between the loaded cells and the grid edge.
  The ids are settled before the object LOD stage (`dyndolod_build::child_copy_ids`): a copy
  keeps the id the earlier DynDOLOD.esm in the output gives its record key (as a rolling
  update does), a new copy takes the next object id after it, and the plugin stage writes the
  same ids. When the build writes no plugins (`--runtime-no-dyndolod-plugins`) the copies are
  resolved against whatever DynDOLOD.esm the output holds, LODForge's or DynDOLOD's own (the
  game loads that one with the statics); a copy it has no record for stays synthetic, and the
  runtime falls back to hiding such a large instance inside the large-reference grid while
  DynDOLOD.esm is loaded. `build` prints the counts per worldspace ("runtime statics: N child
  copies named by their DynDOLOD.esm reference ..."), `runtime-check` the synthetic instances
  per file, `child-copies --esm` the resolution without a build.
  The copies are the `childworld.rs` selection less the floating ones (`drop_floating`: a
  model under 150 units standing more than 48 units above the parent's ground with no LOD
  surface under, through or just over it, like Whiterun's brazier bowls on interior column
  pieces; dyndolod-spec.md, child worldspace copies), so a dropped copy has neither a
  `_DynDOLOD_CHILD` record nor an instance nor an export line; `build --child-keep-floating`
  keeps them, as DynDOLOD does.

An instanced reference keeps its LOD model as the merged shapes would: the runtime draws the
entry's pack mesh (`SMPK`) with the record's transform (section 1, full 3-axis rotation). The
pack mesh carries the model's (or `MTEX`) textures on the static atlas pages and the model's
vertex colours; hidden-face removal does not apply to instances. The section's level is the LOD
level; a reference has one record per level it has a model at (same plugin, form and hash), so the
runtime can pick the level per instance by distance and dither between them.

Section payload: `record_count` records of 32 bytes, **sorted by mesh, then hash**.

| Offset | Type | Field |
|---|---|---|
| 0 | f32 | x (world) |
| 4 | f32 | y |
| 8 | f32 | z |
| 12 | u16 | ax (angle encoding of the x rotation) |
| 14 | u16 | ay |
| 16 | u16 | az |
| 18 | f16 | scale |
| 20 | u16 | mesh (`MESH` index) |
| 22 | u16 | plugin (`PLUG` index of the reference; for a child-world copy the `DynDOLOD.esm` entry; 0xFFFF for synthetic references: DynDOLOD's `ICLOD`, a child-world copy without a `_DynDOLOD_CHILD` record) |
| 24 | u32 | form (local form id; for a child-world copy its `_DynDOLOD_CHILD` record's object id; 0 for synthetic) |
| 28 | u32 | hash (`ref_hash`; for synthetic references `fmix32` of the record's position bits) |

## 7. Far grass (`LFGR`, `.lfg`)

The grass instances of the cells, from the NGIO grass cache (`Grass\<world>x<X>y<Y>[.<season>].cgid`).
One section per cell with grass.

Section payload (uncompressed form):

| Offset | Type | Field |
|---|---|---|
| 0 | i16 | x (cell) |
| 2 | i16 | y |
| 4 | f32 | z_min |
| 8 | f32 | z_step: world `z = z_min + qz * z_step` |
| 12 | u16 | type_count (1..255) |
| 14 | u8 | level_count (8 in v1.0) |
| 15 | u8 | reserved, 0 |
| 16 | u32[level_count] | prefix: `prefix[k]` = number of records with `hash < 2^(32-k)`; `prefix[0] = record_count` |
| 16 + 4*level_count | u16[type_count] | types: cell type index -> `GTYP` index |
| ... | record[record_count] | `record_size` bytes each (11; 10 in older files), at offset `16 + 4*level_count + 2*type_count` (2-byte aligned) |

Density level `k` reads the first `prefix[k]` records (`k = 0` all, 1 half, 2 a quarter, ... 7 =
1/128). Records are sorted by `grass_hash(x, y, qx, qy)` ascending; equal hashes keep cache order.

Record (11 bytes; the first 10 in files whose `record_size` is 10):

| Offset | Type | Field |
|---|---|---|
| 0 | u16 | qx (cell-relative, 1/16 unit) |
| 2 | u16 | qy |
| 4 | u16 | qz (`z = z_min + qz * z_step`) |
| 6 | u8 | type (index into the cell's `types`) |
| 7 | u8 | yaw: `yaw = v * 2*pi/256` |
| 8 | u8 | scale: `scale = v / 64` (0 .. 3.98) |
| 9 | u8 | tilt: high nibble `nx`, low nibble `ny`, each a signed 4-bit value `n = v/7` (-1..1) |
| 10 | u8 | shade: `shade = v / 200` (0 .. 1.275), the grass cache's per-instance shade (the grass shader multiplies the model's vertex colour by it). Only when the file's `record_size` is 11 or more; a reader of a 10-byte record uses 200 (1.0) |

Reconstruction: the surface normal is `n = (nx, ny, sqrt(max(0, 1 - nx^2 - ny^2)))` (`tilt = 0` is
upright). The instance's rotation is `B(n) * Rz(yaw)` where `B` is an orthonormal basis with `n` as
its z axis (for `n = +z`, `B = I`). Scale applies uniformly (the `.cgid` height variation `h` gives
`scale = 1 + h`). The `.cgid` shade value is the record's shade byte (`half[3]`, times 200, rounded
and clamped to 0..255).

How the writer derives them from a `.cgid` instance (16 halves, `docs/re/grass-cache-spec.md` 4):
world `x = half[0] + 12*trunc(cell_x/12)*4096` and likewise `y`; `z = half[2]`; the rotation matrix
`r` (row-major, stored in the order `r0 r1 r2 r7 r3 r4 r5 r8 r6`) gives `n = (r2, r5, r8)` and
`yaw = atan2(r3, r0)`; `h = half[13]`; shade = `half[3]`.


## 7a. Mesh packs (`LFMP`: `TreeMeshes.bin` since 1.3, `StaticMeshes.bin` since 1.4)

`GrassMeshes.bin` (since 1.6) has the same layout too: the three tiers of every grass type of the
build's `.lfg` files (mesh names `<model>`, `<model>#decimated`, `<model>#card`), plain page class,
pages `textures\lodforge\grassatlas\grassatlas_alpha[NN].dds`; `.lfg` files link to it with
`GMPK`. Grass meshes are small (often under 64 triangles), so their clusters carry more
padding.

`StaticMeshes.bin` has exactly the layout described below for `TreeMeshes.bin`; it holds every
`MESH` model (and texture variant) of the build's statics files, its pages are
`textures\lodforge\staticatlas\staticatlas_alpha[NN].dds` (+ `_n`), and statics files link to it
with `SMPK`. The rest of this section describes the tree pack; read "statics file" and `SMPK` for
the static pack.

`SKSE\Plugins\LODForgeRuntime\TreeMeshes.bin`: one file per build, shared by every worldspace and
season. It holds every near-tier tree model of the build's trees files (`TMSH`) merged for
GPU-driven drawing: one vertex buffer, one index buffer and a table of fixed-size clusters, all
models' textures on a few shared atlas pages. The runtime uploads the three buffers once and
draws every visible (tree instance x cluster) pair of one page with one indirect draw (vertex
pulling: `vertex = vertices[indices[cluster.first_index + 3 * tri + corner]]`).

Trees files link to it with `TMPK` (section 3.2): record `type` -> `TMPK[type]` = mesh index.

### Container use

Same container as the other files (`magic = "LFMP"`, `record_size = 28` = the vertex size).
Meta chunks: `WRLD` (world and season empty), `PLUG` (empty), `PARM` (`tile_cap`, `page`,
`alpha_threshold`), `MPPG`, `MPMS`. Exactly three sections, all with `x = y = 0`; the index
entry's `level` names the stream:

| level | Stream | Element | `record_count` |
|---|---|---|---|
| 1 | vertices | 28 bytes | vertex count |
| 2 | indices | u32, absolute vertex index | `3 * 64 * cluster count` |
| 3 | clusters | 40 bytes | cluster count |

**`MPPG`** (pages): `u32 count`, then per page: `u32 width`, `u32 height`, `u16 mips`,
`u8 alpha_threshold` (128: draw where `albedo.a >= 128/255`), `u8 class` (since 1.5; the LOD
material of every cluster on the page: 0 plain `obj`, 1 snow `objSnow` (SnowLODMaterial
00050372), 2 snowHD `objSnowHD` (0006AE38), 3 ash `objAsh`, 4 ashHD `objAshHD`, 5 far grass
"complex grass" page (below); the runtime names
the page's proxy shape accordingly or sets that material. Vertex alpha carries the snow amount,
as in `.bto`; 0 before 1.5), `str albedo`,
`str normal` (Data-relative DDS, BC7 with full mips; pages are `textures\lodforge\treeatlas\
treeatlas_alpha[NN].dds` and `..._n.dds`). Static pages: `staticatlas[_snow|_snowhd|_ash|_ashhd]_alpha[NN].dds`, one page family
per class. Shapes without an alpha test get tiles with alpha 255 (their alpha is not coverage). Albedo RGB is the source diffuse (sRGB), A its alpha
remapped so that the shape's own alpha-test threshold lands on 128 (shapes with another
threshold get their own tile), with coverage-preserving mips and the average colour under the
cut-out (the object LOD page renderer). Normal pages hold the source normal maps
(tangent space, as the source), flat where a shape has none.

**`MPMS`** (meshes): `u32 count`, then per mesh: `u32 first_cluster`, `u32 cluster_count`,
`u32 first_vertex`, `u32 vertex_count`, `u32 triangles` (real), `f32 bounds[6]` (model-space
AABB), `str model` (the `TMSH` model it was made from).

Several pages may name the same textures (draw pages of one atlas page with different materials);
the runtime loads each texture once.

A class 5 page (far grass, Community Shaders "complex grass") is twice the atlas height: colour
tiles in the top half, the same tiles' normal (RGB) and specular (A) in the bottom half. Mesh UVs
are in the top half's space (`v = 1` is its bottom edge).

**`MPSN`** (present when some page has one): `u32 count` (= `MPPG` count), then per page a `u8`
(0: none) followed, when it is not 0, by the 32-byte directional material of `MSNO` (section
3.2): the material the runtime gives the page's proxy instead of the engine LOD material of the
page's class.

**`MPRM`** (present when some page has one): `u32 count` (= `MPPG` count), then per page
`str rmaos`: the page's RMAOS map (PBR pages, drawn with a TruePBR material), `""` for the
others.


### Vertex (28 bytes)

| Offset | Type | Field |
|---|---|---|
| 0 | f32[3] | position, model space (the tree's own space; the instance transform of section 1 applies) |
| 12 | u32 | normal: 10:10:10 unorm of `n * 0.5 + 0.5` (bits 0-9 x, 10-19 y, 20-29 z), bits 30-31 zero |
| 16 | u32 | tangent: same packing; bits 30-31 = 1 when the bitangent is `cross(n, t)`, 0 when it is `-cross(n, t)` |
| 20 | u16[2] | uv on the page, unorm16 (`uv = v / 65535`), already inside the texture's tile with a half-texel inset |
| 24 | u8[4] | vertex colour RGBA (opaque white when the source shape has none) |

### Cluster (40 bytes)

| Offset | Type | Field |
|---|---|---|
| 0 | u32 | first_index: its `3 * 64` indices start here (always `3 * 64 * cluster number`) |
| 4 | u32 | first_vertex of its mesh |
| 8 | u32 | mesh |
| 12 | u16 | page (`MPPG` index) |
| 14 | u8 | triangles: real ones (1..64); the rest of the 64 are degenerate (all three corners the same vertex) |
| 15 | u8 | flags, 0 |
| 16 | f32[3] | AABB min, model space |
| 28 | f32[3] | AABB max |

A mesh's clusters are contiguous, grouped by page, and within a page ordered along a Morton curve
of the triangle centroids, so each cluster is spatially compact (good AABBs for culling).

### How models are merged

Each `TMSH` model is loaded with node transforms applied; every shape whose UVs leave one texture
repeat is re-cut along integer UV lines (the object LOD ReUV), its texture placed on a page tile
(largest source mip that fits `tile_cap`, default 512 px), its UVs remapped into the tile, and
all shapes of the model merged into one mesh (one alpha mode: alpha test at 128 on every page).
Shapes without a texture are dropped.

## 7b. Dynamic LOD (`LFDY`, `<World>.dyn.bin`, since 1.7)

Replaces DynDOLOD.esp's stand-in references, DynDOLOD.esm's large-reference markers and the
`DynDOLOD_NG_<World>.txt` data for LODForge Runtime (M5). One file per worldspace that has dynamic items,
child-world copies, an underside or large references; no season files (seasonal models are a
chunk). Written by `build --runtime lodforge` next to the other files. No plugin records: the
runtime draws every item itself through the pack/instance path (or a NIF clone for animated and
glow models) and reads enable states of the originals from the game.

Same container, `magic = "LFDY"`, `record_size = 64`. One section per cell `(x, y)` = the
cell of the item's position (`floor(p / 4096)`), `level = 0`, records sorted by `hash`.

Record (64 bytes), one per original reference that gets dynamic LOD (or child-world copy):

| Offset | Type | Field |
|---|---|---|
| 0 | f32[3] | position (world) |
| 12 | u16[3] | ax, ay, az (angle encoding of the reference's `DATA` rotation) |
| 18 | f16 | scale |
| 20 | u16 | plugin (`PLUG` index of the original reference) |
| 22 | u16 | parent_plugin (`PLUG` index of the enable parent; 0xFFFF = none) |
| 24 | u32 | form (local form id of the original) |
| 28 | u32 | parent_form (local form id of the enable parent; 0 = none). The generator resolves chains: this is the top of the original's enable-parent chain, `opposite` is the chain's combined inversion |
| 32 | u32 | model (`DMDL` index) |
| 36 | u32 | flags, below |
| 40 | u32 | hash (`ref_hash` of the original) |
| 44 | u8 | destruction_stage (0xFF = unknown / none; LODForge writes 0xFF in 1.7) |
| 45 | u8 | destruction_type (0 when unknown) |
| 46 | u16 | impostor (`tree` items): the worldspace's impostor type index + 1 of the base (`impostors.json`, = `TTYP` index), 0 = none. Lets the runtime draw an impostor for a tree with no `.trees.bin` record (parent copies: trees inside a child's bounds stay in the parent's `.bto`) |
| 48 | i16[2] | cell of the original (its `CELL` grid; for persistent references the cell their position is in) |
| 52 | u16 | base_plugin (`PLUG` index of the base the item shows, after season-independent swaps) |
| 54 | u16 | direct_parent_plugin (`PLUG` index of the direct enable parent when it differs from `parent` (the chain has more links); 0xFFFF otherwise) |
| 56 | u32 | base_form |
| 60 | u32 | direct_parent_form (local form id of that direct parent; 0 = none). Its own opposite flag is bit 16 |

Flags:

| Bits | Meaning |
|---|---|
| 0-1 | grid: 0 NearGrid, 1 FarGrid, 2 NeverFade (the generator has already applied "only large refs stay on FarGrid") |
| 2 | large: the original is a large reference |
| 3 | opposite: shown when the parent is *disabled* |
| 4 | initially_enabled: startup state of the original (with its parent chain) when neither is in memory |
| 5 | replace: the original is to be disabled and the item drawn instead, also inside the loaded cells (it is listed in `DDIS` as well) |
| 6 | persistent: the original is a persistent reference |
| 7 | door: base is a `DOOR` (open state follows the original) |
| 8 | full: the model is the full model, not an LOD model |
| 9 | animated: a `_dyndolod_lod` model; draw a NIF clone with its controllers, not the pack mesh |
| 10 | glow: the model is a glow window model (`glow_lod` in the name); NIF clone with emissive |
| 11-12 | glow level `N` of `glow_lod_N` (0..2); 3 = not a glow level model |
| 13 | child_copy: a child-world reference copied into this world (the original lives in a child world). Drawn while the item's cell is attached in this world, and only when DynDOLOD.esm is not loaded (`--runtime-no-dyndolod-plugins`): DynDOLOD.esm holds a `<plugin>&<id>_DynDOLOD_CHILD` reference of the same LOD model at the same place, so drawing the item as well z-fights. Beyond the loaded cells its LOD is in the `.bto`. Grid bits are 0 and no parent is set |
| 14 | in_child_worlds: also shown while the player is in a child world that uses this world's LOD |
| 15 | from_child_world: the item was produced for a child world's own dynamic LOD |
| 16 | direct_opposite: the direct parent's own XESP opposite flag |
| 17 | parent_copy: a parent-world reference in a `<Child>.dyn.bin` (see "Child worldspaces" below) |
| 18 | tree: the base is a tree (`TREE`, or a `STAT` with tree LOD); when `DMDL` slot 0 has no mesh (billboard LOD4), draw the impostor type at offset 46 (or the parent's `.trees.bin` record of the same reference) |
| 19 | twin: a `parent_copy` duplicating a child-world reference (same model and place, or a known pair); the twin is in the direct parent fields (54, 60). Hide the item while the twin's 3D is loaded |
| 20 | parent_instanced: a `parent_copy` outside the child's bounds whose reference the parent's `.statics.bin` also instances (same `hash` = the records' `ref_hash`). Its instanced levels are left out of the `DMDL` slots; with none left the item draws nothing itself and is there for its base (the runtime shows the base's full model near the player and hides the parent's instances of that hash meanwhile) |
| 21-31 | reserved, 0 |

Meta chunks (besides `WRLD`, `PLUG`, `PARM`, `BTOK`):

**`DHDR`**: `u16 world_plugin`, `u16 reserved`, `u32 world_form` (the worldspace record),
`i16 sw_x`, `i16 sw_y` (LOD origin cell, lodsettings), `u8 near_grid`, `u8 far_grid` (defaults,
odd diameters in cells), `u16 flags` (bit 0: every eligible large reference was instanced, so a large
reference missing from `.statics.bin` is in the `.bto` or has no LOD; off in outputs that the removed
`runtime-dyn` upgrade command brought to 1.7, whose large references keep the earlier routing), `f32 glow_multiple`, `str lod_world` (EditorID whose LOD
this world uses; the world itself for a main world).

**`DMDL`** (models): `u32 count`, then per entry: `u32 flags` (bit 0 full model, bit 1 animated,
bit 2 glow), `u32 pack[4]` (meshes in `StaticMeshes.bin`: 0 the dynamic model itself, 1-3 the LOD4,
LOD8, LOD16 models of the item's rule; 0xFFFFFFFF none; animated and glow models have no pack mesh
in slot 0), `f32 bounds[6]` (model space AABB of the dynamic model; zeros when unknown),
`str model`, `str lod4`, `str lod8`, `str lod16` (Data-relative, lower case, `""` = none).

**`DMVT`** (model draw variants, present when some entry has one): `u32 count` (= `DMDL` count),
then per entry, for each of the 4 slots: `u16 n` + `n` x (`str diffuse`, `str normal`) (the
textures of the slot model's parts, as `MTEX`; `n = 0`: its own) and `u16 m` + `m` x `u8` (per
part LOD material class with bit 7 = whitened, as `MCLS`; `m = 0`: all plain). The slot's pack
mesh is built for exactly this variant (and shared with a statics entry of the same variant).

**`DSEA`** (seasonal models, present when some item changes model in a season): `u32 seasons`, per
season `str code` (`SPR`...), `u32 n`, then `n` x (`u16 plugin`, `u16 reserved`, `u32 form`,
`u32 model`): the `DMDL` entry the item of that original uses in that season.

**`DRST`** (reset list, F6), **`DDIS`** (disabled list, F7), **`DBAS`** (bases that need Has Distant
LOD, F8), **`DMIG`** (migration large references, since 1.7): each `u32 n`, then `n` x (`u16 plugin`, `u16 reserved`, `u32 form`).
- `DRST`: persistent references with the Is Full LOD flag whose LOD this build provides (object,
  tree or dynamic LOD). DynDOLOD.esp overrides them without the flag; without that plugin the
  runtime clears the flag (`0x10000`) when the form loads, and resets them (F6).
- `DDIS`: originals of `replace` items, to be disabled.
- `DMIG` (migration large references): the persistent large references DynDOLOD's large-reference
  workaround toggles, i.e. the `plugin;id` entries of `[Markers]` in `DynDOLOD_NG_<World>.txt`
  (this world and its child worlds with their own LOD, all cells merged, sorted, no duplicates);
  empty when the workarounds are off. Used once to re-enable what an old DynDOLOD save left
  disabled; written whether or not DynDOLOD.esp is.
- `DBAS`: bases of this worldspace's LOD references that lack Has Distant LOD (`0x8000`); the
  runtime sets the flag at data load (F8). (DynDOLOD's `[Bases]` list holds the same set when its
  DLL handles it.)

**`DCHW`** (child worlds of this world, F17): `u32 n`, per entry: `u16 plugin`, `u16 flags` (bit 0
uses this world's LOD (parent "use LOD data"), bit 1 has bounds, bit 2 uses this world's land), `u32 form`, `i16 bounds[4]`
(SW x, SW y, NE x, NE y in cells; zeros without), `str editor_id`.

**`DUND`** (terrain underside, F16): `str model`, `f32 height` (the mesh sits at z = -height),
`u32 n`, `n` x (`u16 plugin`, `u16 reserved`, `u32 form`): the worlds it shows in.

**`DLRG`** (large references, see below): `u32 cells`, per cell `i16 x`, `i16 y`, `u32 n`, then `n`
x 32 bytes: `u16 plugin`, `u16 lod` (bit 0-2: merged into the `.bto` at LOD4/8/16; bit 3-5:
instanced in `.statics.bin` at LOD4/8/16; bit 6: a dynamic item in this file; bit 7: persistent;
bit 8: initially disabled or behind an enable parent), `u32 form`, `f32 bounds[6]` (world AABB of
the reference's base bounds under its transform).

### Child worldspaces (parent copies, grass)

A child worldspace that uses its parent's LOD (a walled city: `WhiterunWorld`, `RiftenWorld`,
`WindhelmWorld`, `SolitudeWorld` on cs-base) gets its own `<Child>.dyn.bin`, holding only
`parent_copy` items. The engine hides the parent's LOD in the child's cells, so without these the
strip inside the child's bounds but outside its walls (stables, farms, outer walls, nearby trees)
is empty. The items are the parent's LOD references (default-season export lines with an LOD4,
LOD8 or LOD16 model) whose cell lies inside the child's `DCHW` bounds **or in any cell the child
worldspace has** (mods add child cells far beyond the configured bounds: WhiterunWorld has 113
cells, 93 of them outside `4,-3,7,1`; the engine hides the parent's `.bto` in all of them).
Outside the bounds the runtime still draws the parent's own instances (`.statics.bin`) and
impostors (`.trees.bin`) itself, so a copy there carries only the levels merged into the parent's
`.bto` (the other `DMDL` slots are empty) and no tree the `.trees.bin` draws; it has flag 20
`parent_instanced` when some of its levels are the parent's instances, and is written even when
all are (no `DMDL` slots left), so the runtime knows the base. Except the parent's
dynamic items already flagged `in_child_worlds` (drawn from the parent's file). Among them:
- **child content copied into the parent** (the city's own references, as LOD in the parent):
  the item's original is the child reference itself, so the usual rule (hidden while the
  original's 3D is loaded) shows its LOD only where the city's own cells are not loaded;
- **twins** (`twin` flag): parent references that duplicate a child reference (the parent side
  of a known pair in `DynDOLOD_SSE_ChildworldMatches.txt`, or the same model, position / 100 and
  scale, DynDOLOD's reference key; city walls, towers, Tamriel's stand-ins of city buildings).
  The twin is in the direct parent fields; the item is hidden while the twin's 3D is loaded;
- everything else (stables, farms, outer walls, rocks, trees) is only in the parent and always
  shown in the child world (until its own original loads, which a parent reference never does
  there).

Each item is `parent_copy` (+ `tree`, `large`, `twin` where they apply), grid NearGrid,
initially enabled, no enable parent; `DMDL` slot 0 is its LOD4 model (empty for a billboard),
slots 1-3 its LOD4/8/16 pack meshes, and `DMVT` carries the textures and snow/ash classes the
object LOD would draw it with (AltTextures, snow shader, VC whitening), so the pack meshes match
the `.bto` (a rock with a PBR AltTextures entry is not drawn with its plain LOD texture). Trees
carry their impostor type (offset 46). The file's `DHDR.lod_world` is the parent; `PARM` has
`parent_copies_of=<parent>` and `bounds=x0,y0,x1,y1`. The runtime draws them while the player is
in that child world, at the LOD level the distance asks for.

Far grass: a child worldspace with `DCHW` bit 2 shares the parent's land, so its grass is the
parent's. NGIO writes no grass cache for such children and LODForge writes no `.lfg` for them:
draw the parent's `.lfg` (`DHDR.lod_world`) in the child worldspace as in the parent.

### Large references

Every large reference of the worldspace (the `RNAM` of the winning `WRLD`), grouped by its large
reference cell, with where its LOD lives. With this the runtime owns the hand-off without
DynDOLOD.esm markers: instanced and dynamic LOD of a large reference is hidden by the runtime
while the reference's 3D is loaded; merged `.bto` LOD stays with the engine. In runtime mode
every eligible large reference (plain/snow/ash material, not a glow or billboard model) is
instanced in `.statics.bin` whatever `min_copies` says (`build --runtime-no-large-refs` turns
this off), so bits 0-2 are rare. "Merged" means the export has a model at that level and the
reference is not instanced there.

### DynDOLOD plugins in runtime mode

`build --runtime lodforge` still writes DynDOLOD.esm, DynDOLOD.esp and `DynDOLOD_Data` by
default, next to the `.dyn.bin` files. `--runtime-no-dyndolod-plugins` leaves them out (Occlusion.esp
is still written) for a runtime that draws everything from the `.dyn.bin` files; use it once the
plugin covers dynamic LOD, the lists and large references.

### Build token (`BTOK`, all files since 1.7) and `Build.txt`

`BTOK`: `str token` (32 characters, digits and upper-case letters; one per output folder, kept
from the `Build.txt` an earlier build left in that folder, else new; independent of the DynDOLOD plugins' token). `SKSE\Plugins\LODForgeRuntime\Build.txt` holds
`key=value` lines: `token`, `format=1.7`, `generator`, `worlds=<EditorID>,...` (worlds with a
`.dyn.bin`). The runtime compares every file's `BTOK` with `Build.txt` (refuse the file on a
mismatch) and stores the token in its co-save; a different token on load means the LOD data
changed since the save (reset lists rerun, disabled originals re-applied).

**Impostor type indices and the token.** Types are referenced by index (`.trees.bin` records,
`.dyn.bin` offset 46), so an impostor set whose type list changes (a re-bake that adds, drops or
reorders types) invalidates every file that holds such an index. Rules:
- A `.dyn.bin` with `tree` items records the type list it was built against in `PARM` as
  `impostor_set=<hex>`: FNV-1a 32 of `name|CRC32\n` per type of `impostors.json` (model CRC as 8
  upper-case hex digits), in order. The same fingerprint over a `.trees.bin` `TTYP` (name,
  `model_crc32`) describes that file's list.
- A fast path that changes a type list must not keep the old token: `runtime-trees` compares each
  world's list before and after; when one changed it issues a new token, retypes every `.dyn.bin`
  tree item from its own base (`base_plugin`/`base_form`) against the new `impostors.json`,
  stamps the new token into every runtime file and rewrites `Build.txt`
  (`runtime-retype` does that step alone). A full build writes everything with one token anyway.
- `runtime-check --types` validates an output: every offset-46 type must hold the item's base
  in `impostors.json`, and `impostor_set` must match the current list.

## 7c. Occlusion heightfield (`LFHF`, `<World>.hf.bin`, since 1.7 of 2026-10-27)

A conservative terrain heightfield per worldspace for the LODForge Runtime's occlusion culling
(`lodforge runtime-heightfield`, also written by `build --runtime lodforge` after each world's
terrain meshes). The plugin draws it as one depth-only grid around the camera into its terrain
depth target and builds the Hi-Z pyramid from that, instead of replaying every landscape draw of
the engine (1,200+ a frame at long terrain LOD block distances: 4 ms of frame time at Whiterun,
2026-10-27). Not a container file (section 3): a fixed little-endian header and one `i16` array.

| offset | type | field |
|---|---|---|
| 0 | char[4] | `LFHF` |
| 4 | u16 | version (1) |
| 6 | u16 | spacing in LAND grid steps of 128 units (2 = 256 units) |
| 8 | i32 | `x0`: cell x of sample column 0 |
| 12 | i32 | `y0`: cell y of sample row 0 |
| 16 | u32 | `nx` samples per row |
| 20 | u32 | `ny` rows |
| 24 | f32 | `unit`: game units per stored step (2.0) |
| 28 | f32 | `margin`: units every sample was lowered by |
| 32 | u32 | flags (0) |
| 36 | u32 | byte offset of the samples |
| 40 | u8 len + bytes | worldspace editor id |
| | u8 len + bytes | build token (`BTOK` / `Build.txt`) |
| | pad to 4 | |
| samples | i16[nx * ny] | row-major from the south-west; `height = v * unit`; `-32768` = no terrain (a hole) |

Sample `(i, j)` sits at world `(x0 * 4096 + i * spacing * 128, y0 * 4096 + j * spacing * 128)`.
Its value is the lowest LAND height within `spacing` grid steps of it (a 5 x 5 window of the
128-unit heights at spacing 2), minus `margin` (48 units by default), so a grid interpolating the
samples never rises above the real terrain nor above the terrain LOD meshes made from the same
heights; their simplification error is what the margin covers. Any point of the window whose
owner cell has no LAND makes the sample a hole. A mismatched token only warns in the plugin (the
terrain of a worldspace rarely changes between builds).

## 8. Test vectors

```
fmix32(0)                          = 0x00000000
fmix32(1)                          = 0x514E28B7
fnv1a32("")                        = 0x811C9DC5
fnv1a32("skyrim.esm")              = 0xE330F2F3
ref_hash("Skyrim.esm", 0x012345)   = 0x997DE556   (plugin name case does not matter)
grass_hash(-3, 7, 100, 200)        = 0x6D7E02AF
angle(pi) = 0x8000, angle(-pi/2) = 0xC000, angle(2*pi) = 0
q(4096*3 + 100.5) in cell 3        = 1608
q(-1.0) in cell -1                 = 65520
```

`crates/instances/src/hash.rs` pins these; `crates/instances/src/tests.rs` pins a complete small
trees file byte for byte (`golden_trees_bytes`) and the `write -> read` round trip of all three
kinds, raw and zstd.

## 9. Sizes and limits

- Tamriel on skyrim-cs-base (measured, zstd 3): 93,544 trees -> 2.31 MB; 46,006 3D tree LOD
  instances -> 1.21 MB; 29.7 M grass instances -> 236 MB (297 MB raw). Measured 2026-10-24.
- Limits: 65,535 tree types / meshes / grass types per file, 255 grass types per cell, 2^32 - 1
  records per section, cell coordinates in i16.

## History

- **1.7, text of 2026-11-21 (no format change)**: this document now describes parts of the 1.7
  files that the writer and the runtime already had and the text lacked: the grass record's
  shade byte (`record_size` 11), the `MSNO` and `NEAR` chunks of statics files, the `MPSN` and
  `MPRM` chunks and page class 5 of mesh packs, and the order of `PLUG` (first use, not load
  order). They were added without raising the minor version, which section 2 asks for; files
  with and without them both carry 1.7, and a reader tells them apart by `record_size` and by
  which chunks are present. Writers also refuse a file whose counts or strings do not fit their
  16-bit fields (more than 65,535 `MESH` entries, a `str` longer than 65,535 bytes) instead of
  writing it wrong.


- **1.7, 2026-10-27 (generator only, no format change)**: floating child-world copies (small
  models standing on pieces without LOD, like Whiterun's brazier bowls) are left out of the
  export, the statics and DynDOLOD.esm alike (section 6; `build --child-keep-floating` keeps
  them, as DynDOLOD does).
- **1.7, 2026-10-27 (generator only, no format change)**: `.statics.bin` names child-world
  copies by their `_DynDOLOD_CHILD` reference in DynDOLOD.esm (section 6) instead of writing
  them as synthetic instances; the ids match the plugin the build writes or, without the plugin
  stage, the DynDOLOD.esm already in the output.
- **1.7, 2026-10-27**: `<World>.hf.bin` (`LFHF`, section 7c): the occlusion heightfield per
  worldspace, written by `build --runtime lodforge` and `runtime-heightfield`. Its own header
  version; no container chunk changed, so the container minor and `Build.txt` stay 1.7.
- **1.7** (2026-10-24, extended the same evening: `<Child>.dyn.bin` parent copies, flags 17-18, `DCHW` bit 2): `<World>.dyn.bin` (`LFDY`, section 7b): dynamic LOD items, models with
  pack meshes in `StaticMeshes.bin`, seasonal models, reset / disabled / base lists, child worlds,
  underside and large references (`DLRG`); `BTOK` build token chunk in every file and
  `Build.txt`; every eligible large reference is instanced in runtime mode. Additive.

- **1.6** (2026-10-24): `GrassMeshes.bin` (three tiers per grass type) and the `GMPK` chunk in
  `.lfg` (tier meshes, mean albedo, height). Additive.
- **1.5** (2026-10-24): snow/ash references in the static pack: `MCLS` per-part classes, page
  class in `MPPG` (former reserved byte); opaque shapes get alpha-255 tiles. Additive.
- **1.4** (2026-10-24): static mesh pack `StaticMeshes.bin`; statics files instance repeated object
  LOD models per worldspace (`min_copies`, default 8), large references and AltTextures variants
  included; new `MESH` flag bit 3, `MTEX` and `SMPK` chunks. Additive.
- **1.3** (2026-10-24): `TreeMeshes.bin` (`LFMP`, section 7a): the near-tier models merged onto
  shared atlas pages and cut into 64-triangle clusters; `TMPK` chunk in trees files. Additive.
- **1.2** (2026-10-24): new `TMSH` chunk in trees files (the near-tier LOD4 tree mesh per type);
  `TTYP.lod4` is the most used 3D model of the type; runtime trees are no longer written to
  `.statics.bin` by default. Purely additive for readers of 1.1.
- **1.1** (2026-10-24): `TTYP` is the worldspace's impostor type list (impostors.json order, name,
  model, model_crc32, bounds, references, base list; section 3.2) and a record's `type` is the
  impostor type index. This changed the layout of an existing chunk, which section 2 reserves for
  a major bump; it was made a minor bump because no 1.0 file was released and the one reader
  (LODForge Runtime) handles both. Readers tell them apart by `minor`.
- **1.0** (2026-10-24): first version; `TTYP` had one entry per base (base_plugin u16, flags u16,
  base_form u32, model_crc32 u32, bounds i16[6], references u32, model str, lod4 str).
