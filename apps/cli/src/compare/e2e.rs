//! Parts of `lodforge e2e-compare`: the file inventory, world-space triangle geometry of object
//! LOD files, occlusion (TVDT) data and plugin record counts of two outputs.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use anyhow::Result;

/// Every file under `root` as (lower-case relative path, size).
pub(crate) fn inventory(root: &Path) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            let r = if rel.is_empty() { name } else { format!("{rel}\\{name}") };
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push((e.path(), r)),
                Ok(_) => {
                    out.insert(r, e.metadata().map(|m| m.len()).unwrap_or(0));
                }
                Err(_) => {}
            }
        }
    }
    out
}

/// Inventory grouped by kind: (files, bytes) per bucket.
pub(crate) fn buckets(inv: &BTreeMap<String, u64>, world: &str) -> BTreeMap<String, (usize, u64)> {
    let w = world.to_ascii_lowercase();
    let mut out: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    for (p, s) in inv {
        let key = if p.starts_with(&format!("meshes\\terrain\\{w}\\objects\\")) {
            if p.ends_with(".dat") { "object height map" } else { "object LOD (.bto)" }
        } else if p.starts_with(&format!("meshes\\terrain\\{w}\\trees\\")) {
            "tree LOD (.btt/.lst)"
        } else if p.starts_with(&format!("meshes\\terrain\\{w}\\")) {
            "terrain LOD (.btr)"
        } else if p.starts_with("meshes\\lod\\grass\\") {
            "grass LOD meshes"
        } else if p.starts_with("textures\\dyndolod\\lod\\") {
            "object LOD atlas"
        } else if p.starts_with(&format!("textures\\terrain\\{w}\\trees\\")) {
            "tree LOD atlas"
        } else if p.starts_with(&format!("textures\\terrain\\{w}\\")) {
            "terrain LOD textures"
        } else if p.starts_with("textures\\terrain\\lodgen\\") {
            "billboards"
        } else if p.starts_with("textures\\") {
            "other textures"
        } else if p.ends_with(".esp") || p.ends_with(".esm") {
            "plugins"
        } else if p.starts_with("skse\\") {
            "DLL NG data"
        } else {
            "other"
        }
        .to_string();
        let e = out.entry(key).or_default();
        e.0 += 1;
        e.1 += s;
    }
    out
}

pub(crate) type GeoTri = [[i32; 3]; 3];

/// World-space triangles of a BTO by position only (0.25-unit grid, vertex order normalised):
/// (grass shapes, all other shapes).
pub(crate) fn geometry(bytes: &[u8]) -> Option<(Vec<GeoTri>, Vec<GeoTri>)> {
    let nif = lodforge_nif::parse(bytes).ok()?;
    let (mut grass, mut out) = (Vec::new(), Vec::new());
    for b in &nif.blocks {
        let lodforge_nif::Block::TriShape(s) = b else { continue };
        let is_grass = s.av.net.name.as_deref().is_some_and(|n| n.to_ascii_lowercase().starts_with("grass"));
        let t = &s.av.transform;
        let world = |p: [f32; 3]| -> [i32; 3] {
            let r = t.rotation;
            let v = [r[0][0] * p[0] + r[0][1] * p[1] + r[0][2] * p[2], r[1][0] * p[0] + r[1][1] * p[1] + r[1][2] * p[2], r[2][0] * p[0] + r[2][1] * p[1] + r[2][2] * p[2]];
            [0, 1, 2].map(|k| ((v[k] * t.scale + t.translation[k]) * 4.0).round() as i32)
        };
        for tri in &s.triangles {
            let mut v = tri.map(|i| world(s.positions.get(i as usize).copied().unwrap_or_default()));
            v.sort();
            if is_grass { grass.push(v) } else { out.push(v) }
        }
    }
    out.sort();
    grass.sort();
    Some((grass, out))
}

/// TVDT per worldspace EditorID and cell.
pub(crate) fn tvdt_all(path: &Path) -> Result<BTreeMap<String, HashMap<(i32, i32), Vec<u8>>>> {
    use lodforge_esp::{Entries, Entry, fields};
    let pl = lodforge_esp::Plugin::open(path)?;
    let mut out: BTreeMap<String, HashMap<(i32, i32), Vec<u8>>> = BTreeMap::new();
    fn walk(es: Entries<'_>, cur: &mut String, out: &mut BTreeMap<String, HashMap<(i32, i32), Vec<u8>>>) -> Result<()> {
        for e in es {
            match e? {
                Entry::Record(r) if &r.sig.0 == b"WRLD" => {
                    let data = r.data()?;
                    *cur = fields(&data).find(|f| &f.sig.0 == b"EDID").map(|f| f.zstring()).unwrap_or_default();
                }
                Entry::Record(r) if &r.sig.0 == b"CELL" => {
                    let data = r.data()?;
                    let (mut grid, mut tvdt) = (None, None);
                    for f in fields(&data) {
                        match &f.sig.0 {
                            b"XCLC" if f.data.len() >= 8 => grid = Some((i32::from_le_bytes(f.data[0..4].try_into().unwrap()), i32::from_le_bytes(f.data[4..8].try_into().unwrap()))),
                            b"TVDT" => tvdt = Some(f.data.to_vec()),
                            _ => {}
                        }
                    }
                    if let (Some(g), Some(t)) = (grid, tvdt) {
                        out.entry(cur.clone()).or_default().insert(g, t);
                    }
                }
                Entry::Record(_) => {}
                Entry::Group(g) => walk(g.entries(), cur, out)?,
            }
        }
        Ok(())
    }
    walk(pl.top_entries(), &mut String::new(), &mut out)?;
    Ok(out)
}

pub(crate) fn fmt_counts(c: &Option<(usize, BTreeMap<String, usize>)>) -> String {
    match c {
        None => "-".into(),
        Some((m, c)) => format!("{m} masters, {}", c.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ")),
    }
}

/// Triangles of `o` whose centroid lies within `tol` units of an unused centroid of `g` (greedy,
/// grid-hashed). For grass, where per-view billboard widths a few units apart move every vertex
/// off the exact 0.25-unit grid.
pub(crate) fn near_common(g: &[GeoTri], o: &[GeoTri], tol: f32) -> usize {
    let c = |t: &GeoTri| [0, 1, 2].map(|k| (t[0][k] + t[1][k] + t[2][k]) as f32 / 12.0);
    let key = |p: [f32; 3]| p.map(|v| (v / tol).floor() as i64);
    let mut grid: HashMap<[i64; 3], Vec<[f32; 3]>> = HashMap::new();
    for t in g {
        let p = c(t);
        grid.entry(key(p)).or_default().push(p);
    }
    let mut n = 0;
    for t in o {
        let p = c(t);
        let k = key(p);
        'search: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(v) = grid.get_mut(&[k[0] + dx, k[1] + dy, k[2] + dz])
                        && let Some(i) = v.iter().position(|q| (0..3).map(|j| (q[j] - p[j]).powi(2)).sum::<f32>() <= tol * tol)
                    {
                        v.swap_remove(i);
                        n += 1;
                        break 'search;
                    }
                }
            }
        }
    }
    n
}
