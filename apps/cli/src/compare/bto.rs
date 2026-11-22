//! Object LOD (.bto) comparison with golden files, and the hidden-face rule study: the
//! comparison side of `lodforge object-lod` (`--golden`, `--compare-only`, `--explain`,
//! `--hidden-study`) and of `e2e-compare`.
//!
//! LODGen's shape order inside a .bto depends on thread timing, so the comparison is
//! order-independent: shapes are matched by name, textures and shader flags, and each shape's
//! triangles are compared as a multiset of fully attributed vertices.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, bail};
use rayon::prelude::*;

use lodforge_nif::{Block, Nif, f32_to_half, float_to_byte};
use lodforge_objlod::hidden::{HiddenRule, Samples, TerrainKind, rule_hidden};
use lodforge_objlod::{BuiltQuad, ObjectLod, file_name};

/// How two files are compared.
#[derive(Clone, Copy)]
pub struct CompareMode {
    pub tolerant: bool,
    pub geometry_only: bool,
    /// Position grid of the tolerant key, game units.
    pub grid: f32,
}

impl Default for CompareMode {
    fn default() -> Self {
        CompareMode { tolerant: false, geometry_only: false, grid: 0.1 }
    }
}

/// A world-space triangle key for the hidden-face study: positions on a 0.1-unit grid, canonical
/// rotation, nothing else.
fn position_key(tri: &[[f32; 3]; 3]) -> [[i32; 3]; 3] {
    // LODFORGE_STUDY_GRID = grid size in game units (default 0.1), read once.
    static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    let scale = *SCALE.get_or_init(|| 1.0 / std::env::var("LODFORGE_STUDY_GRID").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.1));
    let v = tri.map(|p| p.map(|c| (c * scale).round() as i32));
    let r = (0..3).min_by_key(|&k| v[k]).unwrap();
    [v[r], v[(r + 1) % 3], v[(r + 2) % 3]]
}

/// Scores candidate hidden-face rules against the golden files: every triangle of the build
/// (made without removal) is labelled "removed" when the golden file of the same quad has no
/// triangle at its positions, and each rule's decision is counted against that label.
pub(crate) fn hidden_study(lod: &ObjectLod<'_>, built: &[BuiltQuad], gold_dir: &Path, world: &str) -> Result<()> {
    let Some(terrain) = lod.opts.terrain.as_deref() else { bail!("--hidden-study needs a terrain source") };
    let mut rules = Vec::new();
    for kind in [TerrainKind::Btr, TerrainKind::Land] {
        if !terrain.has(kind) {
            continue;
        }
        for samples in [Samples::Vertices, Samples::VerticesCentroid, Samples::Seven, Samples::Centroid, Samples::AnyCorner, Samples::Majority] {
            for shift in [-10.0f32, 0.0, 10.0, 32.0] {
                rules.push(HiddenRule { terrain: kind, samples, shift, water: true, outside_hidden: false });
            }
        }
    }
    // Residue classes of the reference rule (golden removed, rule kept): by level, samples
    // without terrain data, duplicates in our own file, degenerate triangles, height of the
    // highest corner above the terrain, water state.
    let reference = lodforge_objlod::build::DEFAULT_HIDDEN_RULE;
    // Depths of a terrain kind are sampled only when a candidate rule uses it.
    let (uses_own, uses_clamp) = (rules.iter().any(|r| r.terrain == TerrainKind::BtrOwn), rules.iter().any(|r| r.terrain == TerrainKind::BtrClamp));
    const CLASSES: [&str; 16] = ["lod4", "lod8", "lod16", "no-terrain-data", "dup-in-ours", "degenerate", "top<=8", "top<=32", "top<=128", "top>128", "water: all below", "water: some below", "no water data", "all corners above", "3 corners near golden vertices", "0 corners near golden vertices"];
    // LODFORGE_HIDDEN_RESIDUE=<file>: one line per residue triangle (file, level, centroid, top, shape).
    let residue_dump = std::env::var_os("LODFORGE_HIDDEN_RESIDUE").map(|_| std::sync::Mutex::new(Vec::<String>::new()));
    let per_quad: Vec<(usize, usize, usize, Vec<[usize; 3]>, [usize; 16])> = built
        .par_iter()
        .map(|b| {
            let mut golden: std::collections::HashMap<[[i32; 3]; 3], i32> = std::collections::HashMap::new();
            // Golden vertex positions on a 1-unit grid, for the "near a golden vertex" class.
            let mut golden_verts: std::collections::HashSet<[i32; 3]> = std::collections::HashSet::new();
            let name = file_name(world, &b.quad, None);
            if let Ok(bytes) = std::fs::read(gold_dir.join(&name))
                && let Ok(g) = lodforge_nif::parse(&bytes)
            {
                for blk in &g.blocks {
                    let Block::TriShape(s) = blk else { continue };
                    let t = &s.av.transform;
                    for tri in &s.triangles {
                        // (A golden file's index past its vertices counts as the origin.)
                        let w = tri.map(|i| {
                            let p = s.positions.get(i as usize).copied().unwrap_or_default();
                            [p[0] * t.scale + t.translation[0], p[1] * t.scale + t.translation[1], p[2] * t.scale + t.translation[2]]
                        });
                        *golden.entry(position_key(&w)).or_default() += 1;
                    }
                    for p in &s.positions {
                        golden_verts.insert([(p[0] * t.scale + t.translation[0]).round() as i32, (p[1] * t.scale + t.translation[1]).round() as i32, (p[2] * t.scale + t.translation[2]).round() as i32]);
                    }
                }
            } else {
                return (0, 0, 0, vec![[0; 3]; rules.len()], [0; 16]);
            }
            let near_golden = |p: [f32; 3]| -> bool {
                let c = [p[0].round() as i32, p[1].round() as i32, p[2].round() as i32];
                (-1..=1).any(|dx| (-1..=1).any(|dy| (-1..=1).any(|dz| golden_verts.contains(&[c[0] + dx, c[1] + dy, c[2] + dz]))))
            };
            let mut ours_count: std::collections::HashMap<[[i32; 3]; 3], u32> = std::collections::HashMap::new();
            for blk in &b.nif.blocks {
                let Block::TriShape(s) = blk else { continue };
                let t = &s.av.transform;
                for tri in &s.triangles {
                    let w = tri.map(|i| {
                        let p = s.positions[i as usize];
                        [p[0] * t.scale + t.translation[0], p[1] * t.scale + t.translation[1], p[2] * t.scale + t.translation[2]]
                    });
                    *ours_count.entry(position_key(&w)).or_default() += 1;
                }
            }
            let mut classes = [0usize; 16];
            let mut counts = vec![[0usize; 3]; rules.len()];
            let (mut total, mut removed) = (0usize, 0usize);
            for blk in &b.nif.blocks {
                let Block::TriShape(s) = blk else { continue };
                let t = &s.av.transform;
                for tri in &s.triangles {
                    let w = tri.map(|i| {
                        let p = s.positions[i as usize];
                        [p[0] * t.scale + t.translation[0], p[1] * t.scale + t.translation[1], p[2] * t.scale + t.translation[2]]
                    });
                    let key = position_key(&w);
                    let label = match golden.get_mut(&key) {
                        Some(c) if *c > 0 => {
                            *c -= 1;
                            false
                        }
                        _ => true,
                    };
                    total += 1;
                    removed += usize::from(label);
                    let (tb, wb) = if terrain.has(TerrainKind::Btr) { terrain.depths(TerrainKind::Btr, &b.quad, &w) } else { ([None; 7], [None; 7]) };
                    let (to, _) = if uses_own && terrain.has(TerrainKind::BtrOwn) { terrain.depths(TerrainKind::BtrOwn, &b.quad, &w) } else { ([None; 7], [None; 7]) };
                    let (tc, _) = if uses_clamp && terrain.has(TerrainKind::BtrClamp) { terrain.depths(TerrainKind::BtrClamp, &b.quad, &w) } else { ([None; 7], [None; 7]) };
                    let (tl, wl) = if terrain.has(TerrainKind::Land) { terrain.depths(TerrainKind::Land, &b.quad, &w) } else { ([None; 7], [None; 7]) };
                    for (ri, r) in rules.iter().enumerate() {
                        let (td, wd) = match r.terrain {
                            TerrainKind::Btr => (&tb, &wb),
                            TerrainKind::BtrOwn => (&to, &wb),
                            TerrainKind::BtrClamp => (&tc, &wb),
                            TerrainKind::Land => (&tl, &wl),
                        };
                        let pred = rule_hidden(r, td, wd);
                        match (label, pred) {
                            (true, true) => counts[ri][0] += 1,
                            (false, true) => counts[ri][1] += 1,
                            (true, false) => counts[ri][2] += 1,
                            _ => {}
                        }
                    }
                    let pred_ref = rule_hidden(&reference, &tb, &wb);
                    if let Some(dump) = &residue_dump
                        && ((label && !pred_ref) || (!label && !pred_ref && total % 53 == 0))
                    {
                        // Residue line, or every 53rd kept triangle as the baseline.
                        let top = tb[..3].iter().filter_map(|d| *d).fold(f32::NEG_INFINITY, f32::max);
                        let bottom = tb[..3].iter().filter_map(|d| *d).fold(f32::INFINITY, f32::min);
                        let e1 = [w[1][0] - w[0][0], w[1][1] - w[0][1], w[1][2] - w[0][2]];
                        let e2 = [w[2][0] - w[0][0], w[2][1] - w[0][1], w[2][2] - w[0][2]];
                        let n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                        dump.lock().unwrap().push(format!("{}	{}	{}	{:.1}	{:.1}	{:.1}	{:.1}	{:.1}	{:.3}	{:.1}	{}	{:?}", if label { "res" } else { "kept" }, name, b.quad.level, (w[0][0] + w[1][0] + w[2][0]) / 3.0, (w[0][1] + w[1][1] + w[2][1]) / 3.0, (w[0][2] + w[1][2] + w[2][2]) / 3.0, top, bottom, if len > 0.0 { n[2] / len } else { 0.0 }, len / 2.0, s.av.net.name.as_deref().unwrap_or(""), w));
                    }
                    if label && !pred_ref {
                        classes[match b.quad.level {
                            4 => 0,
                            8 => 1,
                            _ => 2,
                        }] += 1;
                        let corners = &tb[..3];
                        if corners.iter().any(|d| d.is_none()) {
                            classes[3] += 1;
                        }
                        if ours_count.get(&key).copied().unwrap_or(0) > 1 {
                            classes[4] += 1;
                        }
                        let e1 = [w[1][0] - w[0][0], w[1][1] - w[0][1], w[1][2] - w[0][2]];
                        let e2 = [w[2][0] - w[0][0], w[2][1] - w[0][1], w[2][2] - w[0][2]];
                        let cx = e1[1] * e2[2] - e1[2] * e2[1];
                        let cy = e1[2] * e2[0] - e1[0] * e2[2];
                        let cz = e1[0] * e2[1] - e1[1] * e2[0];
                        if (cx * cx + cy * cy + cz * cz).sqrt() < 1e-3 {
                            classes[5] += 1;
                        }
                        if corners.iter().all(|d| d.is_some()) {
                            let top = corners.iter().map(|d| d.unwrap()).fold(f32::NEG_INFINITY, f32::max);
                            classes[if top <= 8.0 {
                                6
                            } else if top <= 32.0 {
                                7
                            } else if top <= 128.0 {
                                8
                            } else {
                                9
                            }] += 1;
                            if corners.iter().all(|d| d.unwrap() > 0.0) {
                                classes[13] += 1;
                            }
                        }
                        let wc = &wb[..3];
                        if wc.iter().all(|d| d.is_some_and(|v| v < 0.0)) {
                            classes[10] += 1;
                        } else if wc.iter().any(|d| d.is_some_and(|v| v < 0.0)) {
                            classes[11] += 1;
                        }
                        if wc.iter().any(|d| d.is_none()) {
                            classes[12] += 1;
                        }
                        let near = w.iter().filter(|p| near_golden(**p)).count();
                        if near == 3 {
                            classes[14] += 1;
                        } else if near == 0 {
                            classes[15] += 1;
                        }
                    }
                }
            }
            (1, total, removed, counts, classes)
        })
        .collect();
    let files: usize = per_quad.iter().map(|q| q.0).sum();
    let total: usize = per_quad.iter().map(|q| q.1).sum();
    let removed: usize = per_quad.iter().map(|q| q.2).sum();
    let mut agg = vec![[0usize; 3]; rules.len()];
    let mut classes = [0usize; 16];
    for q in &per_quad {
        for (i, c) in q.3.iter().enumerate() {
            for k in 0..3 {
                agg[i][k] += c[k];
            }
        }
        for k in 0..16 {
            classes[k] += q.4[k];
        }
    }
    println!("hidden-face study: {files} files, {total} triangles built, {removed} not in the golden files ({:.2}%)", 100.0 * removed as f64 / total.max(1) as f64);
    let mut order: Vec<usize> = (0..rules.len()).collect();
    order.sort_by_key(|&i| agg[i][1] + agg[i][2]);
    println!("  {:<22} {:>9} {:>9} {:>9} {:>8} {:>8}", "rule", "both", "rule-only", "gold-only", "prec%", "recall%");
    for &i in order.iter().take(24) {
        let [tp, fp, fnn] = agg[i];
        println!("  {:<22} {:>9} {:>9} {:>9} {:>8.2} {:>8.2}", rules[i].text(), tp, fp, fnn, 100.0 * tp as f64 / (tp + fp).max(1) as f64, 100.0 * tp as f64 / (tp + fnn).max(1) as f64);
    }
    if let (Some(d), Ok(path)) = (residue_dump, std::env::var("LODFORGE_HIDDEN_RESIDUE")) {
        let mut lines = d.into_inner().unwrap();
        lines.sort();
        std::fs::write(path, lines.join("
"))?;
    }
    println!("  residue of {} (golden removed, rule kept), overlapping classes:", reference.text());
    for (k, name) in CLASSES.iter().enumerate() {
        println!("    {:<20} {:>9}", name, classes[k]);
    }
    Ok(())
}

/// One vertex with every stored attribute in its on-disk encoding, in world space.
type VertexKey = ([u32; 3], [u16; 2], [u8; 4], [u8; 4], [u8; 4], u32);

#[derive(Default)]
struct ShapeSet {
    tris: Vec<[VertexKey; 3]>,
    /// Tolerant mode: world position (0.1 grid) -> normal and tangent bytes and the UV, for
    /// the direction / UV agreement figures.
    dirs: std::collections::HashMap<[u32; 3], ([u8; 3], [u8; 3], [f32; 2])>,
}

fn shape_sets(nif: &Nif, mode: CompareMode) -> BTreeMap<String, ShapeSet> {
    let mut out: BTreeMap<String, ShapeSet> = BTreeMap::new();
    for b in &nif.blocks {
        let Block::TriShape(s) = b else { continue };
        let mut name = s.av.net.name.clone().unwrap_or_default();
        if mode.tolerant {
            // Whether a merged group is named "...HD" follows its first member's vertex-alpha
            // flag, and LODGen's member order depends on thread timing.
            name = name.replace("HD", "");
        }
        let mut key = if mode.geometry_only { format!("{name}|{:#x}", s.vertex_desc & !(0x20u64 << 44) & 0xFFFF_0000_0000_0000) } else { format!("{name}|{:#x}", s.vertex_desc) };
        if let Some(Block::LightingShader(l)) = nif.get(s.shader_property) {
            if mode.geometry_only {
                key.push_str(&format!("|{:#x}|{:#x}", l.flags1, l.flags2 & !0x8000_0000 & !0x20));
            } else {
                key.push_str(&format!("|{:#x}|{:#x}|{}", l.flags1, l.flags2, l.texture_clamp_mode));
                if let Some(Block::TextureSet(t)) = nif.get(l.texture_set) {
                    key.push_str(&format!("|{}", t.join(",").to_lowercase()));
                }
            }
        }
        key.push_str(&format!("|x{}", s.av.net.extra_data.len()));
        let t = &s.av.transform;
        // Billboard colours come from LODGen's time-seeded Random (FlatLODColorVariance).
        let name = s.av.net.name.as_deref().unwrap_or("");
        let random_colors = mode.tolerant && (name.starts_with("tree") || name.starts_with("grass"));
        let vk = |i: usize| -> VertexKey {
            let p = s.positions.get(i).copied().unwrap_or_default();
            let w = [p[0] * t.scale + t.translation[0], p[1] * t.scale + t.translation[1], p[2] * t.scale + t.translation[2]];
            // Tolerant: UVs are left out of the key (LODGen's remapped halves differ from ours
            // by one 1/2048 step) and compared separately.
            let uv = if mode.geometry_only || mode.tolerant {
                [0, 0]
            } else {
                s.uvs.get(i).map(|u| [f32_to_half(u[0]), f32_to_half(u[1])]).unwrap_or_default()
            };
            let b = s.bitangents.get(i).copied().unwrap_or([0.0; 3]);
            let n = s.normals.get(i).map(|n| [float_to_byte(n[0]), float_to_byte(n[1]), float_to_byte(n[2]), float_to_byte(b[1])]).unwrap_or_default();
            let tg = s.tangents.get(i).map(|n| [float_to_byte(n[0]), float_to_byte(n[1]), float_to_byte(n[2]), float_to_byte(b[2])]).unwrap_or_default();
            let mut c = s.colors.get(i).copied().unwrap_or_default();
            if random_colors || mode.geometry_only {
                c = [0, 0, 0, if mode.geometry_only { 0 } else { c[3] }];
            }
            if mode.tolerant {
                (w.map(|v| (v / mode.grid).round() as i32 as u32), uv, [0; 4], [0; 4], c, 0)
            } else {
                (w.map(f32::to_bits), uv, n, tg, c, b[0].to_bits())
            }
        };
        let set = out.entry(key).or_default();
        if mode.tolerant {
            for i in 0..s.positions.len() {
                let p = s.positions[i];
                let w = [p[0] * t.scale + t.translation[0], p[1] * t.scale + t.translation[1], p[2] * t.scale + t.translation[2]].map(|v| (v / mode.grid).round() as i32 as u32);
                let n = s.normals.get(i).map(|n| n.map(float_to_byte)).unwrap_or([0; 3]);
                let tg = s.tangents.get(i).map(|n| n.map(float_to_byte)).unwrap_or([0; 3]);
                let uv = s.uvs.get(i).copied().unwrap_or([0.0; 2]);
                set.dirs.entry(w).or_insert((n, tg, uv));
            }
        }
        for tri in &s.triangles {
            let v = tri.map(|i| vk(i as usize));
            // Canonical rotation (keeps the winding).
            let r = (0..3).min_by_key(|&k| v[k]).unwrap();
            set.tris.push([v[r], v[(r + 1) % 3], v[(r + 2) % 3]]);
        }
    }
    for s in out.values_mut() {
        s.tris.sort_unstable();
    }
    out
}

#[derive(Default)]
struct Totals {
    /// Tolerant mode: vertices paired by position, and those whose normal / tangent bytes agree
    /// within one unit on every component.
    paired: usize,
    normals_close: usize,
    tangents_close: usize,
    uvs_close: usize,
    files: usize,
    identical_bytes: usize,
    canonical_equal: usize,
    shape_keys_differ: usize,
    tris_ours: usize,
    tris_gold: usize,
    tris_common: usize,
    missing: usize,
}

pub fn compare_dir(ours_dir: &Path, gold_dir: &Path, names: &[String], mode: CompareMode) -> Result<()> {
    let shape_diff = std::env::var("LODFORGE_SHAPE_DIFF").ok();
    let diffs = std::sync::Mutex::new(Vec::<String>::new());
    let results: Vec<(String, Option<(bool, bool, bool, usize, usize, usize, [usize; 4])>)> = names
        .par_iter()
        .map(|name| {
            let (Ok(gold), Ok(ours)) = (std::fs::read(gold_dir.join(name)), std::fs::read(ours_dir.join(name))) else { return (name.clone(), None) };
            let same_bytes = gold == ours;
            let (Ok(g), Ok(o)) = (lodforge_nif::parse(&gold), lodforge_nif::parse(&ours)) else { return (name.clone(), None) };
            let (gs, os) = (shape_sets(&g, mode), shape_sets(&o, mode));
            let keys_equal = gs.keys().eq(os.keys());
            let (mut common, mut tg, mut to) = (0, 0, 0);
            let mut all_equal = keys_equal;
            let mut dirs = [0usize; 4];
            let close = |a: &[u8; 3], b: &[u8; 3]| (0..3).all(|i| (i32::from(a[i]) - i32::from(b[i])).abs() <= 1);
            for (k, gv) in &gs {
                tg += gv.tris.len();
                if let Some(ov) = os.get(k) {
                    common += multiset_common(&gv.tris, &ov.tris);
                    all_equal &= gv.tris == ov.tris;
                    for (p, (gn, gt, guv)) in &gv.dirs {
                        if let Some((on, ot, ouv)) = ov.dirs.get(p) {
                            dirs[0] += 1;
                            dirs[1] += usize::from(close(gn, on));
                            dirs[2] += usize::from(close(gt, ot));
                            dirs[3] += usize::from((guv[0] - ouv[0]).abs() <= 1.0 / 1024.0 && (guv[1] - ouv[1]).abs() <= 1.0 / 1024.0);
                        }
                    }
                }
            }
            for ov in os.values() {
                to += ov.tris.len();
            }
            if shape_diff.is_some() {
                let mut d = diffs.lock().unwrap();
                for (k, gv) in &gs {
                    match os.get(k) {
                        None => d.push(format!("{name}\tgold\t{}\t{k}", gv.tris.len())),
                        Some(ov) if gv.tris != ov.tris => d.push(format!("{name}\tboth\t{} {} {}\t{k}", gv.tris.len(), ov.tris.len(), multiset_common(&gv.tris, &ov.tris))),
                        _ => {}
                    }
                }
                for (k, ov) in &os {
                    if !gs.contains_key(k) {
                        d.push(format!("{name}\tours\t{}\t{k}", ov.tris.len()));
                    }
                }
            }
            (name.clone(), Some((same_bytes, all_equal, keys_equal, tg, to, common, dirs)))
        })
        .collect();
    let mut t = Totals::default();
    let mut worst: Vec<(f64, String)> = Vec::new();
    let gold_names: Vec<String> = std::fs::read_dir(gold_dir)?.filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n.ends_with(".bto")).collect();
    let ours: std::collections::HashSet<&String> = names.iter().collect();
    let season_of = |n: &str| n.split('.').find(|p| crate::object_atlas::is_season_code(p)).map(str::to_string);
    let our_season = names.first().and_then(|n| season_of(n));
    let gold_only: Vec<&String> = gold_names.iter().filter(|n| !ours.contains(n) && season_of(n) == our_season).collect();
    for (name, r) in &results {
        let Some((bytes, eq, keys, tg, to, common, dirs)) = r else {
            t.missing += 1;
            continue;
        };
        t.files += 1;
        t.paired += dirs[0];
        t.normals_close += dirs[1];
        t.tangents_close += dirs[2];
        t.uvs_close += dirs[3];
        t.identical_bytes += usize::from(*bytes);
        t.canonical_equal += usize::from(*eq);
        t.shape_keys_differ += usize::from(!*keys);
        t.tris_gold += tg;
        t.tris_ours += to;
        t.tris_common += common;
        if !*eq {
            let score = 1.0 - *common as f64 / (*tg).max(*to).max(1) as f64;
            worst.push((score, format!("{name}: shapes {} / tris gold {tg} ours {to} common {common}", if *keys { "same" } else { "DIFFER" })));
        }
    }
    println!(
        "vs golden{}: {} files compared ({} missing in golden, {} golden-only); {} byte-identical; {} equal up to order; {} with different shape sets",
        match (mode.tolerant, mode.geometry_only) {
            (true, true) => format!(" (tolerant {} units, geometry only)", mode.grid),
            (true, false) => format!(" (tolerant {} units)", mode.grid),
            (false, true) => " (geometry only)".to_string(),
            (false, false) => String::new(),
        },
        t.files,
        t.missing,
        gold_only.len(),
        t.identical_bytes,
        t.canonical_equal,
        t.shape_keys_differ
    );
    println!(
        "  triangles: golden {}, ours {}, identical (all attributes) {} ({:.3}% of golden, {:.3}% of ours)",
        t.tris_gold,
        t.tris_ours,
        t.tris_common,
        100.0 * t.tris_common as f64 / t.tris_gold.max(1) as f64,
        100.0 * t.tris_common as f64 / t.tris_ours.max(1) as f64
    );
    if mode.tolerant && t.paired > 0 {
        println!(
            "  attributes: {} vertices paired by position in matching shapes; normals within 1 byte {:.2}%, tangents {:.2}%, UVs within 1/1024 {:.2}%",
            t.paired,
            100.0 * t.normals_close as f64 / t.paired as f64,
            100.0 * t.tangents_close as f64 / t.paired as f64,
            100.0 * t.uvs_close as f64 / t.paired as f64
        );
    }
    if let Some(path) = &shape_diff {
        let mut d = diffs.into_inner().unwrap();
        d.sort();
        std::fs::write(path, d.join("\n"))?;
    }
    if let Ok(path) = std::env::var("LODFORGE_DIFF_LIST") {
        let mut names: Vec<&str> = results.iter().filter(|(_, r)| !r.as_ref().is_some_and(|r| r.1)).map(|(n, _)| n.as_str()).collect();
        names.sort();
        std::fs::write(path, names.join("\n"))?;
    }
    worst.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap());
    for (_, w) in worst.iter().take(12) {
        println!("  {w}");
    }
    for n in gold_only.iter().take(5) {
        println!("  golden only: {n}");
    }
    Ok(())
}

pub(crate) fn explain(ours: &Path, gold: &Path, mode: CompareMode) -> Result<()> {
    let o = shape_sets(&lodforge_nif::parse(&std::fs::read(ours)?)?, mode);
    let g = shape_sets(&lodforge_nif::parse(&std::fs::read(gold)?)?, mode);
    println!("{}:", ours.display());
    let keys: std::collections::BTreeSet<&String> = o.keys().chain(g.keys()).collect();
    for k in keys {
        let (a, b) = (g.get(k).map_or(&[][..], |s| &s.tris[..]), o.get(k).map_or(&[][..], |s| &s.tris[..]));
        let c = multiset_common(a, b);
        if c != a.len() || c != b.len() {
            println!("  gold {:6} ours {:6} common {:6}  {k}", a.len(), b.len(), c);
            let only_gold: Vec<_> = a.iter().filter(|t| b.binary_search(t).is_err()).take(2).collect();
            let only_ours: Vec<_> = b.iter().filter(|t| a.binary_search(t).is_err()).take(2).collect();
            for t in only_gold {
                println!("    gold: {:?}", t.map(|v| (v.0.map(f32::from_bits), v.1, v.2, v.3, v.4, f32::from_bits(v.5))));
            }
            for t in only_ours {
                println!("    ours: {:?}", t.map(|v| (v.0.map(f32::from_bits), v.1, v.2, v.3, v.4, f32::from_bits(v.5))));
            }
        }
    }
    Ok(())
}

/// Size of the multiset intersection of two sorted lists.
pub fn multiset_common<T: Ord>(a: &[T], b: &[T]) -> usize {
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                n += 1;
                i += 1;
                j += 1;
            }
        }
    }
    n
}
