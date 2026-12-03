//! Diagnostic: what the triangles of one pack mesh sample on their atlas pages. Per page: triangles,
//! the share whose centroid lands on a texel below the page's alpha threshold (drawn as a hole),
//! mean colour and the UV box.
//! `cargo run --release --example pack_alpha -- <Data folder> <StaticMeshes.bin|TreeMeshes.bin> <model substring>`
use std::collections::BTreeMap;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let data = std::path::Path::new(&a[1]);
    let p = lodforge_instances::meshpack::MeshPack::from_bytes(&std::fs::read(data.join("SKSE/Plugins/LODForgeRuntime").join(&a[2])).unwrap()).unwrap();
    let q = a[3].to_ascii_lowercase();
    let mut pages: BTreeMap<u16, (u32, u32, lodforge_dds::Image)> = BTreeMap::new();
    for m in p.meshes.iter().filter(|m| m.model.to_ascii_lowercase().contains(&q)) {
        println!("{} ({} triangles)", m.model, m.triangles);
        // page -> (triangles, holes, rgb sum, uv box)
        let mut stat: BTreeMap<u16, (u32, u32, [f64; 3], [f32; 4])> = BTreeMap::new();
        let mut hole: BTreeMap<u16, (f64, f64)> = BTreeMap::new();
        for c in &p.clusters[m.first_cluster as usize..(m.first_cluster + m.cluster_count) as usize] {
            let page = &p.pages[c.page as usize];
            let img = pages.entry(c.page).or_insert_with(|| {
                let bytes = std::fs::read(data.join(page.albedo.replace('\\', "/"))).unwrap_or_else(|_| panic!("page {}", page.albedo));
                let info = lodforge_dds::parse(&bytes).unwrap();
                let img = lodforge_dds::decode(&bytes, &info, 0).unwrap();
                (img.width, img.height, img)
            });
            let e = stat.entry(c.page).or_insert((0, 0, [0.0; 3], [f32::MAX, f32::MAX, f32::MIN, f32::MIN]));
            for t in 0..c.triangles as usize {
                let uv: Vec<[f32; 2]> = (0..3)
                    .map(|k| {
                        let v = &p.vertices[p.indices[c.first_index as usize + t * 3 + k] as usize];
                        [f32::from(v.uv[0]) / 65535.0, f32::from(v.uv[1]) / 65535.0]
                    })
                    .collect();
                let (u, v) = ((uv[0][0] + uv[1][0] + uv[2][0]) / 3.0, (uv[0][1] + uv[1][1] + uv[2][1]) / 3.0);
                for w in &uv {
                    e.3 = [e.3[0].min(w[0]), e.3[1].min(w[1]), e.3[2].max(w[0]), e.3[3].max(w[1])];
                }
                let (x, y) = (((u * img.0 as f32) as u32).min(img.0 - 1), ((v * img.1 as f32) as u32).min(img.1 - 1));
                let px = &img.2.rgba[((y * img.0 + x) * 4) as usize..][..4];
                e.0 += 1;
                e.1 += u32::from(px[3] < page.alpha_threshold);
                // Area share below the threshold: a grid of points inside the triangle, weighted by its 3D area.
                let pos: Vec<[f32; 3]> = (0..3).map(|k| p.vertices[p.indices[c.first_index as usize + t * 3 + k] as usize].pos).collect();
                let (e1, e2) = ([pos[1][0] - pos[0][0], pos[1][1] - pos[0][1], pos[1][2] - pos[0][2]], [pos[2][0] - pos[0][0], pos[2][1] - pos[0][1], pos[2][2] - pos[0][2]]);
                let cr = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
                let area = f64::from((cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt()) * 0.5;
                let (mut below, mut total) = (0u32, 0u32);
                for i in 0..12 {
                    for j in 0..12 - i {
                        let (a, b) = ((i as f32 + 0.33) / 12.0, (j as f32 + 0.33) / 12.0);
                        let (su, sv) = (uv[0][0] + (uv[1][0] - uv[0][0]) * a + (uv[2][0] - uv[0][0]) * b, uv[0][1] + (uv[1][1] - uv[0][1]) * a + (uv[2][1] - uv[0][1]) * b);
                        let (sx, sy) = (((su * img.0 as f32) as u32).min(img.0 - 1), ((sv * img.1 as f32) as u32).min(img.1 - 1));
                        total += 1;
                        below += u32::from(img.2.rgba[((sy * img.0 + sx) * 4 + 3) as usize] < page.alpha_threshold);
                    }
                }
                let h = hole.entry(c.page).or_insert((0.0f64, 0.0f64));
                h.0 += area;
                h.1 += area * f64::from(below) / f64::from(total);
                for k in 0..3 {
                    e.2[k] += f64::from(px[k]);
                }
            }
        }
        for (page, (n, holes, rgb, b)) in &stat {
            println!("  page {page:3}: {:.2}% of the area below the alpha threshold", hole[page].1 / hole[page].0.max(1.0) * 100.0);
            let pg = &p.pages[*page as usize];
            println!(
                "  page {page:3} {} class {} threshold {}: {n} triangles, {holes} on a hole, mean rgb {:.0} {:.0} {:.0}, uv {:.4}..{:.4} x {:.4}..{:.4}",
                pg.albedo.rsplit('\\').next().unwrap_or(""),
                pg.class,
                pg.alpha_threshold,
                rgb[0] / f64::from(*n),
                rgb[1] / f64::from(*n),
                rgb[2] / f64::from(*n),
                b[0],
                b[2],
                b[1],
                b[3]
            );
        }
    }
}
