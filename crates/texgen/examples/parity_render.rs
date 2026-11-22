//! Prints a hash of GPU renders of a synthetic model (billboards with and without supersampling,
//! rendered billboards, and a batch of same-size normal + depth views), for comparing two source
//! trees: `cargo run -p lodforge-texgen --example parity_render`. Needs a GPU adapter.

include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../nif/examples/support/parity_scene.rs"));

use std::collections::HashMap;

use lodforge_texgen::{Basis, Item, Job, Light, Pass, Renderer, Scene, Settings, TexData, View};

/// A 32 x 32 texture with mips: `f(x, y)` per texel, box-filtered.
fn texture(f: impl Fn(u32, u32) -> [u8; 4]) -> TexData {
    let mut size = 32u32;
    let mut level: Vec<u8> = (0..size * size).flat_map(|i| f(i % size, i / size)).collect();
    let mut mips = vec![level.clone()];
    while size > 1 {
        let half = size / 2;
        let mut next = Vec::with_capacity((half * half * 4) as usize);
        for y in 0..half {
            for x in 0..half {
                for c in 0..4 {
                    let at = |dx: u32, dy: u32| u32::from(level[(((y * 2 + dy) * size + x * 2 + dx) * 4 + c) as usize]);
                    next.push(((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8);
                }
            }
        }
        level = next;
        size = half;
        mips.push(level.clone());
    }
    TexData { width: 32, height: 32, mips, bc: None }
}

fn main() {
    let gpu = match lodforge_gpu::Gpu::new() {
        Ok(g) => g,
        Err(e) => {
            println!("render: no GPU adapter ({e})");
            return;
        }
    };
    println!("render adapter: {}", gpu.adapter_info.name);
    let scene = Scene::from_nif(&parity_scene());
    let mut tex: HashMap<String, TexData> = HashMap::new();
    tex.insert(r"textures\tree\bark.dds".into(), texture(|x, y| [(90 + x * 3) as u8, (60 + y * 2) as u8, 40, 255]));
    tex.insert(r"textures\tree\bark_n.dds".into(), texture(|x, y| [(110 + x) as u8, (140 - y) as u8, 235, 255]));
    tex.insert(r"textures\tree\leaves.dds".into(), texture(|x, y| [40, (120 + x * 4) as u8, 50, if (x / 4 + y / 4) % 2 == 0 { 255 } else { 0 }]));
    tex.insert(r"textures\tree\thing.dds".into(), texture(|x, y| [200, 180, (x * y % 255) as u8, if x > 8 { 255 } else { 30 }]));
    tex.insert(r"textures\tree\other.dds".into(), texture(|x, y| [(x * 8) as u8, 90, (y * 8) as u8, 255]));
    let mut all = Vec::new();
    for ss in [4u32, 1] {
        lodforge_texgen::render::set_supersample(ss);
        let renderer = Renderer::new(&gpu);
        let s = Settings::default();
        let item = Item { scene: &scene, textures: &tex, scale: 0.3 };
        for (k, b) in lodforge_texgen::make_billboards(&gpu, &renderer, &[item, item], &s, true).into_iter().enumerate() {
            match b {
                Some(b) => {
                    println!("render ss {ss} billboard {k}: {}x{} {:016x} normal {:016x} w {} d {} h {} z {}", b.width_px, b.height_px, fnv(&b.rgba), fnv(b.normal.as_deref().unwrap_or(&[])), b.width, b.depth, b.height, b.shift_z);
                    all.extend_from_slice(&b.rgba);
                }
                None => println!("render ss {ss} billboard {k}: none"),
            }
        }
        match lodforge_texgen::make_rendered_billboard(&gpu, &renderer, &scene, &tex, 0.3, &s, lodforge_texgen::TRUNK_YAWS) {
            Some(r) => {
                for (k, v) in r.views.iter().enumerate() {
                    println!("render ss {ss} rendered view {k}: {}x{} {:016x} normal {:016x}", v.width_px, v.height_px, fnv(&v.rgba), fnv(&v.normal));
                    all.extend_from_slice(&v.rgba);
                }
            }
            None => println!("render ss {ss} rendered: none"),
        }
        // A batch of views of one size from many directions, colour and normal + depth, as the
        // impostor bake sends them.
        let (lo, hi) = scene.bounds().expect("bounds");
        let c = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, (lo[2] + hi[2]) * 0.5];
        let r = 1500.0f32;
        let light = Light { direct: 0.0, ambient: 1.0, dir: [0.0, 0.0, 1.0], pbr_scale: 1.0, normal_pull: 0.0 };
        let mut jobs = Vec::new();
        for k in 0..12 {
            let b = Basis::from_yaw(k as f32 * 30.0);
            let dot = |a: [f32; 3]| a[0] * c[0] + a[1] * c[1] + a[2] * c[2];
            let basis = Basis { slab: (dot(b.toward) + r, 2.0 * r), mip_bias: -1.0, ..b };
            let view = View { yaw_deg: 0.0, x0: dot(b.right) - r, x1: dot(b.right) + r, z0: dot(b.up) - r, z1: dot(b.up) + r, width: 48, height: 48, basis: Some(basis) };
            jobs.push(Job { scene: &scene, textures: &tex, view, light, pass: Pass::Diffuse });
            jobs.push(Job { scene: &scene, textures: &tex, view, light, pass: Pass::ObjectNormalDepth });
        }
        for (k, img) in renderer.render_many(&gpu, &jobs).iter().enumerate() {
            all.extend_from_slice(img);
            if k < 4 {
                println!("render ss {ss} batch {k}: {} bytes {:016x}", img.len(), fnv(img));
            }
        }
        println!("render ss {ss} all so far: {} bytes {:016x}", all.len(), fnv(&all));
    }
}
