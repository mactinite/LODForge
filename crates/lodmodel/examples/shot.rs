//! Diagnostic: flat-shaded orthographic views of NIF models, one row per file (side, front, top,
//! diagonal). Front faces are grey, back faces red, so a hole in a closed hull shows as red.
//! `cargo run --release -p lodforge-lodmodel --example shot -- out.png a.nif b.nif ...`
use lodforge_nif::scene::{WalkPolicy, Xf, walk};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `SHOT_CELL=900`: pixels per view. `SHOT_VIEW=rx,ry,rz,ux,uy,uz`: replaces the first view (right, up).
    // `SHOT_CULL=1`: back faces are not drawn (as in game), so a hole shows what is behind it.
    let cell = std::env::var("SHOT_CELL").ok().and_then(|v| v.parse().ok()).unwrap_or(420usize);
    let cull = std::env::var("SHOT_CULL").is_ok();
    let zmin: Option<f32> = std::env::var("SHOT_ZMIN").ok().and_then(|v| v.parse().ok());
    let mut views: [([f32; 3], [f32; 3]); 4] = [([1.0, 0.0, 0.0], [0.0, 0.0, 1.0]), ([0.0, 1.0, 0.0], [0.0, 0.0, 1.0]), ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]), ([std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2, 0.0], [0.3, 0.3, 0.9])];
    if let Some(v) = std::env::var("SHOT_VIEW").ok().map(|v| v.split(',').filter_map(|x| x.parse::<f32>().ok()).collect::<Vec<_>>()).filter(|v| v.len() == 6) {
        views[0] = ([v[0], v[1], v[2]], [v[3], v[4], v[5]]);
    }
    let (w, h) = (cell * views.len(), cell * (args.len() - 1));
    let mut img = vec![30u8; w * h * 3];
    for (row, path) in args[1..].iter().enumerate() {
        let nif = lodforge_nif::parse(&std::fs::read(path).unwrap()).unwrap();
        let mut tris: Vec<[[f32; 3]; 3]> = Vec::new();
        // `SHOT_SHAPES=2,5`: only these shapes, by their order in the walk.
        let only: Option<Vec<usize>> = std::env::var("SHOT_SHAPES").ok().map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect());
        let mut index = 0usize;
        walk(&nif, &WalkPolicy::LOD_MODEL, Xf::IDENTITY, &mut |_, n, p, root| if root { *p } else { Xf::of(&n.av.transform).then(p) }, &mut |_, s, p, root| {
            index += 1;
            if only.as_ref().is_some_and(|o| !o.contains(&(index - 1))) {
                return;
            }
            let x = if root { *p } else { Xf::of(&s.av.transform).then(p) };
            // `SHOT_UV=u0,v0,u1,v1`: only triangles whose first vertex has its UV in this window.
            let uvw: Option<Vec<f32>> = std::env::var("SHOT_UV").ok().map(|v| v.split(',').filter_map(|x| x.parse().ok()).collect());
            for t in &s.triangles {
                if let Some(w) = uvw.as_ref().filter(|w| w.len() == 4) {
                    let uv = s.uvs.get(t[0] as usize).copied().unwrap_or([-9.0, -9.0]);
                    if uv[0] < w[0] || uv[0] > w[2] || uv[1] < w[1] || uv[1] > w[3] {
                        continue;
                    }
                }
                tris.push(t.map(|i| x.point(s.positions[i as usize])));
            }
        });
        // `SHOT_BOX=x0,y0,x1,y1`: only triangles whose centroid lies in this box (model space).
        if let Some(b) = std::env::var("SHOT_BOX").ok().map(|v| v.split(',').filter_map(|x| x.parse::<f32>().ok()).collect::<Vec<_>>()).filter(|b| b.len() == 4) {
            let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
            for t in &tris {
                for v in t {
                    for k in 0..3 {
                        lo[k] = lo[k].min(v[k]);
                        hi[k] = hi[k].max(v[k]);
                    }
                }
            }
            println!("  bounds {lo:?} .. {hi:?}");
            tris.retain(|t| {
                let c = [(t[0][0] + t[1][0] + t[2][0]) / 3.0, (t[0][1] + t[1][1] + t[2][1]) / 3.0];
                c[0] >= b[0] && c[0] <= b[2] && c[1] >= b[1] && c[1] <= b[3]
            });
        }
        println!("{path}: {} triangles", tris.len());
        for (col, (right, up)) in views.iter().enumerate() {
            let d = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            let fwd = [right[1] * up[2] - right[2] * up[1], right[2] * up[0] - right[0] * up[2], right[0] * up[1] - right[1] * up[0]];
            let (mut lo, mut hi) = ([f32::MAX; 2], [f32::MIN; 2]);
            for p in tris.iter().flatten() {
                let q = [d(*p, *right), d(*p, *up)];
                for k in 0..2 {
                    lo[k] = lo[k].min(q[k]);
                    hi[k] = hi[k].max(q[k]);
                }
            }
            let scale = (cell as f32 - 16.0) / (hi[0] - lo[0]).max(hi[1] - lo[1]).max(1e-3);
            let mut depth = vec![f32::MAX; cell * cell];
            for t in &tris {
                let q = t.map(|p| [(d(p, *right) - lo[0]) * scale + 8.0, (hi[1] - d(p, *up)) * scale + 8.0, d(p, fwd)]);
                let e1 = [t[1][0] - t[0][0], t[1][1] - t[0][1], t[1][2] - t[0][2]];
                let e2 = [t[2][0] - t[0][0], t[2][1] - t[0][1], t[2][2] - t[0][2]];
                let mut n = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                let l = d(n, n).sqrt().max(1e-9);
                n = n.map(|v| v / l);
                // The camera looks along `fwd`; smaller depth is nearer.
                let front = d(n, fwd) < 0.0;
                if cull && !front {
                    continue;
                }
                let lit = 0.35 + 0.65 * d(n, [0.4, -0.5, 0.77]).abs();
                let c = if front { [200.0 * lit, 200.0 * lit, 200.0 * lit] } else { [230.0 * lit, 40.0, 40.0] };
                let (x0, x1) = (q.iter().map(|v| v[0]).fold(f32::MAX, f32::min).floor().max(0.0) as usize, q.iter().map(|v| v[0]).fold(f32::MIN, f32::max).ceil().min(cell as f32 - 1.0) as usize);
                let (y0, y1) = (q.iter().map(|v| v[1]).fold(f32::MAX, f32::min).floor().max(0.0) as usize, q.iter().map(|v| v[1]).fold(f32::MIN, f32::max).ceil().min(cell as f32 - 1.0) as usize);
                let area = (q[1][0] - q[0][0]) * (q[2][1] - q[0][1]) - (q[2][0] - q[0][0]) * (q[1][1] - q[0][1]);
                if area.abs() < 1e-9 {
                    continue;
                }
                for y in y0..=y1 {
                    for x in x0..=x1 {
                        let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                        let w0 = ((q[1][0] - px) * (q[2][1] - py) - (q[2][0] - px) * (q[1][1] - py)) / area;
                        let w1 = ((q[2][0] - px) * (q[0][1] - py) - (q[0][0] - px) * (q[2][1] - py)) / area;
                        let w2 = 1.0 - w0 - w1;
                        if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                            continue;
                        }
                        let z = w0 * q[0][2] + w1 * q[1][2] + w2 * q[2][2];
                        // `SHOT_ZMIN=-14000`: nothing below this height is drawn (a water plane).
                        if zmin.is_some_and(|m| w0 * t[0][2] + w1 * t[1][2] + w2 * t[2][2] < m) {
                            continue;
                        }
                        if z < depth[y * cell + x] {
                            depth[y * cell + x] = z;
                            let o = ((row * cell + y) * w + col * cell + x) * 3;
                            for k in 0..3 {
                                img[o + k] = c[k] as u8;
                            }
                        }
                    }
                }
            }
        }
    }
    let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(&args[0]).unwrap()), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&img).unwrap();
}
