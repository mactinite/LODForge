//! The LOD model and its unwrap: planar charts, their cell masks and the packer.

use super::*;

pub(crate) struct Lod {
    pub(crate) pos: Vec<Vec3>,
    pub(crate) nrm: Vec<Vec3>,
    pub(crate) alpha: Vec<u8>,
    pub(crate) uv: Vec<Vec2>,
    pub(crate) tan: Vec<Vec3>,
    pub(crate) bit: Vec<Vec3>,
    pub(crate) rgb: Vec<[f32; 3]>,
    pub(crate) tris: Vec<[u32; 3]>,
    pub(crate) shader: Option<LightingShader>,
    pub(crate) textures: Option<(String, String)>,
}

impl Lod {
    pub(crate) fn new(m: &LodMesh) -> Lod {
        let mut l = Lod { pos: vec![], nrm: vec![], alpha: vec![], uv: vec![], tan: vec![], bit: vec![], rgb: vec![], tris: vec![], shader: None, textures: None };
        for p in &m.parts {
            let ShaderSource::Lighting(sh) = &p.shader else { continue };
            if p.triangles.is_empty() {
                continue;
            }
            let base = l.pos.len() as u32;
            let n = p.positions.len();
            if l.shader.is_none() {
                l.shader = Some(sh.clone());
                l.textures = texture_path(&p.textures[0]).map(|d| (d, texture_path(&p.textures[1]).unwrap_or_default()));
            }
            let (sc, off) = (Vec2::from(sh.uv_scale), Vec2::from(sh.uv_offset));
            l.pos.extend(p.positions.iter().map(|v| Vec3::from(*v)));
            l.nrm.extend(p.normals.iter().map(|v| Vec3::from(*v).normalize_or(Vec3::Z)));
            l.uv.extend((0..n).map(|i| p.uvs.get(i).map_or(Vec2::ZERO, |u| Vec2::from(*u) * sc + off)));
            l.tan.extend(p.tangents.iter().map(|v| Vec3::from(*v)));
            l.bit.extend(p.bitangents.iter().map(|v| Vec3::from(*v)));
            let vc = sh.flags2 & SLSF2_VERTEX_COLORS != 0;
            let colors = p.colors.as_deref();
            l.rgb.extend((0..n).map(|i| match colors.and_then(|c| c.get(i)) {
                Some(c) if vc => [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0],
                _ => [1.0; 3],
            }));
            l.alpha.extend((0..n).map(|i| colors.and_then(|c| c.get(i)).map_or(255, |c| c[3])));
            l.tris.extend(p.triangles.iter().map(|t| [u32::from(t[0]) + base, u32::from(t[1]) + base, u32::from(t[2]) + base]));
        }
        l
    }

    pub(crate) fn uv_per_unit(&self) -> f32 {
        let mut r: Vec<f32> = self
            .tris
            .iter()
            .filter_map(|t| {
                let p = t.map(|i| self.pos[i as usize]);
                let u = t.map(|i| self.uv[i as usize]);
                let wa = (p[1] - p[0]).cross(p[2] - p[0]).length();
                let ua = (u[1] - u[0]).perp_dot(u[2] - u[0]).abs();
                (wa > 1e-3 && ua > 0.0).then(|| (ua / wa).sqrt())
            })
            .collect();
        r.sort_by(f32::total_cmp);
        r.get(r.len() / 2).copied().unwrap_or(1.0 / 1024.0)
    }
}

pub(crate) struct Unwrap {
    /// Output vertices: source LOD vertex and UV.
    pub(crate) verts: Vec<(u32, Vec2)>,
    pub(crate) tris: Vec<[u32; 3]>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) density: f32,
    pub(crate) charts: usize,
}

pub(crate) type Chart = Vec<(usize, [Vec2; 3])>;

pub(crate) fn basis(n: Vec3) -> (Vec3, Vec3) {
    let a = if n.z.abs() < 0.9 { Vec3::Z } else { Vec3::X };
    let e1 = a.cross(n).normalize();
    (e1, n.cross(e1))
}

pub(crate) fn overlap(a: &[Vec2; 3], b: &[Vec2; 3], eps: f32) -> bool {
    for tri in [a, b] {
        for i in 0..3 {
            let e = tri[(i + 1) % 3] - tri[i];
            let n = Vec2::new(-e.y, e.x).normalize_or_zero();
            if n == Vec2::ZERO {
                continue;
            }
            let pa = a.map(|p| p.dot(n));
            let pb = b.map(|p| p.dot(n));
            let (amn, amx) = (pa.iter().copied().fold(f32::MAX, f32::min), pa.iter().copied().fold(f32::MIN, f32::max));
            let (bmn, bmx) = (pb.iter().copied().fold(f32::MAX, f32::min), pb.iter().copied().fold(f32::MIN, f32::max));
            if amx <= bmn + eps || bmx <= amn + eps {
                return false;
            }
        }
    }
    true
}

#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) turn: bool,
}

pub(crate) fn chart_point(p: Vec2, e: Vec2, turn: bool) -> Vec2 {
    if turn { Vec2::new(e.y - p.y, p.x) } else { p }
}

/// The cells a chart covers at density `d`, grown by one cell: width, height, cells. Cell
/// `(1, 1)` holds the chart origin.
pub(crate) fn chart_mask(c: &Chart, e: Vec2, d: f32, turn: bool) -> (usize, usize, Vec<(u16, u16)>) {
    let ext = if turn { Vec2::new(e.y, e.x) } else { e };
    let s = d / BLOCK as f32;
    let w = (ext.x * s).ceil() as usize + 3;
    let h = (ext.y * s).ceil() as usize + 3;
    let mut core = vec![false; w * h];
    let mark = |x: f32, y: f32, core: &mut Vec<bool>| {
        let (cx, cy) = (x.floor().clamp(0.0, (w - 1) as f32) as usize, y.floor().clamp(0.0, (h - 1) as f32) as usize);
        core[cy * w + cx] = true;
    };
    for (_, t) in c {
        let q = t.map(|p| chart_point(p, e, turn) * s + Vec2::ONE);
        for p in q {
            mark(p.x, p.y, &mut core);
        }
        let area = (q[1] - q[0]).perp_dot(q[2] - q[0]);
        if area.abs() < 1e-9 {
            continue;
        }
        let (mn, mx) = (q[0].min(q[1]).min(q[2]), q[0].max(q[1]).max(q[2]));
        for sy in (mn.y * 4.0).floor() as i32..=(mx.y * 4.0).ceil() as i32 {
            for sx in (mn.x * 4.0).floor() as i32..=(mx.x * 4.0).ceil() as i32 {
                let p = Vec2::new((sx as f32 + 0.5) / 4.0, (sy as f32 + 0.5) / 4.0);
                let w1 = (p - q[0]).perp_dot(q[2] - q[0]) / area;
                let w2 = (q[1] - q[0]).perp_dot(p - q[0]) / area;
                if w1 >= -0.01 && w2 >= -0.01 && w1 + w2 <= 1.01 {
                    mark(p.x, p.y, &mut core);
                }
            }
        }
    }
    let mut cells = Vec::new();
    for y in 0..h {
        for x in 0..w {
            let near = (y.saturating_sub(1)..=(y + 1).min(h - 1)).any(|yy| (x.saturating_sub(1)..=(x + 1).min(w - 1)).any(|xx| core[yy * w + xx]));
            if near {
                cells.push((x as u16, y as u16));
            }
        }
    }
    (w, h, cells)
}

/// Packs the charts' real shapes into a `gw` x `gh` cell grid: biggest first, each at its
/// lowest, then leftmost free position, turned by 90 degrees when that sits lower.
pub(crate) fn pack_shapes(charts: &[Chart], extents: &[Vec2], d: f32, gw: u32, gh: u32) -> Option<(Vec<Place>, u32)> {
    pack_masks(&chart_masks(charts, extents, d), gw, gh)
}

/// Both orientations of a chart's cell mask ([`chart_mask`]).
pub(crate) type Masks = [(usize, usize, Vec<(u16, u16)>); 2];

/// The masks of every chart at density `d`: what [`pack_masks`] places. They do not depend on
/// the grid, so the search over texture sizes makes them once.
pub(crate) fn chart_masks(charts: &[Chart], extents: &[Vec2], d: f32) -> Vec<Masks> {
    charts.iter().zip(extents).map(|(c, e)| [chart_mask(c, *e, d, false), chart_mask(c, *e, d, true)]).collect()
}

/// The cells the charts need at least (each in its smaller orientation): a grid with fewer cells
/// cannot hold them.
pub(crate) fn least_cells(masks: &[Masks]) -> usize {
    masks.iter().map(|m| m[0].2.len().min(m[1].2.len())).sum()
}

/// [`pack_shapes`] for masks made before.
pub(crate) fn pack_masks(masks: &[Masks], gw: u32, gh: u32) -> Option<(Vec<Place>, u32)> {
    let (gw, gh) = (gw as usize, gh as usize);
    let mut order: Vec<usize> = (0..masks.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(masks[i][0].2.len()));
    let mut grid = vec![false; gw * gh];
    let mut out = vec![Place { x: 0, y: 0, turn: false }; masks.len()];
    let mut used = 0;
    for ci in order {
        let mut best: Option<(usize, usize, usize)> = None;
        for (ti, (mw, mh, cells)) in masks[ci].iter().enumerate() {
            if *mw > gw || *mh > gh {
                continue;
            }
            'search: for y in 0..=gh - mh {
                if best.is_some_and(|b| b.0 <= y) {
                    break;
                }
                for x in 0..=gw - mw {
                    if cells.iter().all(|&(cx, cy)| !grid[(y + cy as usize) * gw + x + cx as usize]) {
                        best = Some((y, x, ti));
                        break 'search;
                    }
                }
            }
        }
        let (y, x, ti) = best?;
        let (_, mh, cells) = &masks[ci][ti];
        for &(cx, cy) in cells {
            grid[(y + cy as usize) * gw + x + cx as usize] = true;
        }
        out[ci] = Place { x: x as u32, y: y as u32, turn: ti == 1 };
        used = used.max(y + mh);
    }
    Some((out, used as u32))
}

pub(crate) fn unwrap(m: &Lod, density: f32, max_size: u32) -> Unwrap {
    let nf = m.tris.len();
    let mut weld: HashMap<[i64; 3], u32> = HashMap::new();
    let wid: Vec<u32> = m
        .pos
        .iter()
        .map(|p| {
            let k = [(p.x * 10.0).round() as i64, (p.y * 10.0).round() as i64, (p.z * 10.0).round() as i64];
            let n = weld.len() as u32;
            *weld.entry(k).or_insert(n)
        })
        .collect();
    let mut edges: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    for (f, t) in m.tris.iter().enumerate() {
        for k in 0..3 {
            let (a, b) = (wid[t[k] as usize], wid[t[(k + 1) % 3] as usize]);
            edges.entry((a.min(b), a.max(b))).or_default().push(f);
        }
    }
    let fnorm: Vec<Vec3> = m.tris.iter().map(|t| (m.pos[t[1] as usize] - m.pos[t[0] as usize]).cross(m.pos[t[2] as usize] - m.pos[t[0] as usize])).collect();
    let mut order: Vec<usize> = (0..nf).collect();
    order.sort_by(|a, b| fnorm[*b].length().total_cmp(&fnorm[*a].length()));
    let cos_limit = CHART_CONE_DEGREES.to_radians().cos();
    let mut chart_of = vec![usize::MAX; nf];
    let mut charts: Vec<Chart> = Vec::new();
    for &seed in &order {
        if chart_of[seed] != usize::MAX {
            continue;
        }
        let n0 = fnorm[seed].normalize_or(Vec3::Z);
        let (e1, e2) = basis(n0);
        let proj = |f: usize| m.tris[f].map(|i| Vec2::new(m.pos[i as usize].dot(e1), m.pos[i as usize].dot(e2)));
        let ci = charts.len();
        let mut faces = vec![(seed, proj(seed))];
        chart_of[seed] = ci;
        let mut queue: VecDeque<usize> = VecDeque::new();
        let push_nb = |f: usize, q: &mut VecDeque<usize>| {
            let t = m.tris[f];
            for k in 0..3 {
                let (a, b) = (wid[t[k] as usize], wid[t[(k + 1) % 3] as usize]);
                for &g in &edges[&(a.min(b), a.max(b))] {
                    q.push_back(g);
                }
            }
        };
        push_nb(seed, &mut queue);
        let mut tries = 0;
        while let Some(f) = queue.pop_front() {
            tries += 1;
            if chart_of[f] != usize::MAX || tries > nf * 8 {
                continue;
            }
            if fnorm[f].normalize_or(Vec3::Z).dot(n0) < cos_limit {
                continue;
            }
            let p = proj(f);
            if (p[1] - p[0]).perp_dot(p[2] - p[0]) <= 1e-4 {
                continue;
            }
            if faces.iter().any(|(_, q)| overlap(&p, q, 0.01)) {
                continue;
            }
            chart_of[f] = ci;
            faces.push((f, p));
            push_nb(f, &mut queue);
        }
        charts.push(faces);
    }
    // Each chart turned to its smallest bounding box and moved to the origin.
    let mut extents = Vec::with_capacity(charts.len());
    for c in &mut charts {
        let mut best = (f32::MAX, 0f32);
        for step in 0..30 {
            let a = (step as f32 * 3.0).to_radians();
            let r = Vec2::from_angle(a);
            let (mut mn, mut mx) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
            for (_, p) in c.iter() {
                for q in p {
                    let q = r.rotate(*q);
                    mn = mn.min(q);
                    mx = mx.max(q);
                }
            }
            let area = (mx - mn).x * (mx - mn).y;
            if area < best.0 {
                best = (area, a);
            }
        }
        let r = Vec2::from_angle(best.1);
        let (mut mn, mut mx) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
        for (_, p) in c.iter_mut() {
            for q in p.iter_mut() {
                *q = r.rotate(*q);
                mn = mn.min(*q);
                mx = mx.max(*q);
            }
        }
        for (_, p) in c.iter_mut() {
            for q in p.iter_mut() {
                *q -= mn;
            }
        }
        extents.push(mx - mn);
    }
    // Texture size and density: grow the square, then lower the density at the cap.
    let mut d = density;
    let mut size = MIN_TEXTURE_SIZE;
    // The masks at the target density serve every size tried; sizes whose grid has fewer cells
    // than the charts cover cannot hold them and are not tried.
    let masks = chart_masks(&charts, &extents, d);
    let need = least_cells(&masks);
    let (placed, used) = loop {
        let cells = (size / BLOCK) as usize * (size / BLOCK) as usize;
        if cells >= need
            && let Some(p) = pack_masks(&masks, size / BLOCK, size / BLOCK)
        {
            break p;
        }
        if size < max_size {
            size *= 2;
            continue;
        }
        let (mut lo, mut hi) = (0.0f32, d);
        for _ in 0..12 {
            let mid = (lo + hi) * 0.5;
            if pack_shapes(&charts, &extents, mid, size / BLOCK, size / BLOCK).is_some() { lo = mid } else { hi = mid }
        }
        d = lo;
        match pack_shapes(&charts, &extents, d, size / BLOCK, size / BLOCK) {
            Some(p) => break p,
            None => break (vec![Place { x: 0, y: 0, turn: false }; charts.len()], size / BLOCK),
        }
    };
    let height = (used * BLOCK).next_power_of_two().max(4);
    let mut verts = Vec::new();
    let mut vmap: HashMap<(usize, u32), u32> = HashMap::new();
    let mut tris = vec![[0u32; 3]; nf];
    for (ci, c) in charts.iter().enumerate() {
        let pl = placed[ci];
        let off = Vec2::new(((pl.x + 1) * BLOCK) as f32, ((pl.y + 1) * BLOCK) as f32);
        for (f, p) in c {
            for k in 0..3 {
                let src = m.tris[*f][k];
                let uv = (off + chart_point(p[k], extents[ci], pl.turn) * d) / Vec2::new(size as f32, height as f32);
                let id = *vmap.entry((ci, src)).or_insert_with(|| {
                    verts.push((src, uv));
                    (verts.len() - 1) as u32
                });
                tris[*f][k] = id;
            }
        }
    }
    Unwrap { verts, tris, width: size, height, density: d, charts: charts.len() }
}
