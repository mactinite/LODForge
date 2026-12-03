//! Diagnostic: the shapes of NIF files with their material facts.
//! `cargo run --release -p lodforge-lodmodel --example shapes -- a.nif ...`
use lodforge_nif::Block;

fn main() {
    for path in std::env::args().skip(1) {
        let nif = lodforge_nif::parse(&std::fs::read(&path).unwrap()).unwrap();
        println!("{path}");
        for b in &nif.blocks {
            let Block::TriShape(s) = b else { continue };
            let sh = s.shader_property.and_then(|i| if let Block::LightingShader(l) = &nif.blocks[i as usize] { Some(l) } else { None });
            let tex = sh.and_then(|l| l.texture_set).and_then(|i| if let Block::TextureSet(t) = &nif.blocks[i as usize] { t.first().cloned() } else { None }).unwrap_or_default();
            let alpha = s.alpha_property.and_then(|i| if let Block::Alpha { flags, threshold, .. } = &nif.blocks[i as usize] { Some((*flags, *threshold)) } else { None });
            let amin = s.colors.iter().map(|c| c[3]).min();
            let (mut ulo, mut uhi, mut vlo, mut vhi) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
            for uv in &s.uvs {
                ulo = ulo.min(uv[0]);
                uhi = uhi.max(uv[0]);
                vlo = vlo.min(uv[1]);
                vhi = vhi.max(uv[1]);
            }
            println!(
                "  {:6} tris  alpha {:?}  vertex alpha min {:?}  flags1 {:08x} flags2 {:08x} type {}  uv {:.2}..{:.2} x {:.2}..{:.2}  {}  [{}]",
                s.triangles.len(),
                alpha,
                amin,
                sh.map_or(0, |l| l.flags1),
                sh.map_or(0, |l| l.flags2),
                sh.map_or(0, |l| l.shader_type),
                ulo,
                uhi,
                vlo,
                vhi,
                tex,
                s.av.net.name.clone().unwrap_or_default()
            );
        }
    }
}
