//! Prints a hash of the tree LOD levels and the billboard-cloud plan of a synthetic model, for
//! comparing two source trees: `cargo run -p lodforge-treemodel --example parity_treemodel`.

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../nif/examples/support/parity_scene.rs"));

use lodforge_treemodel::{Kind, cloud, collect, levels, split, write};

fn main() {
    let nif = parity_scene();
    let shapes = collect(&nif);
    println!("treemodel shapes: {:016x} {:?}", fnv(format!("{shapes:?}").as_bytes()), shapes.iter().map(|s| (s.block, s.name.as_str(), s.triangles)).collect::<Vec<_>>());
    let mut notes = split::Notes::default();
    let parts = split(&nif, &shapes, &|_| None, &mut notes);
    println!("treemodel parts: {:016x} notes {:?}", fnv(format!("{parts:?}").as_bytes()), notes.0);
    let built = levels::build(&nif, &shapes, &parts, &levels::DEFAULT_LEVELS);
    for (k, level) in built.iter().enumerate() {
        let mut n = Vec::new();
        match write::level_nif(&nif, &shapes, level, &mut n) {
            Some(out) => {
                let bytes = out.to_bytes().expect("written");
                println!("treemodel level {k}: {} bytes {:016x} crown {} trunk {} notes {n:?}", bytes.len(), fnv(&bytes), level.triangles(Kind::Crown), level.triangles(Kind::Trunk));
            }
            None => println!("treemodel level {k}: empty"),
        }
    }
    let crown: Vec<&levels::LevelPart> = built[0].parts.iter().collect();
    let tiles = cloud::plan(&nif, &shapes, &crown, &cloud::CloudParams::default());
    let sizes: Vec<(u32, u32)> = tiles.iter().map(|t| (t.width, t.height)).collect();
    let (place, atlas) = cloud::pack(&sizes);
    let quads = cloud::quads(&tiles, &place, atlas);
    let mut h = Vec::new();
    for t in &tiles {
        h.extend_from_slice(&t.nif.to_bytes().expect("tile"));
        h.extend_from_slice(format!("{:?}", (t.u, t.v, t.n, t.d, t.a0, t.a1, t.b0, t.b1, t.width, t.height, t.triangles)).as_bytes());
    }
    println!("treemodel cloud: {} tiles {:016x} atlas {atlas:?} quads {:016x}", tiles.len(), fnv(&h), fnv(format!("{quads:?}").as_bytes()));
}
