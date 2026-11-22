// Shared by the `parity` examples of lodforge-lodmodel, -treemodel and -texgen (`include!`): a
// synthetic model that takes every branch the scene walkers differ in (nested transforms, a
// switch node, hidden blocks, a marker, a skinned shape without geometry, a reference cycle and a
// reference past the end), and FNV-1a for comparing output bytes between two source trees.

use lodforge_nif::{AvObject, Block, LightingShader, Nif, Node, ObjectNet, Transform, TriShape};

pub fn fnv(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// A UV sphere (`seg` x `rings`) with normals, UVs and vertex colours.
fn sphere(name: &str, c: [f32; 3], r: f32, seg: usize, rings: usize, uv_tiles: f32) -> TriShape {
    let mut s = TriShape { av: AvObject { net: ObjectNet::named(name), ..Default::default() }, ..Default::default() };
    for j in 0..=rings {
        let v = j as f32 / rings as f32;
        let phi = v * std::f32::consts::PI;
        for i in 0..=seg {
            let u = i as f32 / seg as f32;
            let th = u * std::f32::consts::TAU;
            // A bumpy radius so simplification has something to weigh.
            let rr = r * (1.0 + 0.08 * (5.0 * th).sin() * (3.0 * phi).sin());
            let n = [phi.sin() * th.cos(), phi.sin() * th.sin(), phi.cos()];
            s.positions.push([c[0] + rr * n[0], c[1] + rr * n[1], c[2] + rr * n[2]]);
            s.normals.push(n);
            s.uvs.push([u * uv_tiles, v * uv_tiles]);
            s.colors.push([(200.0 * u) as u8 + 40, (180.0 * v) as u8 + 60, 128, 255]);
        }
    }
    let w = (seg + 1) as u16;
    for j in 0..rings as u16 {
        for i in 0..seg as u16 {
            let a = j * w + i;
            s.triangles.push([a, a + w, a + 1]);
            s.triangles.push([a + 1, a + w, a + w + 1]);
        }
    }
    s.update_vertex_desc();
    s
}

/// `n` separate leaf cards scattered around `c`.
fn cards(name: &str, c: [f32; 3], n: usize, size: f32) -> TriShape {
    let mut s = TriShape { av: AvObject { net: ObjectNet::named(name), ..Default::default() }, ..Default::default() };
    let mut seed = 0x1234_5678u32;
    let mut rnd = || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        (seed >> 8) as f32 / (1u32 << 24) as f32
    };
    for _ in 0..n {
        let p = [c[0] + (rnd() - 0.5) * 600.0, c[1] + (rnd() - 0.5) * 600.0, c[2] + (rnd() - 0.5) * 500.0];
        let a = rnd() * std::f32::consts::TAU;
        let (dx, dy) = (a.cos() * size, a.sin() * size);
        let tilt = rnd() * size;
        let b = s.positions.len() as u16;
        s.positions.extend([[p[0] - dx, p[1] - dy, p[2]], [p[0] + dx, p[1] + dy, p[2] + tilt], [p[0] + dx, p[1] + dy, p[2] + size * 2.0], [p[0] - dx, p[1] - dy, p[2] + size * 2.0 - tilt]]);
        s.uvs.extend([[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        s.normals.extend([[-a.sin(), a.cos(), 0.0]; 4]);
        s.triangles.extend([[b, b + 1, b + 2], [b, b + 2, b + 3]]);
    }
    s.update_vertex_desc();
    s
}

fn rot_z(deg: f32) -> [[f32; 3]; 3] {
    let (s, c) = deg.to_radians().sin_cos();
    [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
}

/// The model. Block layout: 0 root, then nodes and shapes with their shader blocks.
pub fn parity_scene() -> Nif {
    let mut nif = Nif::new();
    let mut types: Vec<&'static str> = Vec::new();
    fn add(nif: &mut Nif, types: &mut Vec<&'static str>, b: Block, t: &'static str) -> u32 {
        types.push(t);
        nif.add_block(b)
    }
    // Shape + texture set + shader (+ alpha property).
    fn shape(nif: &mut Nif, types: &mut Vec<&'static str>, mut s: TriShape, tex: &str, alpha: Option<(u16, u8)>, flags2: u32) -> u32 {
        let ts = add(nif, types, Block::TextureSet(vec![tex.to_string(), tex.replace(".dds", "_n.dds")]), "BSShaderTextureSet");
        let sh = add(nif, types, Block::LightingShader(LightingShader { texture_set: Some(ts), flags2, ..Default::default() }), "BSLightingShaderProperty");
        s.shader_property = Some(sh);
        if let Some((flags, threshold)) = alpha {
            s.alpha_property = Some(add(nif, types, Block::Alpha { net: ObjectNet::default(), flags, threshold }, "NiAlphaProperty"));
        }
        add(nif, types, Block::TriShape(s), "BSTriShape")
    }
    let node = |name: &str, t: Transform, flags: u32| Node { av: AvObject { net: ObjectNet::named(name), flags, transform: t, collision: None }, ..Default::default() };
    // 0: the root, with a transform of its own (the walkers leave it out).
    add(&mut nif, &mut types, Block::Node(node("Scene Root", Transform { translation: [500.0, 0.0, 0.0], rotation: rot_z(10.0), scale: 2.0 }, 14)), "BSFadeNode");
    // A: a transformed group with two materials and a pile of small parts.
    let a = add(&mut nif, &mut types, Block::Node(node("GroupA", Transform { translation: [100.0, -50.0, 20.0], rotation: rot_z(30.0), scale: 1.5 }, 14)), "NiNode");
    let trunk = shape(&mut nif, &mut types, sphere("TreeTrunk", [0.0, 0.0, 300.0], 260.0, 24, 16, 3.0), r"textures\tree\bark.dds", None, 1 | (1 << 5));
    let leaves = shape(&mut nif, &mut types, cards("TreeLeaves", [0.0, 0.0, 800.0], 120, 40.0), r"Data\Textures\tree\leaves.dds", Some((0x12EC, 128)), 1 | (1 << 4));
    let mixed = shape(&mut nif, &mut types, cards("Thing", [300.0, 100.0, 500.0], 30, 25.0), r"tree\thing.dds", Some((0x12EC, 100)), 1);
    let mut moved = sphere("Rock", [0.0, 0.0, 0.0], 120.0, 16, 10, 1.0);
    moved.av.transform = Transform { translation: [700.0, 300.0, 60.0], rotation: rot_z(-45.0), scale: 0.8 };
    let rock = shape(&mut nif, &mut types, moved, r"textures\tree\bark.dds", None, 1 | (1 << 5));
    // B: nested under A.
    let b = add(&mut nif, &mut types, Block::Node(node("GroupB", Transform { translation: [0.0, 400.0, 0.0], rotation: rot_z(90.0), scale: 1.0 }, 14)), "NiNode");
    let nested = shape(&mut nif, &mut types, sphere("Nested", [0.0, 0.0, 100.0], 90.0, 12, 8, 1.0), r"textures\tree\other.dds", None, 1);
    // S: a switch node: a skinned shape without geometry first, then two static shapes.
    let s = add(&mut nif, &mut types, Block::Node(node("Switch", Transform::default(), 14)), "NiSwitchNode");
    let mut skinned = TriShape { av: AvObject { net: ObjectNet::named("Skinned"), ..Default::default() }, skin: Some(9999), ..Default::default() };
    skinned.update_vertex_desc();
    let sk = shape(&mut nif, &mut types, skinned, r"textures\tree\bark.dds", None, 1);
    let sw1 = shape(&mut nif, &mut types, sphere("SwitchOne", [-600.0, 0.0, 200.0], 150.0, 14, 9, 1.0), r"textures\tree\bark.dds", None, 1);
    let sw2 = shape(&mut nif, &mut types, sphere("SwitchTwo", [-600.0, 500.0, 200.0], 150.0, 10, 6, 1.0), r"textures\tree\other.dds", None, 1);
    // H: a hidden node, a hidden shape and an editor marker.
    let h = add(&mut nif, &mut types, Block::Node(node("Hidden", Transform::default(), 15)), "NiNode");
    let under_hidden = shape(&mut nif, &mut types, sphere("UnderHidden", [0.0, -900.0, 100.0], 100.0, 8, 6, 1.0), r"textures\tree\bark.dds", None, 1);
    let mut hs = sphere("HiddenShape", [0.0, 900.0, 100.0], 100.0, 8, 6, 1.0);
    hs.av.flags = 15;
    let hidden_shape = shape(&mut nif, &mut types, hs, r"textures\tree\bark.dds", None, 1);
    let marker = shape(&mut nif, &mut types, sphere("EditorMarker", [0.0, 0.0, 2000.0], 50.0, 6, 4, 1.0), r"textures\tree\bark.dds", None, 1);
    let set = |nif: &mut Nif, i: u32, c: Vec<Option<u32>>| {
        if let Block::Node(n) = &mut nif.blocks[i as usize] {
            n.children = c;
        }
    };
    // A's children end in a cycle back to the root and to itself, and a block that does not exist.
    set(&mut nif, a, vec![Some(trunk), Some(leaves), None, Some(mixed), Some(rock), Some(b), Some(0), Some(a), Some(40_000)]);
    set(&mut nif, b, vec![Some(nested)]);
    set(&mut nif, s, vec![Some(sk), Some(sw1), Some(sw2)]);
    set(&mut nif, h, vec![Some(under_hidden)]);
    set(&mut nif, 0, vec![Some(a), Some(s), Some(h), Some(hidden_shape), Some(marker)]);
    nif.header.block_types = Vec::new();
    nif.header.block_type_index = Vec::new();
    for t in types {
        let i = match nif.header.block_types.iter().position(|x| x == t) {
            Some(i) => i,
            None => {
                nif.header.block_types.push(t.to_string());
                nif.header.block_types.len() - 1
            }
        };
        nif.header.block_type_index.push(i as u16);
    }
    nif
}
