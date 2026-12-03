//! Diagnostic: per shape of a NIF / BTO, the triangles whose centroid lies in a box, their area and
//! how much of it faces down / up / sideways, with the UV box.
//! `cargo run --release -p lodforge-lodmodel --example box_faces -- <file> <x0> <y0> <x1> <y1>`
use lodforge_nif::scene::{WalkPolicy, Xf, walk};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let b: Vec<f32> = a[2..6].iter().map(|v| v.parse().unwrap()).collect();
    let nif = lodforge_nif::parse(&std::fs::read(&a[1]).unwrap()).unwrap();
    let mut index = 0usize;
    walk(&nif, &WalkPolicy::LOD_MODEL, Xf::IDENTITY, &mut |_, n, p, root| if root { *p } else { Xf::of(&n.av.transform).then(p) }, &mut |_, s, p, root| {
        index += 1;
        let x = if root { *p } else { Xf::of(&s.av.transform).then(p) };
        let (mut n, mut area, mut down, mut up) = (0usize, 0.0f64, 0.0f64, 0.0f64);
        let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
        // ZBANDS=<step>: area per band of the triangle's highest corner.
        let step: Option<f32> = std::env::var("ZBANDS").ok().and_then(|v| v.parse().ok());
        let mut bands: std::collections::BTreeMap<i32, (usize, f64)> = Default::default();
        for t in &s.triangles {
            let v = t.map(|i| x.point(s.positions[i as usize]));
            let c = [(v[0][0] + v[1][0] + v[2][0]) / 3.0, (v[0][1] + v[1][1] + v[2][1]) / 3.0];
            // Optional UV window (args 6..10: u0 v0 u1 v1) on the triangle's first vertex.
            if a.len() >= 10 {
                let w: Vec<f32> = a[6..10].iter().map(|v| v.parse().unwrap()).collect();
                let uv = s.uvs.get(t[0] as usize).copied().unwrap_or([-9.0, -9.0]);
                if uv[0] < w[0] || uv[0] > w[2] || uv[1] < w[1] || uv[1] > w[3] {
                    continue;
                }
            }
            if c[0] < b[0] || c[0] > b[2] || c[1] < b[1] || c[1] > b[3] {
                continue;
            }
            let (e, f) = ([v[1][0] - v[0][0], v[1][1] - v[0][1], v[1][2] - v[0][2]], [v[2][0] - v[0][0], v[2][1] - v[0][1], v[2][2] - v[0][2]]);
            let cr = [e[1] * f[2] - e[2] * f[1], e[2] * f[0] - e[0] * f[2], e[0] * f[1] - e[1] * f[0]];
            let ar = f64::from((cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt()) * 0.5;
            n += 1;
            area += ar;
            if let Some(st) = step {
                let top = v[0][2].max(v[1][2]).max(v[2][2]);
                let e = bands.entry((top / st).floor() as i32).or_default();
                e.0 += 1;
                e.1 += ar;
            }
            let nz = f64::from(cr[2]) * 0.5 / ar.max(1e-9);
            if nz < -0.5 {
                down += ar;
            } else if nz > 0.5 {
                up += ar;
            }
            for i in t {
                if let Some(uv) = s.uvs.get(*i as usize) {
                    lo = [lo[0].min(uv[0]), lo[1].min(uv[1])];
                    hi = [hi[0].max(uv[0]), hi[1].max(uv[1])];
                }
            }
        }
        if n > 0 {
            for (k, (c, ar)) in &bands {
                println!("    top z {:8.0}..: {c:5} tris, area {ar:9.0}", *k as f32 * step.unwrap());
            }
            println!("shape {:2}: {n:6} tris, area {area:9.0} (down {down:9.0}, up {up:9.0}), uv {:.4}..{:.4} x {:.4}..{:.4}", index - 1, lo[0], hi[0], lo[1], hi[1]);
        }
    });
}
