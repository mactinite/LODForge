//! Prints a hash of every LOD level generated from a synthetic model, for comparing two source
//! trees (the output must not change with a refactor): `cargo run -p lodforge-lodmodel --example parity_lodmodel`.

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../nif/examples/support/parity_scene.rs"));

fn main() {
    let nif = parity_scene();
    for (k, p) in lodforge_lodmodel::LEVELS.iter().enumerate() {
        match lodforge_lodmodel::generate_nif(&nif, p, "parity") {
            Ok((out, st)) => {
                let bytes = out.to_bytes().expect("written");
                println!("lodmodel level {k}: {} bytes {:016x} {st:?}", bytes.len(), fnv(&bytes));
            }
            Err(e) => println!("lodmodel level {k}: {e:?}"),
        }
    }
    // A posed model: GroupB moved and turned, the rock scaled.
    let pose = lodforge_lodmodel::Pose::from_channels([
        lodforge_nif::anim::EndPose { node: "GroupB".into(), translation: Some([50.0, 600.0, 40.0]), rotation: Some(lodforge_nif::anim::euler_matrix([0.0, 0.3, 1.0])), scale: None },
        lodforge_nif::anim::EndPose { node: "Rock".into(), translation: None, rotation: None, scale: Some(1.4) },
    ]);
    let (out, st) = lodforge_lodmodel::generate_nif_posed(&nif, &lodforge_lodmodel::LEVELS[0], "posed", Some(&pose)).expect("posed");
    let bytes = out.to_bytes().expect("written");
    println!("lodmodel posed: {} bytes {:016x} {st:?}", bytes.len(), fnv(&bytes));
    // A tight error limit keeps many small parts in play (drop / lock / group paths).
    let tight = lodforge_lodmodel::LevelParams { max_error: 6.0, min_error: 2.0, ..lodforge_lodmodel::LEVELS[0] };
    let (out, st) = lodforge_lodmodel::generate_nif(&nif, &tight, "tight").expect("tight");
    let bytes = out.to_bytes().expect("written");
    println!("lodmodel tight: {} bytes {:016x} {st:?}", bytes.len(), fnv(&bytes));
}
