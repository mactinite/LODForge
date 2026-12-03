//! Diagnostic: what repeat tiling (`tiling::prepare`) does to each part of a generated LOD model:
//! triangles, surface area and how much of it kept its facing.
//! `cargo run --release -p lodforge-objlod --example tile_check -- a_lod_0.nif ...`
use lodforge_objlod::{mesh, reuv, tiling};

fn area_n(p: &mesh::MeshPart) -> (f64, [f64; 3]) {
    let (mut a, mut n) = (0.0f64, [0.0f64; 3]);
    for t in &p.triangles {
        let [x, y, z] = t.map(|i| p.positions[i as usize]);
        let (e, f) = ([y[0] - x[0], y[1] - x[1], y[2] - x[2]], [z[0] - x[0], z[1] - x[1], z[2] - x[2]]);
        let c = [e[1] * f[2] - e[2] * f[1], e[2] * f[0] - e[0] * f[2], e[0] * f[1] - e[1] * f[0]];
        a += f64::from((c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt()) * 0.5;
        for k in 0..3 {
            n[k] += f64::from(c[k]) * 0.5;
        }
    }
    (a, n)
}

fn main() {
    for path in std::env::args().skip(1) {
        let m = mesh::import(&path, &std::fs::read(&path).unwrap()).unwrap();
        println!("{path}");
        for p in &m.parts {
            let (a0, n0) = area_n(p);
            let reps = tiling::tile_repeats(&p.uvs);
            let (lo, hi) = p.uvs.iter().fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), u| ([lo[0].min(u[0]), lo[1].min(u[1])], [hi[0].max(u[0]), hi[1].max(u[1])]));
            print!("  {:28} {:5} tris area {:9.0} uv {:.2}..{:.2} x {:.2}..{:.2} needs_recut {} reps {:?}", p.textures[0].rsplit('\\').next().unwrap_or(""), p.triangles.len(), a0, lo[0], hi[0], lo[1], hi[1], reuv::needs_recut(&p.uvs, 0.001), reps);
            match reps.and_then(|r| tiling::prepare(p, r).map(|q| (r, q))) {
                Some((r, q)) => {
                    let (a1, n1) = area_n(&q);
                    let (ql, qh) = q.uvs.iter().fold(([f32::MAX; 2], [f32::MIN; 2]), |(lo, hi), u| ([lo[0].min(u[0]), lo[1].min(u[1])], [hi[0].max(u[0]), hi[1].max(u[1])]));
                    println!(" -> {} tris area {:.0} ({:+.2}%), normal sum {:.0?} was {:.0?}, uv {:.2}..{:.2} x {:.2}..{:.2} of tile {r:?}", q.triangles.len(), a1, (a1 / a0 - 1.0) * 100.0, n1, n0, ql[0], qh[0], ql[1], qh[1]);
                }
                None => println!(" -> not prepared"),
            }
        }
    }
}
