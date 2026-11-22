//! Prints a hash of the scene loaded from a synthetic model (no GPU), for comparing two source
//! trees: `cargo run -p lodforge-texgen --example parity_texgen`.

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../nif/examples/support/parity_scene.rs"));

fn main() {
    let nif = parity_scene();
    let scene = lodforge_texgen::Scene::from_nif(&nif);
    println!("texgen scene: {} meshes {:016x} {:?}", scene.meshes.len(), fnv(format!("{:?}", scene.meshes).as_bytes()), scene.meshes.iter().map(|m| (m.diffuse.as_str(), m.positions.len(), m.indices.len())).collect::<Vec<_>>());
    println!("texgen bounds: {:?}", scene.bounds());
}
