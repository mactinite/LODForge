//! Diagnostic: generates the three LOD levels of one full model next to `<out stem>`.
//! `cargo run --release -p lodforge-lodmodel --example gen -- full.nif out` writes out_lod_0.nif ...
//! `LODFORGE_LODMODEL_DEBUG=1` prints what each group's passes did.
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let nif = lodforge_nif::parse(&std::fs::read(&a[1]).unwrap()).unwrap();
    for (k, p) in lodforge_lodmodel::LEVELS.iter().enumerate() {
        let t = std::time::Instant::now();
        match lodforge_lodmodel::generate_nif(&nif, p, "gen") {
            Ok((bytes, st)) => {
                std::fs::write(format!("{}_lod_{k}.nif", a[2]), lodforge_nif::writer::write(&bytes).unwrap()).unwrap();
                println!("level {k}: {st:?} in {:.1} s", t.elapsed().as_secs_f32());
            }
            Err(e) => println!("level {k}: {e:?}"),
        }
    }
}
