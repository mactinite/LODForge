//! Welds an existing mesh pack in place of rebuilding it: equal vertices of a mesh become one
//! (`MeshPack::weld`). Triangles, clusters and mesh indices stay as they were, so the statics and
//! dyn files written with the pack still match it.
//! `pack_weld <in.bin> <out.bin>`
use lodforge_instances::{meshpack::MeshPack, WriteOptions};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let bytes = std::fs::read(&a[1]).unwrap();
    let mut p = MeshPack::from_bytes(&bytes).unwrap();
    let before = p.clone();
    let removed = p.weld().unwrap();
    // Every index slot must still name a vertex equal to the one it named.
    assert_eq!(p.indices.len(), before.indices.len());
    for (i, (&n, &o)) in p.indices.iter().zip(&before.indices).enumerate() {
        assert!(p.vertices[n as usize] == before.vertices[o as usize], "index slot {i} changed its vertex");
    }
    let out = p.to_bytes(WriteOptions { zstd: None, crc: true }).unwrap();
    assert!(MeshPack::from_bytes(&out).unwrap() == p, "the welded pack reads back differently");
    std::fs::write(&a[2], &out).unwrap();
    println!("vertices {} -> {} ({} removed), file {:.1} -> {:.1} MB, buffers {:.1} -> {:.1} MB", before.vertices.len(), p.vertices.len(), removed,
        bytes.len() as f64 / 1048576.0, out.len() as f64 / 1048576.0, before.buffer_bytes() as f64 / 1048576.0, p.buffer_bytes() as f64 / 1048576.0);
}
