//! Diagnostic: one pack mesh as a Wavefront OBJ (positions and triangles), with its surface area.
//! `cargo run --release --example pack_obj -- <Data folder> <StaticMeshes.bin|TreeMeshes.bin> <model substring> <out.obj>`
use std::io::Write;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let data = std::path::Path::new(&a[1]);
    let p = lodforge_instances::meshpack::MeshPack::from_bytes(&std::fs::read(data.join("SKSE/Plugins/LODForgeRuntime").join(&a[2])).unwrap()).unwrap();
    let q = a[3].to_ascii_lowercase();
    let m = p.meshes.iter().find(|m| m.model.to_ascii_lowercase().contains(&q)).expect("no such model");
    let mut out = std::io::BufWriter::new(std::fs::File::create(&a[4]).unwrap());
    let (mut n, mut area) = (0u32, 0.0f64);
    for c in &p.clusters[m.first_cluster as usize..(m.first_cluster + m.cluster_count) as usize] {
        for t in 0..c.triangles as usize {
            let v: Vec<[f32; 3]> = (0..3).map(|k| p.vertices[p.indices[c.first_index as usize + t * 3 + k] as usize].pos).collect();
            for w in &v {
                writeln!(out, "v {} {} {}", w[0], w[1], w[2]).unwrap();
            }
            writeln!(out, "f {} {} {}", n * 3 + 1, n * 3 + 2, n * 3 + 3).unwrap();
            let (e1, e2) = ([v[1][0] - v[0][0], v[1][1] - v[0][1], v[1][2] - v[0][2]], [v[2][0] - v[0][0], v[2][1] - v[0][1], v[2][2] - v[0][2]]);
            let cr = [e1[1] * e2[2] - e1[2] * e2[1], e1[2] * e2[0] - e1[0] * e2[2], e1[0] * e2[1] - e1[1] * e2[0]];
            area += f64::from((cr[0] * cr[0] + cr[1] * cr[1] + cr[2] * cr[2]).sqrt()) * 0.5;
            n += 1;
        }
    }
    println!("{}: {n} triangles, area {area:.0}", m.model);
}
