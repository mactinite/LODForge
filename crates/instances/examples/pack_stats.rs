//! Size statistics of a mesh pack: vertices, triangles, vertex sharing, cluster padding.
//! `pack_stats <StaticMeshes.bin>`
use std::collections::{HashMap, HashSet};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let p = lodforge_instances::meshpack::MeshPack::from_bytes(&std::fs::read(&a[1]).unwrap()).unwrap();
    let tris: u64 = p.meshes.iter().map(|m| m.triangles as u64).sum();
    let verts = p.vertices.len() as u64;
    println!("meshes {} clusters {} vertices {} triangles {} indices {} pages {}", p.meshes.len(), p.clusters.len(), verts, tris, p.indices.len(), p.pages.len());
    println!("vertices per triangle {:.2}; index slots used {:.1}%", verts as f64 / tris as f64, 100.0 * (tris * 3) as f64 / p.indices.len() as f64);
    let (mut referenced, mut unique_exact, mut unique_pos, mut max_span, mut span_over_255, mut span_over_65535) = (0u64, 0u64, 0u64, 0u32, 0u64, 0u64);
    let mut cluster_unique = 0u64;
    let mut by_ext: HashMap<String, (u64, u64, u64)> = HashMap::new();
    let mut hist = [0u64; 8];
    for m in &p.meshes {
        let fv = m.first_vertex as usize;
        let vs = &p.vertices[fv..fv + m.vertex_count as usize];
        let mut used = HashSet::new();
        for c in &p.clusters[m.first_cluster as usize..(m.first_cluster + m.cluster_count) as usize] {
            let idx = &p.indices[c.first_index as usize..c.first_index as usize + c.triangles as usize * 3];
            let lo = *idx.iter().min().unwrap();
            let hi = *idx.iter().max().unwrap();
            let span = hi - lo;
            max_span = max_span.max(span);
            if span > 255 { span_over_255 += 1; }
            if span > 65535 { span_over_65535 += 1; }
            let cu: HashSet<u32> = idx.iter().copied().collect();
            cluster_unique += cu.len() as u64;
            used.extend(cu);
            hist[(c.triangles as usize - 1) / 8] += 1;
        }
        referenced += used.len() as u64;
        let key = |v: &lodforge_instances::meshpack::Vertex| (v.pos.map(f32::to_bits), v.normal, v.tangent, v.uv, v.color);
        let ue: HashSet<_> = vs.iter().map(key).collect();
        let up: HashSet<_> = vs.iter().map(|v| v.pos.map(f32::to_bits)).collect();
        unique_exact += ue.len() as u64;
        unique_pos += up.len() as u64;
        let name = m.model.to_ascii_lowercase();
        let tag = if name.contains("_lod_0") || name.contains("lod_0.") { "lod4" } else if name.contains("_lod_1") { "lod8" } else if name.contains("_lod_2") { "lod16" } else if name.contains("lod") { "lod?" } else { "full" };
        let e = by_ext.entry(tag.to_string()).or_default();
        e.0 += 1;
        e.1 += m.vertex_count as u64;
        e.2 += m.triangles as u64;
    }
    println!("vertices referenced by an index {} ({:.1}%)", referenced, 100.0 * referenced as f64 / verts as f64);
    println!("distinct vertices per mesh (all attributes) {} ({:.1}%), distinct positions {} ({:.1}%)", unique_exact, 100.0 * unique_exact as f64 / verts as f64, unique_pos, 100.0 * unique_pos as f64 / verts as f64);
    println!("sum of distinct vertices per cluster {} ({:.1} per cluster)", cluster_unique, cluster_unique as f64 / p.clusters.len() as f64);
    println!("cluster index span: max {max_span}, clusters over 255: {span_over_255}, over 65535: {span_over_65535}");
    println!("clusters by real triangles (1-8, 9-16, ... 57-64): {:?}", hist);
    let mut v: Vec<_> = by_ext.into_iter().collect();
    v.sort();
    for (k, (n, vc, t)) in v { println!("  {k}: meshes {n} vertices {vc} triangles {t}"); }
    let mut big: Vec<_> = p.meshes.iter().collect();
    big.sort_by_key(|m| std::cmp::Reverse(m.vertex_count));
    for m in big.iter().take(15) { println!("  {:9} verts {:9} tris  {}", m.vertex_count, m.triangles, m.model); }
    let top: u64 = big.iter().take(100).map(|m| m.vertex_count as u64).sum();
    println!("top 100 meshes hold {:.1}% of the vertices", 100.0 * top as f64 / verts as f64);
}
