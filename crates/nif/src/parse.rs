//! The Skyrim SE parser: header, block dispatch and the BSTriShape family. Skyrim LE geometry
//! blocks are decoded in [`crate::legacy`].

use std::collections::BTreeMap;

use crate::codec::{byte_to_float, f32_le, half_to_f32, u16_le};
use crate::legacy::{LeGeometryData, le_geometry_data, le_tri_shape};
use crate::reader::{self, Reader};
use crate::types::*;
use crate::{Error, Ref, Result};

pub(crate) fn to_ref(v: i32) -> Ref {
    (v >= 0).then_some(v as u32)
}

const NODE_TYPES: &[&str] = &[
    "NiNode",
    "BSFadeNode",
    "BSLeafAnimNode",
    "BSTreeNode",
    "BSOrderedNode",
    "BSValueNode",
    "BSMultiBoundNode",
    "NiBillboardNode",
    "NiSwitchNode",
    "NiLODNode",
    "BSRangeNode",
    "BSBlastNode",
    "BSDamageStage",
    "BSDebrisNode",
];

/// Block types the writer re-encodes from the decoded fields (when decoding consumed the whole
/// block). Everything else round-trips through [`Nif::raw_blocks`].
pub const WRITABLE_TYPES: &[&str] = &[
    "NiNode",
    "BSFadeNode",
    "BSLeafAnimNode",
    "BSMultiBoundNode",
    "BSTriShape",
    "BSSubIndexTriShape",
    "BSMeshLODTriShape",
    "BSLightingShaderProperty",
    "BSEffectShaderProperty",
    "BSShaderTextureSet",
    "NiAlphaProperty",
    "BSMultiBound",
    "BSMultiBoundAABB",
    "BSDistantObjectLargeRefExtraData",
];

/// BS version of Skyrim LE files (read-only support).
pub const LE_BS_VERSION: u32 = 83;

pub fn parse(bytes: &[u8]) -> Result<Nif> {
    parse_impl(bytes, ParseOptions { ni_geometry: false, raw_blocks: true })
}

/// What [`parse_with`] decodes and keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParseOptions {
    /// Decode NiTriShape / NiTriStrips geometry in SSE files too ([`parse_all_geometry`]; LE files
    /// always have it decoded).
    pub ni_geometry: bool,
    /// Keep the bytes of the blocks the writer cannot re-encode in [`Nif::raw_blocks`]. Without
    /// them the file is read-only: [`Nif::to_bytes`] fails for any such block and
    /// [`crate::anim::sequences`] finds nothing, but nothing of the file is copied (collision,
    /// skin and animation data, and for LE files every block).
    pub raw_blocks: bool,
}

impl ParseOptions {
    /// For consumers that only read geometry, shaders and the node tree: the decoded blocks of
    /// [`parse`] (`ni_geometry` as given), no raw bytes.
    pub fn read_only(ni_geometry: bool) -> ParseOptions {
        ParseOptions { ni_geometry, raw_blocks: false }
    }
}

/// [`parse`] with explicit [`ParseOptions`]. The decoded blocks do not depend on
/// `raw_blocks`.
pub fn parse_with(bytes: &[u8], options: ParseOptions) -> Result<Nif> {
    parse_impl(bytes, options)
}

/// Like [`parse`], but also decodes NiTriShape / NiTriStrips geometry in SSE (BS 100) files. Vanilla
/// SSE trees keep such shapes (the low-detail child of their NiSwitchNode) next to the skinned
/// BSTriShapes; renderers that cannot skin draw these instead.
pub fn parse_all_geometry(bytes: &[u8]) -> Result<Nif> {
    parse_impl(bytes, ParseOptions { ni_geometry: true, raw_blocks: true })
}

fn parse_impl(bytes: &[u8], options: ParseOptions) -> Result<Nif> {
    let ni_geometry = options.ni_geometry;
    let mut r = Reader::new(bytes);
    let header = parse_header(&mut r)?;
    let legacy = header.bs_version == LE_BS_VERSION;
    let ni_geometry = ni_geometry || legacy;
    let mut blocks = Vec::with_capacity(header.block_sizes.len());
    let mut raw_blocks = BTreeMap::new();
    // LE: geometry blocks and the data blocks they reference, joined after all blocks are read.
    let mut le_shapes: Vec<(usize, Ref)> = Vec::new();
    let mut le_data: BTreeMap<usize, LeGeometryData> = BTreeMap::new();
    for (i, &size) in header.block_sizes.iter().enumerate() {
        let start = r.pos();
        let end = start + size as usize;
        let body = bytes.get(start..end).ok_or(Error::Truncated { offset: start, what: "block" })?;
        let type_name = header.block_types[header.block_type_index[i] as usize].as_str();
        let mut br = Reader::with_base(body, start);
        let bad = |e: Error| Error::BadBlock { index: i, type_name: type_name.to_string(), what: e.to_string() };
        let block = match type_name {
            "NiTriShape" | "NiTriStrips" | "BSLODTriShape" if ni_geometry => {
                let (s, data) = le_tri_shape(&mut br, &header).map_err(bad)?;
                le_shapes.push((i, data));
                Block::TriShape(s)
            }
            "NiTriShapeData" | "NiTriStripsData" if ni_geometry => {
                le_data.insert(i, le_geometry_data(&mut br, type_name == "NiTriStripsData").map_err(bad)?);
                Block::Unknown
            }
            _ => {
                let (block, faithful) = parse_block(&mut br, type_name, &header).map_err(bad)?;
                if options.raw_blocks && (!faithful || !br.rest().is_empty() || !WRITABLE_TYPES.contains(&type_name)) {
                    raw_blocks.insert(i, body.to_vec());
                }
                block
            }
        };
        if options.raw_blocks && (legacy || (ni_geometry && (type_name.starts_with("NiTri") || type_name == "BSLODTriShape"))) {
            raw_blocks.insert(i, body.to_vec());
        }
        blocks.push(block);
        r.seek(end);
    }
    for (i, data) in le_shapes {
        let (Some(d), Block::TriShape(s)) = (data.and_then(|d| le_data.get(&(d as usize))), &mut blocks[i]) else { continue };
        s.positions = d.vertices.clone();
        s.normals = d.normals.clone();
        s.tangents = d.tangents.clone();
        s.bitangents = d.bitangents.clone();
        s.uvs = d.uvs.clone();
        s.colors_f32 = d.colors.clone();
        s.colors = d.colors.iter().map(|c| c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)).collect();
        s.triangles = d.triangles.clone();
        s.bound_center = d.center;
        s.bound_radius = d.radius;
    }
    let roots = match r.u32() {
        Ok(n) => (0..n).map(|_| r.i32().map(to_ref)).collect::<Result<_>>()?,
        Err(_) => Vec::new(),
    };
    Ok(Nif { header, blocks, roots, raw_blocks })
}

fn parse_header(r: &mut Reader<'_>) -> Result<Header> {
    let line_end = r.rest().iter().position(|&c| c == b'\n').ok_or(Error::NotNif)?;
    let header_line = reader::latin1(&r.rest()[..line_end]);
    if !header_line.starts_with("Gamebryo File Format") && !header_line.starts_with("NetImmerse File Format") {
        return Err(Error::NotNif);
    }
    r.skip(line_end + 1)?;
    let version = r.u32()?;
    let endian = r.u8()?;
    let user_version = r.u32()?;
    let num_blocks = r.u32()? as usize;
    let bs_version = r.u32()?;
    if version != 0x1402_0007 || user_version != 12 || (bs_version != 100 && bs_version != LE_BS_VERSION) {
        return Err(Error::Unsupported { version, user_version, bs_version });
    }
    let author = r.export_string()?;
    let process_script = r.export_string()?;
    let export_script = r.export_string()?;
    let num_types = r.u16()? as usize;
    let block_types = (0..num_types).map(|_| r.sized_string()).collect::<Result<Vec<_>>>()?;
    let block_type_index = (0..num_blocks).map(|_| r.u16().map(|v| v & 0x7FFF)).collect::<Result<Vec<_>>>()?;
    if block_type_index.iter().any(|&t| t as usize >= block_types.len()) {
        return Err(Error::Truncated { offset: r.pos(), what: "block type index out of range" });
    }
    let block_sizes = (0..num_blocks).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
    let num_strings = r.u32()? as usize;
    let _max_len = r.u32()?;
    let strings = (0..num_strings).map(|_| r.sized_string()).collect::<Result<Vec<_>>>()?;
    let num_groups = r.u32()? as usize;
    if num_groups > r.rest().len() / 4 {
        return Err(Error::Truncated { offset: r.pos(), what: "groups" });
    }
    let groups = (0..num_groups).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
    Ok(Header { header_line, version, endian, user_version, bs_version, author, process_script, export_script, block_types, block_type_index, block_sizes, strings, groups })
}

fn string_ref(r: &mut Reader<'_>, h: &Header) -> Result<Option<String>> {
    let i = r.i32()?;
    Ok((i >= 0).then(|| h.strings.get(i as usize).cloned().unwrap_or_default()))
}

fn refs(r: &mut Reader<'_>) -> Result<Vec<Ref>> {
    let n = r.u32()? as usize;
    if n > r.rest().len() / 4 {
        return Err(Error::Truncated { offset: r.pos(), what: "ref list" });
    }
    (0..n).map(|_| r.i32().map(to_ref)).collect()
}

fn object_net(r: &mut Reader<'_>, h: &Header) -> Result<ObjectNet> {
    Ok(ObjectNet { name: string_ref(r, h)?, extra_data: refs(r)?, controller: to_ref(r.i32()?) })
}

pub(crate) fn av_object(r: &mut Reader<'_>, h: &Header) -> Result<AvObject> {
    let net = object_net(r, h)?;
    let flags = r.u32()?;
    let translation = r.vec3()?;
    let mut rotation = [[0.0; 3]; 3];
    for row in &mut rotation {
        *row = r.vec3()?;
    }
    let scale = r.f32()?;
    let collision = to_ref(r.i32()?);
    Ok(AvObject { net, flags, transform: Transform { translation, rotation, scale }, collision })
}

/// Decodes one block. The flag is false when the decoded fields do not capture the block
/// completely (the caller then keeps the raw bytes for writing).
fn parse_block(r: &mut Reader<'_>, type_name: &str, h: &Header) -> Result<(Block, bool)> {
    let mut faithful = true;
    let block = match type_name {
        t if NODE_TYPES.contains(&t) => {
            let av = av_object(r, h)?;
            let children = refs(r)?;
            let effects = refs(r)?;
            let (multi_bound, culling_mode) = if t == "BSMultiBoundNode" { (to_ref(r.i32()?), Some(r.u32()?)) } else { (None, None) };
            Block::Node(Node { av, children, effects, multi_bound, culling_mode })
        }
        "BSTriShape" | "BSMeshLODTriShape" | "BSDynamicTriShape" | "BSSubIndexTriShape" => {
            let (s, f) = tri_shape(r, h, type_name)?;
            faithful = f;
            Block::TriShape(s)
        }
        "BSLightingShaderProperty" => {
            let shader_type = r.u32()?;
            let net = object_net(r, h)?;
            let mut s = LightingShader { shader_type, net, ..Default::default() };
            s.flags1 = r.u32()?;
            s.flags2 = r.u32()?;
            s.uv_offset = [r.f32()?, r.f32()?];
            s.uv_scale = [r.f32()?, r.f32()?];
            s.texture_set = to_ref(r.i32()?);
            s.emissive_color = r.vec3()?;
            s.emissive_multiple = r.f32()?;
            s.texture_clamp_mode = r.u32()?;
            s.alpha = r.f32()?;
            s.refraction_strength = r.f32()?;
            s.glossiness = r.f32()?;
            s.specular_color = r.vec3()?;
            s.specular_strength = r.f32()?;
            s.lighting_effect_1 = r.f32()?;
            s.lighting_effect_2 = r.f32()?;
            s.extra = match shader_type {
                1 => LightingExtra::EnvironmentMap { scale: r.f32()? },
                5 => LightingExtra::SkinTint(r.vec3()?),
                6 => LightingExtra::HairTint(r.vec3()?),
                7 => LightingExtra::ParallaxOcclusion { max_passes: r.f32()?, scale: r.f32()? },
                11 => LightingExtra::MultiLayerParallax { inner_layer_thickness: r.f32()?, refraction_scale: r.f32()?, inner_layer_texture_scale: [r.f32()?, r.f32()?], envmap_strength: r.f32()? },
                14 => LightingExtra::SparkleSnow([r.f32()?, r.f32()?, r.f32()?, r.f32()?]),
                16 => LightingExtra::EyeEnvironment { cubemap_scale: r.f32()?, left: r.vec3()?, right: r.vec3()? },
                _ => LightingExtra::None,
            };
            Block::LightingShader(s)
        }
        "BSEffectShaderProperty" => {
            let net = object_net(r, h)?;
            let flags1 = r.u32()?;
            let flags2 = r.u32()?;
            let uv_offset = [r.f32()?, r.f32()?];
            let uv_scale = [r.f32()?, r.f32()?];
            let source_texture = r.sized_string()?;
            let mut e = EffectShader { net, flags1, flags2, uv_offset, uv_scale, source_texture, ..Default::default() };
            // SSE / LE tail (nif.xml: four bytes where LE files store a u32 clamp mode).
            if r.rest().len() >= 4 + 16 + 16 + 12 {
                e.texture_clamp_mode = r.u8()?;
                e.lighting_influence = r.u8()?;
                e.env_map_min_lod = r.u8()?;
                e.unknown = r.u8()?;
                e.falloff = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
                e.emissive_color = [r.f32()?, r.f32()?, r.f32()?, r.f32()?];
                e.emissive_multiple = r.f32()?;
                e.soft_falloff_depth = r.f32()?;
                e.greyscale_texture = r.sized_string()?;
            }
            Block::EffectShader(e)
        }
        "BSShaderTextureSet" => {
            let n = r.u32()? as usize;
            if n > r.rest().len() / 4 {
                return Err(Error::Truncated { offset: r.pos(), what: "texture count" });
            }
            Block::TextureSet((0..n).map(|_| r.sized_string()).collect::<Result<_>>()?)
        }
        "NiAlphaProperty" => {
            let net = object_net(r, h)?;
            Block::Alpha { net, flags: r.u16()?, threshold: r.u8()? }
        }
        "BSMultiBound" => Block::MultiBound { data: to_ref(r.i32()?) },
        "BSMultiBoundAABB" => Block::MultiBoundAabb { position: r.vec3()?, extent: r.vec3()? },
        "BSDistantObjectLargeRefExtraData" => Block::LargeRefExtra { name: string_ref(r, h)?, large_ref: r.u8()? },
        _ => Block::Unknown,
    };
    Ok((block, faithful))
}

/// Attribute flags the writer can encode.
const ENCODABLE_ATTRIBUTES: u16 = va::VERTEX | va::UVS | va::NORMALS | va::TANGENTS | va::COLORS | va::FULL_PRECISION;

fn tri_shape(r: &mut Reader<'_>, h: &Header, type_name: &str) -> Result<(TriShape, bool)> {
    let mut s = TriShape { av: av_object(r, h)?, ..Default::default() };
    s.bound_center = r.vec3()?;
    s.bound_radius = r.f32()?;
    s.skin = to_ref(r.i32()?);
    s.shader_property = to_ref(r.i32()?);
    s.alpha_property = to_ref(r.i32()?);
    s.vertex_desc = r.u64()?;
    let desc = VertexDesc(s.vertex_desc);
    let mut faithful = desc.attributes() & !ENCODABLE_ATTRIBUTES == 0;
    let num_tris = r.u16()? as usize;
    let num_verts = r.u16()? as usize;
    let data_size = r.u32()? as usize;
    if data_size > 0 {
        let stride = desc.stride();
        let layout = desc.layout();
        if layout.size != stride {
            return Err(Error::VertexLayout { desc: s.vertex_desc, computed: layout.size, stride });
        }
        faithful &= data_size == num_verts * stride + num_tris * 6;
        let vdata = r.bytes(num_verts * stride)?;
        let mut bitangent = false;
        for v in vdata.chunks_exact(stride.max(1)) {
            let mut b = [0.0f32; 3];
            if let Some(o) = layout.position {
                s.positions.push([f32_le(v, o), f32_le(v, o + 4), f32_le(v, o + 8)]);
                b[0] = f32_le(v, o + 12);
            }
            if let Some(o) = layout.uv {
                s.uvs.push([half_to_f32(u16_le(v, o)), half_to_f32(u16_le(v, o + 2))]);
            }
            if let Some(o) = layout.normal {
                s.normals.push([byte_to_float(v[o]), byte_to_float(v[o + 1]), byte_to_float(v[o + 2])]);
                b[1] = byte_to_float(v[o + 3]);
            }
            if let Some(o) = layout.tangent {
                s.tangents.push([byte_to_float(v[o]), byte_to_float(v[o + 1]), byte_to_float(v[o + 2])]);
                b[2] = byte_to_float(v[o + 3]);
            }
            if let Some(o) = layout.color {
                s.colors.push([v[o], v[o + 1], v[o + 2], v[o + 3]]);
            }
            s.bitangents.push(b);
            // A missing normal/tangent slot is written back as FloatToByte(0) = 128; anything that
            // would not reproduce the stored bytes keeps the bitangents.
            bitangent |= b[0].to_bits() != 0 || (layout.normal.is_some() && v[layout.normal.unwrap() + 3] != 128) || (layout.tangent.is_some() && v[layout.tangent.unwrap() + 3] != 128);
        }
        if !bitangent {
            s.bitangents.clear();
        }
        s.triangles = (0..num_tris).map(|_| Ok([r.u16()?, r.u16()?, r.u16()?])).collect::<Result<_>>()?;
        if s.triangles.iter().flatten().any(|&i| i as usize >= num_verts) {
            return Err(Error::Truncated { offset: r.pos(), what: "triangle index out of range" });
        }
    } else {
        faithful &= num_verts == 0 && num_tris == 0;
    }
    // SSE: particle data size u32 (+ data), then subclass fields.
    let particle_size = r.u32()? as usize;
    if particle_size > 0 {
        faithful = false;
        r.skip(num_verts * 6 + num_tris * 6)?;
    }
    match type_name {
        "BSMeshLODTriShape" => s.lod_sizes = Some([r.u32()?, r.u32()?, r.u32()?]),
        "BSSubIndexTriShape" => {
            let n = r.u32()? as usize;
            if n > r.rest().len() / 9 {
                return Err(Error::Truncated { offset: r.pos(), what: "segment count" });
            }
            s.segments = Some((0..n).map(|_| Ok(Segment { flags: r.u8()?, start: r.u32()?, count: r.u32()? })).collect::<Result<_>>()?);
        }
        "BSDynamicTriShape" => faithful = false,
        _ => {}
    }
    Ok((s, faithful))
}

