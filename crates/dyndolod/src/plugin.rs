//! Writing Skyrim SE plugins (DynDOLOD.esm/.esp, Occlusion.esp): records are built and copied in
//! load-order form-id space and translated to the new plugin's master list when written.
//!
//! Copied overrides (WRLD, CELL) have their form-id subrecords translated through a small schema;
//! other subrecords are copied verbatim.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use lodforge_esp::record::FLAG_COMPRESSED;
use lodforge_esp::{Entries, Entry, LoadOrder, RecordRef, fields};

/// A subrecord whose data holds form ids at the given positions.
enum Ids {
    /// One form id at offset 0.
    One,
    /// A list of form ids filling the subrecord.
    List,
    /// One form id at this offset.
    At(usize),
    /// WRLD RNAM: y i16, x i16, count u32, count x (form id, i16, i16).
    Rnam,
}

fn schema(record: &[u8; 4], field: &[u8; 4]) -> Option<Ids> {
    match (record, field) {
        (b"CELL", b"XCLR") => Some(Ids::List),
        (b"CELL", b"XCWT" | b"XOWN" | b"LTMP" | b"XLCN" | b"XEZN" | b"XCMO" | b"XCIM" | b"XCAS" | b"XCCM" | b"XILL") => Some(Ids::One),
        // LTMP: the worldspace's interior lighting template (xEdit `wbFormIDCk(LTMP, 'Interior Lighting', [LGTM])`).
        (b"WRLD", b"XLCN" | b"WNAM" | b"CNAM" | b"NAM2" | b"NAM3" | b"ZNAM" | b"XEZN" | b"INAM" | b"XLTW" | b"LTMP") => Some(Ids::One),
        (b"WRLD", b"RNAM") => Some(Ids::Rnam),
        (b"REFR", b"NAME" | b"XLRL" | b"XEMI" | b"XOWN" | b"XLCN" | b"XLIB" | b"XEZN" | b"XMBR" | b"XLTW" | b"INAM" | b"XCZC" | b"XATR") => Some(Ids::One),
        (b"REFR", b"XESP" | b"XTEL" | b"XNDP" | b"XPWR") => Some(Ids::At(0)),
        (b"REFR", b"XLOC") => Some(Ids::At(4)),
        (b"REFR", b"XLKR" | b"XLRT" | b"XPOD" | b"XLRM") => Some(Ids::List),
        (b"FLST", b"LNAM") => Some(Ids::One),
        (b"STAT", b"DNAM") => Some(Ids::At(4)),
        (b"ACTI", b"WNAM") => Some(Ids::One),
        _ => None,
    }
}

/// Subrecords of WRLD and CELL that hold no form id (xEdit's `wbDefinitionsTES5.pas`): with
/// [`schema`] they are the whole of what a copied WRLD or CELL override is known to carry. A
/// subrecord in neither is copied as stored, like these, but may hold a form id whose master
/// index is then the source plugin's: [`Rec::unclassified_fields`] names it for a warning.
const PLAIN_WRLD: &[&[u8; 4]] = &[
    b"EDID", b"MHDT", b"FULL", b"WCTR", b"PNAM", b"NAM4", b"DNAM", b"ICON", b"MODL", b"MODT", b"MNAM", b"ONAM", b"NAMA", b"DATA", b"NAM0", b"NAM9", b"NNAM", b"XNAM", b"TNAM", b"UNAM", b"XWEM", b"OFST", b"CLSZ",
];
const PLAIN_CELL: &[&[u8; 4]] = &[b"EDID", b"FULL", b"DATA", b"XCLC", b"XCLL", b"TVDT", b"MHDT", b"LNAM", b"XCLW", b"XNAM", b"XWCN", b"XWCS", b"XWCU", b"XRNK", b"XWEM"];

/// Form-id positions inside a subrecord.
fn id_offsets(record: &[u8; 4], field: &[u8; 4], data: &[u8]) -> Vec<usize> {
    match schema(record, field) {
        None => Vec::new(),
        Some(Ids::One) => if data.len() >= 4 { vec![0] } else { Vec::new() },
        Some(Ids::At(o)) => if data.len() >= o + 4 { vec![o] } else { Vec::new() },
        Some(Ids::List) => (0..data.len() / 4).map(|i| i * 4).collect(),
        Some(Ids::Rnam) => {
            if data.len() < 8 {
                return Vec::new();
            }
            let n = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
            (0..n).map(|k| 8 + k * 8).filter(|o| o + 4 <= data.len()).collect()
        }
    }
}

/// A record with its fields in load-order form-id space.
#[derive(Debug, Clone)]
pub struct Rec {
    pub sig: [u8; 4],
    pub flags: u32,
    /// Load-order form id (for new records: `NEW | object id`, see [`PluginBuilder::new_id`]).
    pub form_id: u32,
    pub fields: Vec<([u8; 4], Vec<u8>)>,
    /// Extra form-id positions (field index, byte offset) outside the schema, e.g. object
    /// properties inside VMAD.
    pub id_at: Vec<(usize, usize)>,
}

/// Marker for form ids of records the new plugin itself defines (`NEW | object id`).
pub const NEW: u32 = 0xFF00_0000;
/// Marker for form ids of records the companion master defines ([`PluginBuilder::companion`],
/// DynDOLOD.esm for DynDOLOD.esp): `COMPANION | object id`.
pub const COMPANION: u32 = 0xFD00_0000;

// The markers live in the form id's load-order byte, so they must not be a byte a loaded plugin
// can have: full plugins take 0x00 up to `MAX_FULL_PLUGINS - 1` and light plugins share 0xFE.
// That is why `lodforge_esp::LoadOrder` stops one full plugin short of the game's 254: byte 0xFD
// is `COMPANION` here (and `childworld::COPY_ID_BASE`, a different id space that never reaches a
// record). Lifting the cap needs form ids that carry their kind out of band.
const _: () = {
    let full_bytes = lodforge_esp::load_order::MAX_FULL_PLUGINS;
    assert!(COMPANION >> 24 >= full_bytes && COMPANION >> 24 != LIGHT_BYTE);
    assert!(NEW >> 24 >= full_bytes && NEW >> 24 != LIGHT_BYTE);
    assert!(NEW != COMPANION);
};

/// What a form id inside a record being built stands for. Records hold plain `u32` ids with
/// the kind in the load-order byte ([`NEW`], [`COMPANION`]); this is that byte read once, where
/// ids are classified, instead of the masks repeated.
///
/// A child-worldspace copy id ([`crate::childworld::COPY_ID_BASE`]) carries the byte of
/// [`COMPANION`]: it belongs to another id space (reference maps and the export, never a
/// record), so it is told apart by where it is used ([`crate::childworld::is_copy`]), not here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormKind {
    /// 0: no form.
    Null,
    /// A record of a loaded plugin (the load-order form id).
    Loaded(u32),
    /// A record the plugin being written defines (object id).
    New(u32),
    /// A record of the companion master (object id).
    Companion(u32),
}

impl FormKind {
    pub fn of(id: u32) -> FormKind {
        match id & !FULL_OBJECT_MASK {
            _ if id == 0 => FormKind::Null,
            NEW => FormKind::New(id & FULL_OBJECT_MASK),
            COMPANION => FormKind::Companion(id & FULL_OBJECT_MASK),
            _ => FormKind::Loaded(id),
        }
    }
}

/// Load-order byte of every light plugin's form ids (`FE LLL OOO`).
pub const LIGHT_BYTE: u32 = lodforge_esp::load_order::LIGHT_MOD_BYTE;
/// Object id of a full plugin's form id.
pub const FULL_OBJECT_MASK: u32 = 0x00FF_FFFF;
/// Object id of a light plugin's form id.
pub const LIGHT_OBJECT_MASK: u32 = 0x0000_0FFF;

/// The object id of a load-order form id inside its defining plugin: 12 bits for a light
/// plugin's record, 24 bits otherwise.
pub fn local_id(form_id: u32) -> u32 {
    LoadOrder::local_id(form_id)
}

/// The exterior cell of a world position.
pub fn cell_of(position: [f32; 3]) -> (i32, i32) {
    ((position[0] / 4096.0).floor() as i32, (position[1] / 4096.0).floor() as i32)
}

/// A plugin file name as DynDOLOD's EditorIDs spell it: lower case, letters and digits only
/// (`JKs Skyrim.esp` -> `jksskyrimesp`).
pub fn plugin_tag(plugin: &str) -> String {
    plugin.to_ascii_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect()
}

impl Rec {
    pub fn new(sig: &[u8; 4], flags: u32, form_id: u32) -> Rec {
        Rec { sig: *sig, flags, form_id, fields: Vec::new(), id_at: Vec::new() }
    }

    pub fn field(mut self, sig: &[u8; 4], data: impl Into<Vec<u8>>) -> Rec {
        self.fields.push((*sig, data.into()));
        self
    }

    /// A field with load-order form ids at the given byte offsets.
    pub fn field_ids(mut self, sig: &[u8; 4], data: impl Into<Vec<u8>>, offsets: &[usize]) -> Rec {
        let i = self.fields.len();
        self.fields.push((*sig, data.into()));
        self.id_at.extend(offsets.iter().map(|&o| (i, o)));
        self
    }

    /// Form-id offsets of field `i`: the schema's plus the explicit ones.
    fn offsets(&self, i: usize) -> Vec<usize> {
        let (s, d) = &self.fields[i];
        let mut v = id_offsets(&self.sig, s, d);
        v.extend(self.id_at.iter().filter(|(f, o)| *f == i && o + 4 <= d.len()).map(|(_, o)| *o));
        v
    }

    /// Copies a winning record of the load order, form ids translated to load-order ids.
    pub fn copy(lo: &LoadOrder, at: RecordRef) -> Option<Rec> {
        let lp = lo.plugins.get(usize::from(at.plugin))?;
        let r = lp.record_at(at.offset).ok()?;
        let data = r.data().ok()?;
        // The compressed flag is kept: xEdit writes a copied override compressed when its source
        // record was (golden Occlusion.esp: 6,047 of 6,285 CELLs, exactly the compressed sources).
        let mut rec = Rec { sig: r.sig.0, flags: r.flags, form_id: lp.global_form_id(r.form_id)?, fields: Vec::new(), id_at: Vec::new() };
        for f in fields(&data) {
            let mut d = f.data.to_vec();
            for o in id_offsets(&rec.sig, &f.sig.0, &d) {
                let local = u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
                let global = if local == 0 { 0 } else { lp.global_form_id(local).unwrap_or(0) };
                d[o..o + 4].copy_from_slice(&global.to_le_bytes());
            }
            rec.fields.push((f.sig.0, d));
        }
        Some(rec)
    }

    /// Subrecords of a WRLD or CELL record that are neither in the form-id table nor known to
    /// hold no form id, in record order (each once). Empty for other record types and for
    /// every record made of known subrecords. The record is written the same either way.
    pub fn unclassified_fields(&self) -> Vec<[u8; 4]> {
        let plain = match &self.sig {
            b"WRLD" => PLAIN_WRLD,
            b"CELL" => PLAIN_CELL,
            _ => return Vec::new(),
        };
        let mut out: Vec<[u8; 4]> = Vec::new();
        for (s, _) in &self.fields {
            if !plain.contains(&s) && schema(&self.sig, s).is_none() && !out.contains(s) {
                out.push(*s);
            }
        }
        out
    }

    /// Whether a copied REFR can be written as an override: every subrecord is either free of
    /// form ids or has its form ids in the schema (no scripts, no unknown subrecords).
    pub fn copyable_ref(&self) -> bool {
        const PLAIN: &[&[u8; 4]] = &[
            b"EDID", b"DATA", b"XSCL", b"XPRM", b"XRDS", b"XMRK", b"FNAM", b"FULL", b"TNAM", b"XRGB", b"XRGD", b"XHTW", b"XFVC", b"XCNT", b"XACT", b"XLIG", b"XALP", b"XTRI", b"XLOD", b"XMBO", b"XRNK", b"XIS2",
            b"XCHG", b"XHLT", b"XOCP", b"XORD", b"XLCM",
        ];
        &self.sig == b"REFR" && self.fields.iter().all(|(s, _)| PLAIN.contains(&s) || schema(&self.sig, s).is_some())
    }

    /// Whether writing this record would make a plugin that does not load as a master
    /// ([`lodforge_esp::LoadedPlugin::loads_as_master`]) a master of the plugin holding it: the
    /// record overrides, or refers to, a form such a plugin defines. DynDOLOD.esm may hold no
    /// such record; it goes into DynDOLOD.esp.
    pub fn needs_plain_master(&self, lo: &LoadOrder) -> bool {
        self.referenced().any(|id| match FormKind::of(id) {
            FormKind::Loaded(id) => lo.owner(id).is_some_and(|i| !lo.plugins[i].loads_as_master()),
            _ => false,
        })
    }

    /// Load-order form ids this record refers to (header and schema fields).
    fn referenced(&self) -> impl Iterator<Item = u32> + '_ {
        std::iter::once(self.form_id).chain((0..self.fields.len()).flat_map(move |i| {
            let d = &self.fields[i].1;
            self.offsets(i).into_iter().map(move |o| u32::from_le_bytes(d[o..o + 4].try_into().unwrap()))
        }))
    }
}

/// Exterior cell with its override record and temporary children.
#[derive(Debug, Clone)]
pub struct CellContent {
    pub grid: (i32, i32),
    pub cell: Rec,
    pub temporary: Vec<Rec>,
}

/// A worldspace override with its persistent cell and exterior cells.
#[derive(Debug, Clone)]
pub struct WorldContent {
    pub world: Rec,
    pub persistent_cell: Option<Rec>,
    pub persistent: Vec<Rec>,
    pub cells: Vec<CellContent>,
}

#[derive(Debug, Clone, Default)]
pub struct PluginBuilder {
    pub esm: bool,
    pub esl: bool,
    pub author: String,
    pub description: String,
    /// HEDR version (1.71 lets new form ids start below 0x800 on new runtimes).
    pub version: f32,
    /// Top-level groups by signature (records in insertion order).
    pub top: BTreeMap<[u8; 4], Vec<Rec>>,
    pub top_order: Vec<[u8; 4]>,
    pub worlds: Vec<WorldContent>,
    pub next_object_id: u32,
    /// TES4 INCC (interior cell count) written after the masters when set.
    pub incc: Option<u32>,
    /// Object ids of an earlier build by record key, handed out by [`PluginBuilder::keyed_id`].
    pub reuse: HashMap<String, VecDeque<u32>>,
    /// A master that is not in the load order yet (built alongside, e.g. DynDOLOD.esm), referred
    /// to with [`COMPANION`] ids; listed after the load-order masters with the master flag.
    pub companion: Option<String>,
}

/// Key under which a new record keeps its form id across rebuilds: signature, EditorID and model
/// (MODL for base records; none for REFRs, whose base may sit in DynDOLOD.esm), case-insensitive.
pub fn record_key(sig: &[u8; 4], editor_id: &str, model: &str) -> String {
    format!("{}|{}|{}", String::from_utf8_lossy(sig), editor_id.to_ascii_lowercase(), model.to_ascii_lowercase())
}

/// The new records of an earlier build of a plugin, for rolling updates: DynDOLOD loads the next
/// object id from the old plugin ("Loading %s next object ID from %s for rolling updates") so
/// existing form ids, and the saves that store them, stay valid.
#[derive(Debug, Default, Clone)]
pub struct Previous {
    /// Object ids by [`record_key`], in file order.
    pub ids: HashMap<String, VecDeque<u32>>,
    /// HEDR next object id (at least one past the highest new record).
    pub next_object_id: u32,
    /// CNAM.
    pub author: String,
    /// EditorID of KYWD 0x910 (the run token).
    pub token: Option<String>,
    /// New records with an EditorID.
    pub records: usize,
}

/// (signature, object id, EditorID, MODL)
type PrevRecord = ([u8; 4], u32, String, String);

impl Previous {
    /// Reads what it can: a group or record the file cuts short, or a record that does not
    /// decompress, ends or skips that part without a word. Use [`Previous::read_checked`] where
    /// a partial id map must not pass for a whole one.
    pub fn read(bytes: &[u8]) -> Option<Previous> {
        Previous::read_with_damage(bytes).map(|(prev, _)| prev)
    }

    /// As [`Previous::read`], but a damaged plugin is an error (what is wrong and where), not a
    /// shorter id map: records behind the damage would otherwise get new form ids on the next
    /// build, which rolling updates exist to prevent.
    pub fn read_checked(bytes: &[u8]) -> Result<Previous, String> {
        match Previous::read_with_damage(bytes) {
            None => Err("not a plugin (no TES4 header)".into()),
            Some((_, Some(damage))) => Err(damage),
            Some((prev, None)) => Ok(prev),
        }
    }

    /// The records that could be read and the first damage found, if any.
    fn read_with_damage(bytes: &[u8]) -> Option<(Previous, Option<String>)> {
        if bytes.len() < 24 || &bytes[..4] != b"TES4" {
            return None;
        }
        let size = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
        let body = bytes.get(24 + size..)?;
        let mut prev = Previous::default();
        let mut masters = 0u32;
        for f in fields(&bytes[24..24 + size]) {
            match &f.sig.0 {
                b"HEDR" if f.data.len() >= 12 => prev.next_object_id = u32::from_le_bytes(f.data[8..12].try_into().ok()?),
                b"CNAM" => prev.author = f.zstring(),
                b"MAST" => masters += 1,
                _ => {}
            }
        }
        fn walk(es: Entries<'_>, masters: u32, out: &mut Vec<PrevRecord>, damage: &mut Option<String>) {
            for e in es {
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        damage.get_or_insert_with(|| err.to_string());
                        continue;
                    }
                };
                match e {
                    Entry::Group(g) => walk(g.entries(), masters, out, damage),
                    Entry::Record(r) if r.form_id >> 24 == masters => {
                        let data = match r.data() {
                            Ok(data) => data,
                            Err(err) => {
                                damage.get_or_insert_with(|| err.to_string());
                                continue;
                            }
                        };
                        let (mut edid, mut modl) = (String::new(), String::new());
                        for f in fields(&data) {
                            match &f.sig.0 {
                                b"EDID" => edid = f.zstring(),
                                b"MODL" => modl = f.zstring(),
                                _ => {}
                            }
                        }
                        out.push((r.sig.0, r.form_id & FULL_OBJECT_MASK, edid, modl));
                    }
                    Entry::Record(_) => {}
                }
            }
        }
        let mut recs = Vec::new();
        let mut damage = None;
        walk(Entries::new(body, 24 + size), masters, &mut recs, &mut damage);
        for (sig, id, edid, modl) in &recs {
            if sig == b"KYWD" && *id == 0x910 {
                prev.token = Some(edid.clone()).filter(|t| !t.is_empty());
            }
            prev.next_object_id = prev.next_object_id.max(id + 1);
            if edid.is_empty() {
                continue;
            }
            // REFRs by EditorID alone: their base can sit in another plugin (DynDOLOD.esm).
            let model = if sig == b"REFR" { "" } else { modl.as_str() };
            prev.ids.entry(record_key(sig, edid, model)).or_default().push_back(*id);
            prev.records += 1;
        }
        Some((prev, damage))
    }
}

impl PluginBuilder {
    pub fn new(first_object_id: u32) -> PluginBuilder {
        PluginBuilder { version: 1.71, next_object_id: first_object_id, ..Default::default() }
    }

    /// A new form id of this plugin.
    pub fn new_id(&mut self) -> u32 {
        let id = NEW | self.next_object_id;
        self.next_object_id += 1;
        id
    }

    /// Continues an earlier build: its records keep their object ids ([`PluginBuilder::keyed_id`])
    /// and new records get ids from its next object id on.
    pub fn resume(&mut self, prev: &Previous) {
        self.next_object_id = self.next_object_id.max(prev.next_object_id);
        self.reuse = prev.ids.clone();
    }

    /// The earlier build's form id for the record with this [`record_key`], else a new one.
    pub fn keyed_id(&mut self, key: &str) -> u32 {
        match self.reuse.get_mut(key).and_then(VecDeque::pop_front) {
            Some(id) => NEW | id,
            None => self.new_id(),
        }
    }

    pub fn add(&mut self, rec: Rec) {
        if !self.top.contains_key(&rec.sig) {
            self.top_order.push(rec.sig);
        }
        self.top.entry(rec.sig).or_default().push(rec);
    }

    /// Warnings about the copied WRLD and CELL overrides of this plugin: one line per
    /// subrecord type that [`Rec::unclassified_fields`] names, with the number of records and
    /// the first record that has it (sorted; empty when every subrecord is known). Such a
    /// subrecord is copied as stored; if it holds a form id, that id keeps the source plugin's
    /// master index. Nothing is changed by asking: the plugin bytes are the same.
    pub fn copy_warnings(&self) -> Vec<String> {
        let mut seen: BTreeMap<([u8; 4], [u8; 4]), (usize, u32)> = BTreeMap::new();
        for r in self.all_records().filter(|r| FormKind::of(r.form_id) != FormKind::New(r.form_id & FULL_OBJECT_MASK)) {
            for s in r.unclassified_fields() {
                seen.entry((r.sig, s)).or_insert((0, r.form_id)).0 += 1;
            }
        }
        seen.into_iter()
            .map(|((sig, field), (count, first))| {
                format!("{} subrecord {} is not in the form-id table: copied as stored in {count} record(s), first {first:08X}", String::from_utf8_lossy(&sig), String::from_utf8_lossy(&field))
            })
            .collect()
    }

    /// Masters of the written plugin that do not load as masters, with the number of records
    /// that need each and the first one (load-order form id), in load order. Must be empty for
    /// an ESM-flagged plugin: LOOT will not sort a master that masters a plain plugin.
    pub fn plain_masters(&self, lo: &LoadOrder) -> Vec<(String, usize, u32)> {
        let mut out: BTreeMap<usize, (usize, u32)> = BTreeMap::new();
        for r in self.all_records() {
            let mut seen = BTreeSet::new();
            for id in r.referenced() {
                if let FormKind::Loaded(id) = FormKind::of(id)
                    && let Some(i) = lo.owner(id)
                    && !lo.plugins[i].loads_as_master()
                    && seen.insert(i)
                {
                    out.entry(i).or_insert((0, r.form_id)).0 += 1;
                }
            }
        }
        out.into_iter().map(|(i, (n, first))| (lo.plugins[i].plugin.name.clone(), n, first)).collect()
    }

    fn all_records(&self) -> impl Iterator<Item = &Rec> {
        self.top.values().flatten().chain(self.worlds.iter().flat_map(|w| {
            std::iter::once(&w.world).chain(w.persistent_cell.iter()).chain(w.persistent.iter()).chain(w.cells.iter().flat_map(|c| std::iter::once(&c.cell).chain(c.temporary.iter())))
        }))
    }

    /// Serialises the plugin. Masters are every load-order plugin a record refers to, in load
    /// order.
    pub fn write(&self, lo: &LoadOrder) -> Vec<u8> {
        let mut needed: BTreeSet<usize> = BTreeSet::new();
        let mut uses_companion = false;
        for r in self.all_records() {
            for id in r.referenced() {
                match FormKind::of(id) {
                    FormKind::Companion(_) => uses_companion = true,
                    FormKind::Loaded(id) => {
                        if let Some(i) = lo.owner(id) {
                            needed.insert(i);
                        }
                    }
                    FormKind::Null | FormKind::New(_) => {}
                }
            }
        }
        let masters: Vec<usize> = needed.into_iter().collect();
        let companion = self.companion.as_deref().filter(|_| uses_companion);
        // The companion master goes after the plugins that load as masters, as it loads.
        let companion_pos = masters.iter().take_while(|&&i| lo.plugins[i].loads_as_master()).count() as u32;
        let self_index = masters.len() as u32 + u32::from(companion.is_some());
        let pos: HashMap<usize, u32> = masters.iter().enumerate().map(|(k, &i)| (i, k as u32 + u32::from(companion.is_some() && k as u32 >= companion_pos))).collect();
        let local = |id: u32| -> u32 {
            match FormKind::of(id) {
                FormKind::Null => 0,
                FormKind::New(object) => (self_index << 24) | object,
                FormKind::Companion(object) => (companion_pos << 24) | object,
                FormKind::Loaded(id) => match lo.owner(id) {
                    Some(i) => (pos[&i] << 24) | local_id(id),
                    None => 0,
                },
            }
        };
        let rec_bytes = |r: &Rec| -> Vec<u8> {
            let mut data = Vec::new();
            for (i, (s, d)) in r.fields.iter().enumerate() {
                let mut d = d.clone();
                for o in r.offsets(i) {
                    let g = u32::from_le_bytes(d[o..o + 4].try_into().unwrap());
                    d[o..o + 4].copy_from_slice(&local(g).to_le_bytes());
                }
                field_bytes(&mut data, s, &d);
            }
            record_bytes(&r.sig, r.flags, local(r.form_id), &data)
        };
        let mut count = 0u32;
        let mut body = Vec::new();
        for sig in &self.top_order {
            let recs = &self.top[sig];
            let mut g = Vec::new();
            for r in recs {
                g.extend(rec_bytes(r));
                count += 1;
            }
            body.extend(group_bytes(*sig, 0, &g));
            count += 1;
        }
        if !self.worlds.is_empty() {
            let mut top = Vec::new();
            for w in &self.worlds {
                let world_start = top.len();
                top.extend(rec_bytes(&w.world));
                count += 1;
                let wid = local(w.world.form_id);
                let mut children = Vec::new();
                if let Some(pc) = &w.persistent_cell {
                    children.extend(rec_bytes(pc));
                    count += 1;
                    let pid = local(pc.form_id);
                    let mut refs = Vec::new();
                    for r in &w.persistent {
                        refs.extend(rec_bytes(r));
                        count += 1;
                    }
                    if !refs.is_empty() {
                        let persistent = group_bytes(pid.to_le_bytes(), 8, &refs);
                        children.extend(group_bytes(pid.to_le_bytes(), 6, &persistent));
                        count += 2;
                    }
                }
                // Exterior cells by block (32x32) and sub-block (8x8). Groups are ordered by their
                // label as xEdit writes them (x, then y, both as unsigned 16-bit), cells by their
                // form id in this plugin.
                let key = |(x, y): (i32, i32)| (x as u16, y as u16);
                let mut blocks: BTreeMap<(u16, u16), ((i32, i32), BTreeMap<(u16, u16), ((i32, i32), Vec<&CellContent>)>)> = BTreeMap::new();
                for c in &w.cells {
                    let b = (c.grid.0.div_euclid(32), c.grid.1.div_euclid(32));
                    let sb = (c.grid.0.div_euclid(8), c.grid.1.div_euclid(8));
                    blocks.entry(key(b)).or_insert_with(|| (b, BTreeMap::new())).1.entry(key(sb)).or_insert_with(|| (sb, Vec::new())).1.push(c);
                }
                for (_, (b, subs)) in blocks {
                    let mut bb = Vec::new();
                    for (_, (sb, mut cells)) in subs {
                        cells.sort_by_key(|c| local(c.cell.form_id));
                        let mut sbb = Vec::new();
                        for c in cells {
                            sbb.extend(rec_bytes(&c.cell));
                            count += 1;
                            if !c.temporary.is_empty() {
                                let cid = local(c.cell.form_id);
                                let mut t = Vec::new();
                                for r in &c.temporary {
                                    t.extend(rec_bytes(r));
                                    count += 1;
                                }
                                let temp = group_bytes(cid.to_le_bytes(), 9, &t);
                                sbb.extend(group_bytes(cid.to_le_bytes(), 6, &temp));
                                count += 2;
                            }
                        }
                        bb.extend(group_bytes(grid_label(sb), 5, &sbb));
                        count += 1;
                    }
                    children.extend(group_bytes(grid_label(b), 4, &bb));
                    count += 1;
                }
                top.extend(group_bytes(wid.to_le_bytes(), 1, &children));
                count += 1;
                fix_ofst(&mut top, world_start);
            }
            body.extend(group_bytes(*b"WRLD", 0, &top));
            count += 1;
        }
        // TES4 header.
        let mut h = Vec::new();
        let mut hedr = self.version.to_le_bytes().to_vec();
        hedr.extend_from_slice(&count.to_le_bytes());
        hedr.extend_from_slice(&self.next_object_id.to_le_bytes());
        field_bytes(&mut h, b"HEDR", &hedr);
        if !self.author.is_empty() {
            field_bytes(&mut h, b"CNAM", &zstring(&self.author));
        }
        if !self.description.is_empty() {
            field_bytes(&mut h, b"SNAM", &zstring(&self.description));
        }
        for (k, &i) in masters.iter().enumerate() {
            if k as u32 == companion_pos && let Some(c) = companion {
                field_bytes(&mut h, b"MAST", &zstring(c));
                field_bytes(&mut h, b"DATA", &0u64.to_le_bytes());
            }
            field_bytes(&mut h, b"MAST", &zstring(&lo.plugins[i].plugin.name));
            field_bytes(&mut h, b"DATA", &0u64.to_le_bytes());
        }
        if let Some(c) = companion && companion_pos as usize == masters.len() {
            field_bytes(&mut h, b"MAST", &zstring(c));
            field_bytes(&mut h, b"DATA", &0u64.to_le_bytes());
        }
        if self.esm {
            // Skyrim needs ONAM to apply temporary-reference overrides from a master.
            let overridden: BTreeSet<u32> = self.all_records()
                .filter(|r| r.form_id & 0xFF00_0000 != NEW && r.flags & lodforge_esp::record::FLAG_PERSISTENT == 0)
                .filter(|r| matches!(&r.sig, b"REFR" | b"ACHR" | b"LAND" | b"NAVM" | b"PGRE" | b"PMIS" | b"PARW" | b"PBEA" | b"PFLA" | b"PCON" | b"PBAR" | b"PHZD"))
                .map(|r| local(r.form_id))
                .collect();
            if !overridden.is_empty() {
                let ids: Vec<u8> = overridden.iter().flat_map(|id| id.to_le_bytes()).collect();
                field_bytes(&mut h, b"ONAM", &ids);
            }
        }
        if let Some(n) = self.incc {
            field_bytes(&mut h, b"INCC", &n.to_le_bytes());
        }
        let flags = u32::from(self.esm) | if self.esl { 0x200 } else { 0 };
        let mut out = record_bytes(b"TES4", flags, 0, &h);
        out.extend(body);
        out
    }
}

/// Rewrites a WRLD record's OFST (offset data) for this file, as xEdit does when saving: one u32
/// per cell of the NAM0..NAM9 rectangle (row-major from the south-west cell), the offset of that
/// cell's CELL record from the start of the WRLD record, 0 for cells not in the file. The WRLD
/// record starts at `top[start]` and its children group runs to the end of `top`.
///
/// The WRLD record may be compressed (a copied override keeps its source's flag) and its OFST may
/// be longer than 65,535 bytes (written behind an `XXXX` size): the field is read and patched in
/// the record's uncompressed data either way. For a compressed record the offsets depend on the
/// record's own compressed length, which depends on the offsets: the record is compressed again
/// until its length settles.
///
/// The table written is always the one computed for the record length written. Should the
/// length not settle within [`OFST_ROUNDS`] (not seen; lengths could in principle alternate), the
/// WRLD record is written uncompressed with its compressed flag cleared: an uncompressed record's
/// length does not depend on the table, and the game reads either form of a record (the flag is
/// per record, and uncompressed WRLD overrides are what most plugins hold).
fn fix_ofst(top: &mut Vec<u8>, start: usize) {
    fix_ofst_rounds(top, start, OFST_ROUNDS)
}

/// [`fix_ofst`] with the number of compression rounds to try (0: straight to the uncompressed
/// fallback; for tests).
fn fix_ofst_rounds(top: &mut Vec<u8>, start: usize, rounds: usize) {
    let rd =|b: &[u8], o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let size = rd(top, start + 4) as usize;
    let compressed = rd(top, start + 8) & FLAG_COMPRESSED != 0;
    let body = start + HEADER_LEN;
    let mut data = if compressed {
        let mut d = Vec::new();
        if size < 4 || std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(&top[body + 4..body + size]), &mut d).is_err() {
            return;
        }
        d
    } else {
        top[body..body + size].to_vec()
    };
    let (mut nam0, mut nam9, mut ofst) = (None, None, None);
    let mut o = 0;
    let mut long_size = None;
    while o + 6 <= data.len() {
        let sig = &data[o..o + 4];
        let short = u16::from_le_bytes([data[o + 4], data[o + 5]]) as usize;
        if sig == b"XXXX" && short == 4 && o + 10 <= data.len() {
            long_size = Some(rd(&data, o + 6) as usize);
            o += 10;
            continue;
        }
        let n = long_size.take().unwrap_or(short);
        if o + 6 + n > data.len() {
            break;
        }
        let f32_at = |b: &[u8], k: usize| f32::from_le_bytes(b[k..k + 4].try_into().unwrap());
        match sig {
            b"NAM0" if n >= 8 => nam0 = Some(((f32_at(&data, o + 6) / CELL_UNITS).round() as i32, (f32_at(&data, o + 10) / CELL_UNITS).round() as i32)),
            b"NAM9" if n >= 8 => nam9 = Some(((f32_at(&data, o + 6) / CELL_UNITS).round() as i32, (f32_at(&data, o + 10) / CELL_UNITS).round() as i32)),
            b"OFST" => ofst = Some((o + 6, n)),
            _ => {}
        }
        o += 6 + n;
    }
    let (Some((x0, y0)), Some((x1, _)), Some((at, len))) = (nam0, nam9, ofst) else { return };
    let width = (x1 - x0 + 1).max(0) as usize;
    // CELL records with their offset from the end of the WRLD record.
    let mut cells: Vec<((i32, i32), usize)> = Vec::new();
    fn walk(b: &[u8], mut o: usize, end: usize, out: &mut Vec<((i32, i32), usize)>) {
        while o + 24 <= end {
            let size = u32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()) as usize;
            if &b[o..o + 4] == b"GRUP" {
                walk(b, o + 24, o + size, out);
                o += size;
                continue;
            }
            if &b[o..o + 4] == b"CELL" {
                let flags = u32::from_le_bytes(b[o + 8..o + 12].try_into().unwrap());
                let raw = &b[o + 24..o + 24 + size];
                let unpacked;
                let data = if flags & FLAG_COMPRESSED != 0 {
                    let mut d = Vec::new();
                    std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(raw.get(4..).unwrap_or_default()), &mut d).ok();
                    unpacked = d;
                    &unpacked[..]
                } else {
                    raw
                };
                let mut f = 0;
                while f + 6 <= data.len() {
                    let n = u16::from_le_bytes([data[f + 4], data[f + 5]]) as usize;
                    if &data[f..f + 4] == b"XCLC" && n >= 8 {
                        let x = i32::from_le_bytes(data[f + 6..f + 10].try_into().unwrap());
                        let y = i32::from_le_bytes(data[f + 10..f + 14].try_into().unwrap());
                        out.push(((x, y), o));
                    }
                    f += 6 + n;
                }
            }
            o += 24 + size;
        }
    }
    let children = body + size;
    walk(top, children, top.len(), &mut cells);
    for c in &mut cells {
        c.1 -= children;
    }
    // Writes the table for a WRLD record of `record_len` bytes (header included).
    let fill = |data: &mut [u8], record_len: usize| {
        data[at..at + len].fill(0);
        for &((x, y), rel) in &cells {
            if x < x0 || y < y0 || x > x1 {
                continue;
            }
            let k = ((y - y0) as usize * width + (x - x0) as usize) * 4;
            if k + 4 <= len {
                data[at + k..at + k + 4].copy_from_slice(&((record_len + rel) as u32).to_le_bytes());
            }
        }
    };
    if !compressed {
        fill(&mut data, HEADER_LEN + size);
        top[body..children].copy_from_slice(&data);
        return;
    }
    let mut packed_len = size;
    for _ in 0..rounds {
        fill(&mut data, HEADER_LEN + packed_len);
        let packed = compress_record(&data);
        if packed.len() == packed_len {
            // The table inside `packed` was computed for exactly this length.
            top[start + 4..start + 8].copy_from_slice(&(packed.len() as u32).to_le_bytes());
            top.splice(body..children, packed);
            return;
        }
        packed_len = packed.len();
    }
    // Not settled: uncompressed, with the table for the uncompressed length.
    let plain_len = HEADER_LEN + data.len();
    fill(&mut data, plain_len);
    let flags = rd(top, start + 8) & !FLAG_COMPRESSED;
    top[start + 8..start + 12].copy_from_slice(&flags.to_le_bytes());
    top[start + 4..start + 8].copy_from_slice(&(data.len() as u32).to_le_bytes());
    top.splice(body..children, data);
}

/// Record and group header size.
const HEADER_LEN: usize = lodforge_esp::record::HEADER_LEN;
/// Game units of a cell side.
const CELL_UNITS: f32 = 4096.0;
/// Most compression rounds [`fix_ofst`] spends on a compressed WRLD record before it writes the
/// record uncompressed (two or three settle it in practice).
const OFST_ROUNDS: usize = 16;

fn zstring(s: &str) -> Vec<u8> {
    let mut v: Vec<u8> = s.chars().map(|c| if (c as u32) < 256 { c as u8 } else { b'?' }).collect();
    v.push(0);
    v
}

fn grid_label((x, y): (i32, i32)) -> [u8; 4] {
    let mut l = [0u8; 4];
    l[..2].copy_from_slice(&(y as i16).to_le_bytes());
    l[2..].copy_from_slice(&(x as i16).to_le_bytes());
    l
}

fn field_bytes(out: &mut Vec<u8>, sig: &[u8; 4], data: &[u8]) {
    if data.len() > 0xFFFF {
        out.extend_from_slice(b"XXXX");
        out.extend_from_slice(&4u16.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(sig);
        out.extend_from_slice(&0u16.to_le_bytes());
    } else {
        out.extend_from_slice(sig);
        out.extend_from_slice(&(data.len() as u16).to_le_bytes());
    }
    out.extend_from_slice(data);
}

/// Record data as xEdit stores a compressed record: the uncompressed size, then a zlib stream from
/// libdeflate at level 12 (the encoder that reproduces xEdit's bytes; zlib, zlib-ng and zopfli at
/// any setting do not).
fn compress_record(data: &[u8]) -> Vec<u8> {
    let mut c = libdeflater::Compressor::new(libdeflater::CompressionLvl::new(12).unwrap());
    let mut out = vec![0u8; 4 + c.zlib_compress_bound(data.len())];
    out[..4].copy_from_slice(&(data.len() as u32).to_le_bytes());
    let n = c.zlib_compress(data, &mut out[4..]).expect("zlib bound");
    out.truncate(4 + n);
    out
}

fn record_bytes(sig: &[u8; 4], flags: u32, form_id: u32, data: &[u8]) -> Vec<u8> {
    let packed;
    let data = if flags & FLAG_COMPRESSED != 0 {
        packed = compress_record(data);
        &packed[..]
    } else {
        data
    };
    let mut v = Vec::with_capacity(24 + data.len());
    v.extend_from_slice(sig);
    v.extend_from_slice(&(data.len() as u32).to_le_bytes());
    v.extend_from_slice(&flags.to_le_bytes());
    v.extend_from_slice(&form_id.to_le_bytes());
    v.extend_from_slice(&[0; 4]);
    v.extend_from_slice(&44u16.to_le_bytes());
    v.extend_from_slice(&[0; 2]);
    v.extend_from_slice(data);
    v
}

fn group_bytes(label: [u8; 4], group_type: i32, body: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(24 + body.len());
    v.extend_from_slice(b"GRUP");
    v.extend_from_slice(&((body.len() + 24) as u32).to_le_bytes());
    v.extend_from_slice(&label);
    v.extend_from_slice(&group_type.to_le_bytes());
    v.extend_from_slice(&[0; 8]);
    v.extend_from_slice(body);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// OFST of a written WRLD record names the CELL records of the file, whether the record is
    /// compressed or not and whether the field needs an `XXXX` size or not.
    #[test]
    fn ofst_points_at_the_cells_as_written() {
        let empty = LoadOrder::open(&[], |_| None).unwrap();
        for compressed in [false, true] {
            for (x1, y1) in [(1i32, 1i32), (127, 128)] {
                let corner = |x: i32, y: i32| [(x as f32 * 4096.0).to_le_bytes(), (y as f32 * 4096.0).to_le_bytes()].concat();
                let width = (x1 + 1) as usize;
                let ofst_len = width * (y1 + 1) as usize * 4;
                // Stale offsets, as a record copied from another plugin carries them.
                let world = Rec::new(b"WRLD", if compressed { FLAG_COMPRESSED } else { 0 }, NEW | 0x801)
                    .field(b"EDID", b"TestWorld\0".to_vec())
                    .field(b"NAM0", corner(0, 0))
                    .field(b"NAM9", corner(x1, y1))
                    .field(b"OFST", vec![0xAB; ofst_len]);
                let cell = |id: u32, x: i32, y: i32| CellContent {
                    grid: (x, y),
                    cell: Rec::new(b"CELL", if compressed { FLAG_COMPRESSED } else { 0 }, NEW | id).field(b"XCLC", [x.to_le_bytes(), y.to_le_bytes(), [0u8; 4]].concat()),
                    temporary: Vec::new(),
                };
                let mut pb = PluginBuilder::new(0x900);
                pb.worlds.push(WorldContent { world, persistent_cell: None, persistent: Vec::new(), cells: vec![cell(0x802, 1, 0), cell(0x803, 0, 1)] });
                let bytes = pb.write(&empty);
                let header_len = 24 + u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
                let Some(Ok(Entry::Group(top))) = Entries::new(&bytes[header_len..], header_len).next() else { panic!("no WRLD group") };
                let Some(Ok(Entry::Record(w))) = top.entries().next() else { panic!("no WRLD record") };
                assert_eq!(w.is_compressed(), compressed);
                let data = w.data().unwrap();
                let ofst = fields(&data).find(|f| &f.sig.0 == b"OFST").unwrap().data.to_vec();
                assert_eq!(ofst.len(), ofst_len, "compressed {compressed}, {x1} x {y1}");
                let at = |x: usize, y: usize| u32::from_le_bytes(ofst[(y * width + x) * 4..][..4].try_into().unwrap()) as usize;
                for (x, y, id) in [(1usize, 0usize, 0x802u32), (0, 1, 0x803)] {
                    let o = w.offset + at(x, y);
                    assert_eq!(&bytes[o..o + 4], b"CELL", "compressed {compressed}, {x1} x {y1}, cell {x},{y}");
                    assert_eq!(u32::from_le_bytes(bytes[o + 12..o + 16].try_into().unwrap()) & 0x00FF_FFFF, id);
                }
                assert_eq!(at(0, 0), 0, "a cell that is not in the file");
                assert_eq!(ofst.iter().filter(|&&b| b != 0).count() > 0, true);
            }
        }
    }

    /// A compressed WRLD whose length does not settle is written uncompressed, and its table is
    /// the one for that length (forced here with zero compression rounds).
    #[test]
    fn ofst_falls_back_to_an_uncompressed_record_with_a_consistent_table() {
        let empty = LoadOrder::open(&[], |_| None).unwrap();
        let corner = |x: i32, y: i32| [(x as f32 * 4096.0).to_le_bytes(), (y as f32 * 4096.0).to_le_bytes()].concat();
        let world = Rec::new(b"WRLD", FLAG_COMPRESSED, NEW | 0x801).field(b"EDID", b"TestWorld\0".to_vec()).field(b"NAM0", corner(0, 0)).field(b"NAM9", corner(1, 1)).field(b"OFST", vec![0xAB; 16]);
        let cell = |id: u32, x: i32, y: i32| CellContent { grid: (x, y), cell: Rec::new(b"CELL", FLAG_COMPRESSED, NEW | id).field(b"XCLC", [x.to_le_bytes(), y.to_le_bytes(), [0u8; 4]].concat()), temporary: Vec::new() };
        let mut pb = PluginBuilder::new(0x900);
        pb.worlds.push(WorldContent { world, persistent_cell: None, persistent: Vec::new(), cells: vec![cell(0x802, 1, 0), cell(0x803, 0, 1)] });
        let bytes = pb.write(&empty);
        // The body of the top WRLD group: the WRLD record, then its children group.
        let header_len = 24 + u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
        let mut top = bytes[header_len + 24..].to_vec();
        fix_ofst_rounds(&mut top, 0, 0);
        let Some(Ok(Entry::Record(w))) = Entries::new(&top, 0).next() else { panic!("no WRLD record") };
        assert!(!w.is_compressed());
        let data = w.data().unwrap();
        let ofst = fields(&data).find(|f| &f.sig.0 == b"OFST").unwrap().data.to_vec();
        let at = |x: usize, y: usize| u32::from_le_bytes(ofst[(y * 2 + x) * 4..][..4].try_into().unwrap()) as usize;
        for (x, y, id) in [(1usize, 0usize, 0x802u32), (0, 1, 0x803)] {
            let o = at(x, y);
            assert_eq!(&top[o..o + 4], b"CELL");
            assert_eq!(u32::from_le_bytes(top[o + 12..o + 16].try_into().unwrap()) & 0x00FF_FFFF, id);
        }
        assert_eq!((at(0, 0), at(1, 1)), (0, 0));
        // The records behind the WRLD still parse: the children group follows it directly.
        assert_eq!(Entries::new(&top, 0).filter(|e| e.is_ok()).count(), 2);
    }

    #[test]
    fn a_damaged_earlier_plugin_is_reported_not_shortened() {
        let empty = LoadOrder::open(&[], |_| None).unwrap();
        let mut pb = PluginBuilder::new(0x900);
        for n in 0..4u32 {
            pb.add(Rec::new(b"STAT", 0, NEW | (0x800 + n)).field(b"EDID", format!("Rock{n}\0").into_bytes()));
        }
        let bytes = pb.write(&empty);
        let whole = Previous::read_checked(&bytes).unwrap();
        assert_eq!(whole.records, 4);
        // The last record cut short: the lenient reader keeps what is in front of it.
        let cut = &bytes[..bytes.len() - 5];
        assert!(Previous::read(cut).is_some());
        assert!(Previous::read_checked(cut).is_err());
        assert!(Previous::read_checked(b"not a plugin").is_err());
    }

    #[test]
    fn unknown_subrecords_of_copied_overrides_are_warnings() {
        let known = Rec::new(b"WRLD", 0, 0x3C).field(b"EDID", b"Tamriel\0".to_vec()).field(b"LTMP", vec![0; 4]).field(b"RNAM", vec![0; 8]).field(b"OFST", vec![0; 4]);
        assert!(known.unclassified_fields().is_empty());
        let odd = Rec::new(b"CELL", 0, 0x9A00).field(b"XCLC", vec![0; 12]).field(b"ZZZZ", vec![1, 2, 3, 4]).field(b"ZZZZ", vec![0; 4]).field(b"XCWT", vec![0; 4]);
        assert_eq!(odd.unclassified_fields(), vec![*b"ZZZZ"]);
        assert!(Rec::new(b"REFR", 0, 0x10).field(b"ZZZZ", vec![0; 4]).unclassified_fields().is_empty());
        let mut pb = PluginBuilder::new(0x900);
        let content = |cell: Rec| WorldContent { world: known.clone(), persistent_cell: None, persistent: Vec::new(), cells: vec![CellContent { grid: (0, 0), cell, temporary: Vec::new() }] };
        pb.worlds.push(content(odd.clone()));
        // A cell the plugin itself defines is not a copy.
        pb.worlds.push(content(Rec::new(b"CELL", 0, NEW | 0x901).field(b"ZZZZ", vec![0; 4])));
        assert_eq!(pb.copy_warnings(), vec!["CELL subrecord ZZZZ is not in the form-id table: copied as stored in 1 record(s), first 00009A00".to_string()]);
        let empty = LoadOrder::open(&[], |_| None).unwrap();
        let before = pb.write(&empty);
        let _ = pb.copy_warnings();
        assert_eq!(pb.write(&empty), before);
    }

    #[test]
    fn form_id_helpers() {
        assert_eq!(local_id(0x0501_2345), 0x01_2345);
        assert_eq!(local_id(0xFE03_EA5F), 0xA5F);
        assert_eq!(cell_of([-1.0, 4096.0, 7.0]), (-1, 1));
        assert_eq!(plugin_tag("JKs Skyrim.esp"), "jksskyrimesp");
    }

    #[test]
    fn esm_onam_registers_only_temporary_overrides_in_master_id_space() {
        let dir = std::env::temp_dir().join(format!("lodforge-onam-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let empty = LoadOrder::open(&[], |_| None).unwrap();
        for (name, light) in [("Base.esm", false), ("Unused.esm", false), ("Light.esl", true)] {
            let mut source = PluginBuilder::new(0x900);
            source.esm = true;
            source.esl = light;
            std::fs::write(dir.join(name), source.write(&empty)).unwrap();
        }
        let lo = LoadOrder::open(&["Base.esm".into(), "Unused.esm".into(), "Light.esl".into()], |n| Some(dir.join(n))).unwrap();
        let mut pb = PluginBuilder::new(0x900);
        pb.esm = true;
        pb.worlds.push(WorldContent {
            world: Rec::new(b"WRLD", 0, 0x800),
            persistent_cell: Some(Rec::new(b"CELL", 0, 0x801)),
            persistent: vec![Rec::new(b"REFR", lodforge_esp::record::FLAG_PERSISTENT, 0x811)],
            cells: vec![CellContent {
                grid: (0, 0),
                cell: Rec::new(b"CELL", 0, 0x802),
                temporary: vec![
                    Rec::new(b"REFR", 0, 0xFE00_0812),
                    Rec::new(b"REFR", 0, NEW | 0x850),
                    Rec::new(b"REFR", 0, 0x810),
                ],
            }],
        });
        pb.add(Rec::new(b"STAT", 0, 0x803));
        let onam = |bytes: &[u8]| {
            let end = 24 + u32::from_le_bytes(bytes[4..8].try_into().unwrap()) as usize;
            fields(&bytes[24..end]).filter(|f| f.sig.0 == *b"ONAM")
                .flat_map(|f| f.data.chunks_exact(4).map(|id| u32::from_le_bytes(id.try_into().unwrap())))
                .collect::<Vec<_>>()
        };
        assert_eq!(onam(&pb.write(&lo)), vec![0x810, 0x0100_0812]);
        pb.esm = false;
        assert!(onam(&pb.write(&lo)).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
