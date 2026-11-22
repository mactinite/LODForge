//! Prints a hash of the detail bake of a synthetic rock (plain and PBR), for comparing two source
//! trees: `cargo run -p lodforge-detailbake --example parity_detailbake`.

use lodforge_detailbake::{Params, Source, Textures, bake};
use lodforge_gpu::{Bc7Quality, RgbaImage};
use lodforge_nif::{AvObject, Block, LightingShader, Nif, Node, ObjectNet, TriShape};

fn fnv(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A bumpy dome of `n` x `n` quads over a 1000-unit square, `bump` high.
fn dome(n: usize, bump: f32, z0: f32) -> TriShape {
    let mut s = TriShape { av: AvObject { net: ObjectNet::named("Rock"), ..Default::default() }, ..Default::default() };
    for j in 0..=n {
        for i in 0..=n {
            let (u, v) = (i as f32 / n as f32, j as f32 / n as f32);
            let h = 300.0 * (std::f32::consts::PI * u).sin() * (std::f32::consts::PI * v).sin() + bump * (17.0 * u).sin() * (13.0 * v).cos();
            s.positions.push([u * 1000.0, v * 1000.0, z0 + h]);
            s.uvs.push([u * 4.0, v * 4.0]);
            s.colors.push([(120.0 + 100.0 * u) as u8, (140.0 + 80.0 * v) as u8, 200, (255.0 * u) as u8]);
        }
    }
    let w = n as u16 + 1;
    for j in 0..n as u16 {
        for i in 0..n as u16 {
            let a = j * w + i;
            s.triangles.push([a, a + 1, a + w]);
            s.triangles.push([a + 1, a + w + 1, a + w]);
        }
    }
    s.update_vertex_desc();
    s
}

fn model(shapes: Vec<(TriShape, &str, Option<(u16, u8)>)>) -> Vec<u8> {
    let mut nif = Nif::new();
    nif.add_block(Block::Node(Node::default()));
    let mut children = Vec::new();
    for (mut s, tex, alpha) in shapes {
        let mut set = vec![String::new(); 9];
        set[0] = tex.to_string();
        set[1] = tex.replace(".dds", "_n.dds");
        set[5] = tex.replace(".dds", "_rmaos.dds");
        let ts = nif.add_block(Block::TextureSet(set));
        s.shader_property = Some(nif.add_block(Block::LightingShader(LightingShader { texture_set: Some(ts), flags2: 1 | (1 << 5), ..Default::default() })));
        if let Some((flags, threshold)) = alpha {
            s.alpha_property = Some(nif.add_block(Block::Alpha { net: ObjectNet::default(), flags, threshold }));
        }
        children.push(Some(nif.add_block(Block::TriShape(s))));
    }
    if let Block::Node(r) = &mut nif.blocks[0] {
        r.children = children;
    }
    nif.to_bytes().expect("model")
}

/// A 64 x 64 BC7 texture with mips: `f(x, y)` per texel.
fn texture(f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
    let rgba: Vec<u8> = (0..64 * 64).flat_map(|i| f(i % 64, i / 64)).collect();
    let chain = lodforge_dds::mips::chain(64, 64, &rgba, 7, lodforge_dds::mips::MipKind::Data, lodforge_dds::mips::Edge::Wrap);
    let blocks: Vec<Vec<u8>> = chain.iter().map(|(w, h, px)| lodforge_gpu::bc7_cpu::encode(&RgbaImage { width: *w, height: *h, rgba: px }, Bc7Quality::High)).collect();
    lodforge_dds::write_bc7(64, 64, &blocks)
}

fn main() {
    let files: Vec<(&str, Vec<u8>)> = vec![
        (r"textures\rock\a.dds", texture(|x, y| [(x * 4) as u8, (y * 3) as u8, ((x ^ y) * 4) as u8, 255])),
        (r"textures\rock\a_n.dds", texture(|x, y| [(128 + (x % 16) * 4) as u8, (128 - (y % 16) * 3) as u8, 230, 255])),
        (r"textures\rock\moss.dds", texture(|x, y| [40, 160, 50, if (x / 8 + y / 8) % 2 == 0 { 255 } else { 0 }])),
        (r"textures\pbr\rock\p.dds", texture(|x, y| [(200 - x * 2) as u8, (90 + y) as u8, 70, 255])),
        (r"textures\pbr\rock\p_n.dds", texture(|x, _| [(120 + x) as u8, 128, 240, 255])),
        (r"textures\pbr\rock\p_rmaos.dds", texture(|x, y| [(x * 3) as u8, 10, (255 - y * 2) as u8, 12])),
    ];
    let read = |p: &str| files.iter().find(|(n, _)| *n == p).map(|(_, b)| b.clone());
    let exists = |p: &str| files.iter().any(|(n, _)| *n == p);
    let tex = Textures::new(&read, &exists);
    for (name, diffuse, pbr) in [("plain", r"textures\rock\a.dds", false), ("pbr", r"textures\pbr\rock\p.dds", true)] {
        let mut overlay = dome(12, 0.0, 25.0);
        overlay.av.net = ObjectNet::named("Moss");
        let full = model(vec![(dome(48, 30.0, 0.0), diffuse, None), (overlay, r"textures\rock\moss.dds", Some((0x12EC, 128)))]);
        // The LOD model reaches past the full one on one side (misses fall back to its own texture).
        let mut low = dome(6, 0.0, -10.0);
        for p in &mut low.positions {
            p[0] = p[0] * 1.15 - 20.0;
        }
        let lod = model(vec![(low, diffuse, None)]);
        let full = lodforge_objlod::mesh::import("full.nif", &full).expect("full");
        let lod = lodforge_objlod::mesh::import("lod.nif", &lod).expect("lod");
        let src = Source::new(&full).expect("source");
        for (density, max_size) in [(0.2f32, 256u32), (0.6, 128)] {
            let p = Params { density, max_size, ao_rays: 12, ao_strength: 0.85, pbr };
            let b = bake(&src, &lod, &tex, &p, r"textures\out.dds", r"textures\out_n.dds").expect("bake");
            println!(
                "detailbake {name} {density}: {}x{} charts {} samples {} misses {} balance {} nif {:016x} diffuse {:016x} normal {:016x} rmaos {:?}",
                b.width,
                b.height,
                b.charts,
                b.samples,
                b.misses,
                b.ao_balance,
                fnv(&b.nif),
                fnv(&b.diffuse),
                fnv(&b.normal),
                b.rmaos.as_ref().map(|r| format!("{:016x}", fnv(r)))
            );
        }
    }
}
