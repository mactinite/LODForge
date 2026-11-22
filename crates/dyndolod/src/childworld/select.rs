//! Which references of the child worldspaces are copied into the parent, and what the copies
//! are to the parent (twins, known pairs, references the export sees).

use std::collections::{HashMap, HashSet};

use lodforge_esp::{LoadOrder, Placement, Worldspace};

use super::config::{ChildSettings, mod_world_ignored};
use crate::bases::Base;

/// One reference to copy into the parent worldspace.
#[derive(Debug, Clone)]
pub struct ChildCopy {
    /// The child worldspace's form id and the original reference.
    pub child_world: u32,
    pub ref_id: u32,
    pub placement: Placement,
    /// Id the copy uses in the parent's export (`COPY_ID_BASE | n`), and so in DynDOLOD.esm.
    pub copy_id: u32,
    /// Listed in `childworldfull.txt`: the copy keeps the original base (full model).
    pub full_model: bool,
    /// A large reference in DynDOLOD.esm (WRLD RNAM) and so `-LargeRef` in the export: not a
    /// tree, scaled bounds at least [`LARGE_MIN_EXTENT`] on some axis (golden: 30 of 199; a few
    /// Windhelm civil-war intact/destroyed pairs disagree).
    pub large: bool,
}

/// Smallest scaled bounds extent of a large copy (golden Tamriel: large from 928, small up to 886).
pub const LARGE_MIN_EXTENT: f32 = 900.0;

/// DynDOLOD's reference key: model path (lower case, without `meshes\`), position / 100 and
/// scale in percent, each rounded half to even (Delphi `Round`; the debug log prints
/// `meshes\architecture\riften\rtpawnedprawn01.nif_1716_-952_111_100`).
pub fn ref_key(model: &str, p: &Placement) -> (String, [i64; 4]) {
    let m = model.to_ascii_lowercase().replace('/', "\\");
    let m = m.strip_prefix("meshes\\").unwrap_or(&m).to_string();
    let scale = if p.has_scale { p.scale } else { 1.0 };
    let r = |v: f64| v.round_ties_even() as i64;
    (m, [r(f64::from(p.position[0]) / 100.0), r(f64::from(p.position[1]) / 100.0), r(f64::from(p.position[2]) / 100.0), r(f64::from(scale) * 100.0)])
}

/// Rotation in whole degrees, for the in-child duplicate check.
fn rot_key(p: &Placement) -> [i64; 3] {
    p.rotation.map(|v| (f64::from(v).to_degrees().rem_euclid(360.0)).round() as i64 % 360)
}

/// Prefix of the ids copies use until they get their DynDOLOD.esm form id.
///
/// The value is also [`crate::plugin::COMPANION`]. The two never meet: a copy id names a
/// reference in a worldspace's reference map and in the export, and is replaced by the copy's
/// DynDOLOD.esm id before a record is built; `COMPANION` marks ids inside records being written.
/// Both need a load-order byte no loaded plugin has, which is why the load order stops one full
/// plugin short of the game's limit (`lodforge_esp::load_order::MAX_FULL_PLUGINS`).
pub const COPY_ID_BASE: u32 = 0xFD00_0000;

const _: () = {
    assert!(COPY_ID_BASE >> 24 >= lodforge_esp::load_order::MAX_FULL_PLUGINS && COPY_ID_BASE >> 24 != crate::plugin::LIGHT_BYTE);
    assert!(COPY_ID_BASE != crate::plugin::NEW);
};

pub fn is_copy(id: u32) -> bool {
    id & 0xFF00_0000 == COPY_ID_BASE
}

/// The references of `children` (with their settings) to copy into `parent`.
///
/// `has_lod` says whether a reference of a base gets any LOD (the export's rule resolution);
/// `parent_removed(plugin, object id)` whether DynDOLOD removes a parent reference (reference
/// rules), in which case a known pair no longer stops the copy (golden: Dragonsreach and the
/// Bards College tower, whose parent `_LOD` stand-ins are deleted).
#[allow(clippy::too_many_arguments)]
pub fn copies(
    lo: &LoadOrder,
    parent: &Worldspace,
    children: &[(&Worldspace, ChildSettings)],
    bases: &HashMap<u32, Base>,
    matches: &HashMap<(String, u32), Vec<(String, u32)>>,
    full: &HashSet<(String, u32)>,
    has_lod: &dyn Fn(u32, &Placement, &Base) -> bool,
    parent_removed: &dyn Fn(&str, u32) -> bool,
) -> Vec<ChildCopy> {
    let plugin_of = |id: u32| lo.plugin_name(id).map(str::to_ascii_lowercase).unwrap_or_default();
    let model_of = |p: &Placement| bases.get(&p.base).map(|b| b.model.as_str()).unwrap_or("");
    // Parent twins: how many parent references carry each key, less those a known pair takes.
    let mut parent_free: HashMap<(String, [i64; 4]), usize> = HashMap::new();
    for p in parent.refs.values() {
        *parent_free.entry(ref_key(model_of(p), p)).or_default() += 1;
    }
    let wanted: HashSet<(String, u32)> = matches.values().flatten().cloned().collect();
    let parent_by_local: HashMap<(String, u32), &Placement> = parent
        .refs
        .iter()
        .filter_map(|(id, p)| {
            let k = (plugin_of(*id), LoadOrder::local_id(*id));
            wanted.contains(&k).then_some((k, p))
        })
        .collect();
    for ps in matches.values() {
        for (pp, pid) in ps {
            if parent_removed(pp, *pid) {
                continue;
            }
            if let Some(p) = parent_by_local.get(&(pp.clone(), *pid)) {
                if let Some(n) = parent_free.get_mut(&ref_key(model_of(p), p)) {
                    *n = n.saturating_sub(1);
                }
            }
        }
    }
    let lookup = |id: u32| children.iter().find_map(|(w, _)| w.refs.get(&id)).or_else(|| parent.refs.get(&id));
    let mut out = Vec::new();
    for (child, s) in children {
        if !s.scan_child {
            continue;
        }
        let mut ids: Vec<u32> = child.refs.keys().copied().collect();
        ids.sort_unstable();
        let mut seen: HashSet<((String, [i64; 4]), [i64; 3])> = HashSet::new();
        let trace = std::env::var("LODFORGE_CHILD_TRACE").ok().and_then(|s| u32::from_str_radix(s.trim(), 16).ok());
        for id in ids {
            let p = &child.refs[&id];
            let tr = |why: &str| {
                if trace == Some(id) {
                    eprintln!("child copy {id:08X}: {why}");
                }
            };
            // Only references that start enabled through their enable-parent chain (golden: the
            // intact Windhelm market is copied, its civil-war "Destroyed" state is not).
            if !initially_enabled(p, &lookup) {
                tr("initially disabled");
                continue;
            }
            let Some(b) = bases.get(&p.base) else {
                tr("no base");
                continue;
            };
            // Trees with an enable parent are not copied (golden: the Whiterun temple tree states
            // and two Solitude trees; every copied tree is unparented).
            if p.enable_parent && crate::assign::is_tree(b) {
                tr("tree with enable parent");
                continue;
            }
            let edid = b.editor_id.to_ascii_lowercase();
            if s.ignore_edid.iter().any(|i| edid.contains(i.as_str())) {
                tr("IgnoreChildEDID");
                continue;
            }
            let winner = lo.plugins.get(usize::from(p.plugin)).map(|lp| lp.plugin.name.to_ascii_lowercase()).unwrap_or_default();
            if mod_world_ignored(&s.ignore_plugins, &plugin_of(id), &winner) {
                tr("mod_world_ignore");
                continue;
            }
            let local = LoadOrder::local_id(id);
            let matched = matches.get(&(plugin_of(id), local)).is_some_and(|ps| ps.iter().any(|(pp, pid)| !parent_removed(pp, *pid)));
            if matched {
                tr("known pair");
                continue;
            }
            if !has_lod(id, p, b) {
                tr("no LOD");
                continue;
            }
            let k = ref_key(&b.model, p);
            if !seen.insert((k.clone(), rot_key(p))) {
                tr("duplicate in the child");
                continue;
            }
            if let Some(n) = parent_free.get_mut(&k).filter(|n| **n > 0) {
                *n -= 1;
                tr("parent twin");
                continue;
            }
            tr("copied");
            let scale = if p.has_scale { p.scale } else { 1.0 };
            let extent = (0..3).map(|k| f32::from(b.bounds[k + 3]) - f32::from(b.bounds[k])).fold(0.0, f32::max) * scale;
            let large = !crate::assign::is_tree(b) && extent >= LARGE_MIN_EXTENT;
            out.push(ChildCopy { child_world: child.form_id, ref_id: id, placement: p.clone(), copy_id: 0, full_model: full.contains(&(plugin_of(id), local)), large });
        }
    }
    for (n, c) in out.iter_mut().enumerate() {
        c.copy_id = COPY_ID_BASE | n as u32;
    }
    out
}

/// `parent` with the copies added as references (ids [`ChildCopy::copy_id`], cell from the position).
/// This copies the whole worldspace; the export can take the copies as an overlay instead
/// ([`copy_placements`] with [`crate::export::build_lines_with`]).
pub fn with_copies(parent: &Worldspace, copies: &[ChildCopy]) -> Worldspace {
    let mut w = parent.clone();
    for (id, p) in copy_placements(copies) {
        w.refs.insert(id, p);
    }
    w
}

/// The copies as the references [`with_copies`] adds: id [`ChildCopy::copy_id`] and the
/// placement with its cell taken from the position.
pub fn copy_placements(copies: &[ChildCopy]) -> Vec<(u32, Placement)> {
    copies
        .iter()
        .map(|c| {
            let mut p = c.placement.clone();
            p.cell = Some(crate::plugin::cell_of(p.position));
            (c.copy_id, p)
        })
        .collect()
}

/// Persistent full-LOD originals in a child whose known parent counterpart already receives
/// LOD. These are excluded from child copies, but still need a REVERT and runtime reset.
pub fn matched_full_lod_refs(
    lo: &LoadOrder,
    child: &Worldspace,
    parent_lod_refs: &[u32],
    matches: &HashMap<(String, u32), Vec<(String, u32)>>,
    rules: &[crate::rules::Rule],
) -> Vec<u32> {
    let identity = |id: u32| lo.plugin_name(id).map(|name| (name.to_ascii_lowercase(), LoadOrder::local_id(id)));
    let selected: HashSet<_> = parent_lod_refs.iter().filter_map(|&id| identity(id)).collect();
    let matched: Vec<u32> = child.refs.iter()
        .filter(|(_, r)| r.flags & lodforge_esp::record::FLAG_DELETED == 0)
        .filter_map(|(&id, _)| {
            let key = identity(id)?;
            if removed_by_rule(rules, &key.0, key.1) {
                return None;
            }
            matches.get(&key).is_some_and(|parents| parents.iter().any(|p| selected.contains(p))).then_some(id)
        })
        .collect();
    crate::largerefs::revert_refs(child, &matched)
}

/// Whether the export would give `p` (a reference of `b` defined by `plugin`) any LOD: not
/// disabled or deleted, an `Unchanged` reference rule with level columns or no reference rule and
/// a mask rule with level columns.
pub fn has_lod(r: &crate::assign::Resolver<'_>, rules: &[crate::rules::Rule], plugin: &str, local: u32, p: &Placement, b: &Base) -> bool {
    use lodforge_esp::record::{FLAG_DELETED, FLAG_INITIALLY_DISABLED};
    if p.flags & (FLAG_INITIALLY_DISABLED | FLAG_DELETED) != 0 {
        return false;
    }
    let lod = r.resolve(b);
    match crate::rules::select_reference_rule(rules, plugin, local) {
        Some(rule) => rule.reference_action.eq_ignore_ascii_case("Unchanged") && r.columns(rule, b, &lod).iter().any(|c| !c.is_empty()),
        None => lod.rule.is_some() && lod.columns.iter().any(|c| !c.is_empty()),
    }
}

/// Whether a reference rule removes the reference (`plugin` lower-case, object id).
pub fn removed_by_rule(rules: &[crate::rules::Rule], plugin: &str, local: u32) -> bool {
    crate::rules::select_reference_rule(rules, plugin, local).is_some_and(|r| !r.reference_action.eq_ignore_ascii_case("Unchanged"))
}

/// Initial enable state through the enable-parent chain: the top reference's own flag, inverted
/// at every "opposite of parent" link.
fn initially_enabled<'a>(p: &'a Placement, lookup: &dyn Fn(u32) -> Option<&'a Placement>) -> bool {
    use lodforge_esp::record::FLAG_INITIALLY_DISABLED;
    let mut cur = p;
    let mut opposite = false;
    for _ in 0..32 {
        if !cur.enable_parent {
            break;
        }
        let Some(next) = lookup(cur.enable_parent_id) else { break };
        opposite ^= cur.enable_parent_flags & 1 != 0;
        cur = next;
    }
    (cur.flags & FLAG_INITIALLY_DISABLED == 0) != opposite
}

/// Parent references that duplicate content of `child` (the child has the object itself), each
/// with its child twin: the parent sides of known pairs (`ChildworldMatches.txt`) whose child
/// side is in `child`, and parent twins, i.e. a parent reference with the [`ref_key`] (model,
/// position / 100, scale) of a child reference. Used by runtimes that draw the parent's LOD
/// inside a child worldspace's cells: such a duplicate is shown only while its twin's own 3D is
/// not loaded, everything else of the parent there (stables, farms) is missing from the child.
pub fn parent_duplicates(lo: &LoadOrder, parent: &Worldspace, child: &Worldspace, bases: &HashMap<u32, Base>, matches: &HashMap<(String, u32), Vec<(String, u32)>>) -> HashMap<u32, u32> {
    let identity = |id: u32| lo.plugin_name(id).map(|name| (name.to_ascii_lowercase(), LoadOrder::local_id(id)));
    let model_of = |p: &Placement| bases.get(&p.base).map(|b| b.model.as_str()).unwrap_or("");
    let live = |p: &Placement| p.flags & lodforge_esp::record::FLAG_DELETED == 0;
    let mut child_ids: Vec<u32> = child.refs.iter().filter(|(_, p)| live(p)).map(|(&id, _)| id).collect();
    child_ids.sort_unstable();
    let mut child_keys: HashMap<(String, [i64; 4]), u32> = HashMap::new();
    let mut paired: HashMap<(String, u32), u32> = HashMap::new();
    for &id in &child_ids {
        child_keys.entry(ref_key(model_of(&child.refs[&id]), &child.refs[&id])).or_insert(id);
        if let Some(parents) = identity(id).and_then(|k| matches.get(&k)) {
            for pk in parents {
                paired.entry(pk.clone()).or_insert(id);
            }
        }
    }
    parent
        .refs
        .iter()
        .filter(|(id, _)| !is_copy(**id))
        .filter_map(|(&id, p)| identity(id).and_then(|k| paired.get(&k).copied()).or_else(|| child_keys.get(&ref_key(model_of(p), p)).copied()).map(|twin| (id, twin)))
        .collect()
}
