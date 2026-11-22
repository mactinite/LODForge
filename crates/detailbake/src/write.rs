//! Output: BC7 textures with mips and the baked NIF.

use super::*;

/// BC7 DDS with a full mip chain (colour filtered in linear light, normals renormalised).
pub fn encode_dds(w: u32, h: u32, rgba: &[u8], kind: MipKind) -> Vec<u8> {
    let chain = mips::chain(w, h, rgba, 32, kind, Edge::Clamp);
    let blocks: Vec<Vec<u8>> = chain.iter().map(|(cw, ch, px)| lodforge_gpu::bc7_cpu::encode(&RgbaImage { width: *cw, height: *ch, rgba: px }, BAKE_BC7_QUALITY)).collect();
    lodforge_dds::write_bc7(w, h, &blocks)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_nif(pos: Vec<[f32; 3]>, nrm: Vec<[f32; 3]>, tan: Vec<[f32; 3]>, bit: Vec<[f32; 3]>, uv: Vec<[f32; 2]>, colors: Vec<[u8; 4]>, tris: Vec<[u16; 3]>, shader: LightingShader, diffuse: &str, normal: &str) -> Result<Vec<u8>> {
    let mut nif = Nif::new();
    nif.header.block_types = vec!["BSFadeNode".into()];
    nif.header.block_type_index = vec![0];
    nif.add_block(Block::Node(Node { av: AvObject { net: ObjectNet::named("LODForgeDetailBake"), ..Default::default() }, ..Default::default() }));
    let mut set = vec![String::new(); 9];
    set[0] = diffuse.to_string();
    set[1] = normal.to_string();
    let ts = nif.add_block(Block::TextureSet(set));
    let mut sh = shader;
    sh.texture_set = Some(ts);
    let si = nif.add_block(Block::LightingShader(sh));
    let (mut mn, mut mx) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for p in &pos {
        mn = mn.min(Vec3::from(*p));
        mx = mx.max(Vec3::from(*p));
    }
    let mut s = TriShape {
        av: AvObject { net: ObjectNet::named("LODForgeDetailBake"), ..Default::default() },
        bound_center: ((mn + mx) * 0.5).to_array(),
        bound_radius: (mx - mn).length() * 0.5,
        shader_property: Some(si),
        positions: pos,
        uvs: uv,
        normals: nrm,
        tangents: tan,
        bitangents: bit,
        colors,
        triangles: tris,
        ..Default::default()
    };
    s.update_vertex_desc();
    let child = nif.add_block(Block::TriShape(s));
    if let Block::Node(r) = &mut nif.blocks[0] {
        r.children = vec![Some(child)];
    }
    nif.to_bytes().map_err(|e| anyhow!("{e}"))
}
