//! The decoded data model: header, blocks and the file ([`Nif`]).

use std::collections::BTreeMap;

use crate::{Error, LE_BS_VERSION, Ref, Result, writer};

/// Header line of SSE files (nif.xml `HeaderString` for version 20.2.0.7).
pub const HEADER_LINE: &str = "Gamebryo File Format, Version 20.2.0.7";
/// Creator export string LODForge writes into the files it generates.
pub const CREATOR: &str = concat!("LODForge ", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone)]
pub struct Header {
    /// First line without the trailing `\n`.
    pub header_line: String,
    pub version: u32,
    pub endian: u8,
    pub user_version: u32,
    pub bs_version: u32,
    /// First export string ("creator"; generators write their own name and version here).
    pub author: String,
    pub process_script: String,
    pub export_script: String,
    pub block_types: Vec<String>,
    /// Per block: index into `block_types`.
    pub block_type_index: Vec<u16>,
    pub block_sizes: Vec<u32>,
    pub strings: Vec<String>,
    pub groups: Vec<u32>,
}

impl Default for Header {
    /// An empty SSE header with LODForge's creator string.
    fn default() -> Self {
        Header {
            header_line: HEADER_LINE.to_string(),
            version: 0x1402_0007,
            endian: 1,
            user_version: 12,
            bs_version: 100,
            author: CREATOR.to_string(),
            process_script: String::new(),
            export_script: String::new(),
            block_types: Vec::new(),
            block_type_index: Vec::new(),
            block_sizes: Vec::new(),
            strings: Vec::new(),
            groups: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ObjectNet {
    pub name: Option<String>,
    pub extra_data: Vec<Ref>,
    pub controller: Ref,
}

impl ObjectNet {
    pub fn named(name: &str) -> Self {
        ObjectNet { name: Some(name.to_string()), ..Default::default() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Transform {
    pub translation: [f32; 3],
    /// Row-major 3x3 rotation.
    pub rotation: [[f32; 3]; 3],
    pub scale: f32,
}

impl Default for Transform {
    fn default() -> Self {
        Transform { translation: [0.0; 3], rotation: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], scale: 1.0 }
    }
}

/// NiAVObject fields. SSE (BS version above 26) stores `flags` as one u32 (nif.xml `NiAVObject`).
#[derive(Debug, Clone, PartialEq)]
pub struct AvObject {
    pub net: ObjectNet,
    pub flags: u32,
    pub transform: Transform,
    pub collision: Ref,
}

impl Default for AvObject {
    /// Flags 0xE (nif.xml's SSE default for BSMultiBoundNode / BSTriShape, observed on every AV
    /// object of the golden terrain files), identity transform, no collision.
    fn default() -> Self {
        AvObject { net: ObjectNet::default(), flags: 14, transform: Transform::default(), collision: None }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub av: AvObject,
    pub children: Vec<Ref>,
    pub effects: Vec<Ref>,
    /// BSMultiBoundNode only.
    pub multi_bound: Ref,
    /// BSMultiBoundNode only (`Some` marks the node as a BSMultiBoundNode when building).
    pub culling_mode: Option<u32>,
}

impl Node {
    /// A BSMultiBoundNode with the observed defaults (flags 0xE, identity transform).
    pub fn multi_bound_node(name: Option<&str>, culling_mode: u32) -> Self {
        Node {
            av: AvObject { net: ObjectNet { name: name.map(str::to_string), ..Default::default() }, ..Default::default() },
            culling_mode: Some(culling_mode),
            ..Default::default()
        }
    }
}

/// Vertex attribute flags (vertex desc bits 44..55).
pub mod va {
    pub const VERTEX: u16 = 0x001;
    pub const UVS: u16 = 0x002;
    pub const UVS_2: u16 = 0x004;
    pub const NORMALS: u16 = 0x008;
    pub const TANGENTS: u16 = 0x010;
    pub const COLORS: u16 = 0x020;
    pub const SKINNED: u16 = 0x040;
    pub const LAND_DATA: u16 = 0x080;
    pub const EYE_DATA: u16 = 0x100;
    pub const FULL_PRECISION: u16 = 0x400;
}

/// Flag bits of the blocks LOD reads (nif.xml `SkyrimShaderPropertyFlags1` / `2`, the
/// NiAlphaProperty flags and the NiAVObject flags), named once for every crate.
pub mod flags {
    /// BSLightingShaderProperty flags 1.
    pub const SLSF1_SPECULAR: u32 = 1;
    pub const SLSF1_SKINNED: u32 = 1 << 1;
    pub const SLSF1_VERTEX_ALPHA: u32 = 1 << 3;
    pub const SLSF1_ENVIRONMENT_MAPPING: u32 = 1 << 7;
    pub const SLSF1_PARALLAX: u32 = 1 << 11;
    /// Screen-space distortion (heat haze over forges and fires, the Eye of Magnus barrier): the
    /// shape bends what is behind it and shows none of its own textures; its normal map
    /// (`textures\effects\vaportilenormal_n.dds`) drives the distortion.
    pub const SLSF1_REFRACTION: u32 = 1 << 15;
    pub const SLSF1_FIRE_REFRACTION: u32 = 1 << 16;
    pub const SLSF1_EYE_ENVIRONMENT_MAPPING: u32 = 1 << 17;
    pub const SLSF1_OWN_EMIT: u32 = 1 << 22;
    pub const SLSF1_DECAL: u32 = 1 << 26;
    pub const SLSF1_DYNAMIC_DECAL: u32 = 1 << 27;
    pub const SLSF1_PARALLAX_OCCLUSION: u32 = 1 << 28;
    /// BSLightingShaderProperty flags 2.
    pub const SLSF2_DOUBLE_SIDED: u32 = 1 << 4;
    pub const SLSF2_VERTEX_COLORS: u32 = 1 << 5;
    pub const SLSF2_GLOW_MAP: u32 = 1 << 6;
    pub const SLSF2_ENVMAP_LIGHT_FADE: u32 = 1 << 15;
    pub const SLSF2_PBR: u32 = 1 << 23;
    pub const SLSF2_MULTI_LAYER_PARALLAX: u32 = 1 << 24;
    pub const SLSF2_SOFT_LIGHTING: u32 = 1 << 25;
    pub const SLSF2_RIM_LIGHTING: u32 = 1 << 26;
    pub const SLSF2_BACK_LIGHTING: u32 = 1 << 27;
    /// NiAlphaProperty flags: alpha blending and alpha testing enabled.
    pub const ALPHA_BLEND: u16 = 1;
    pub const ALPHA_TEST: u16 = 0x200;
    /// NiAVObject flags: hidden.
    pub const AV_HIDDEN: u32 = 1;
    /// Alpha-test threshold the game uses for LOD and the usual NiAlphaProperty one.
    pub const DEFAULT_ALPHA_THRESHOLD: u8 = 128;
}

/// Decoded BSVertexDesc (nif.xml bitfield `BSVertexDesc`, u64): nibbles for the vertex data size
/// in dwords (bits 0..3), dynamic vertex size (4..7), UV1 / UV2 / normal / tangent / colour /
/// skinning / landscape / eye data offsets in dwords (8..39), and the attribute flags
/// (`VertexAttribute`) in bits 44..55.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexDesc(pub u64);

impl VertexDesc {
    pub fn stride(self) -> usize {
        (self.0 & 0xF) as usize * 4
    }
    /// Attribute offsets derived from the flags, in SSE order: position+W (16), UV (4), UV2 (4),
    /// normal+bitangent Y (4), tangent+bitangent Z (4), colour (4), skin (12), eye (4).
    /// Vanilla files exist whose stored offset nibbles are stale (e.g. a UV slot counted though
    /// the UV flag is clear), so readers must use this rather than the stored nibbles.
    pub fn layout(self) -> VertexLayout {
        let a = self.attributes();
        let mut off = 0;
        let mut take = |flag: u16, len: usize| -> Option<usize> {
            (a & flag != 0).then(|| {
                let o = off;
                off += len;
                o
            })
        };
        let position = take(va::VERTEX, 16);
        let uv = take(va::UVS, 4);
        let _uv2 = take(va::UVS_2, 4);
        let normal = take(va::NORMALS, 4);
        let tangent = take(va::TANGENTS, 4);
        let color = take(va::COLORS, 4);
        let _skin = take(va::SKINNED, 12);
        let _eye = take(va::EYE_DATA, 4);
        VertexLayout { position, uv, normal, tangent, color, size: off }
    }

    pub fn attributes(self) -> u16 {
        ((self.0 >> 44) & 0xFFF) as u16
    }
    pub fn has(self, flag: u16) -> bool {
        self.attributes() & flag != 0
    }

    /// The SSE vertex desc for a set of attribute flags (`va`), filled per the nif.xml bitfield:
    /// vertex data size = stride in dwords (position 4, every other attribute 1), the UV1 offset
    /// nibble = 4 whenever positions are present (observed also on position-only shapes), the
    /// normal / tangent / colour offset nibbles = the attribute's dword offset when present.
    /// Observed values: terrain land shapes (position + UV) `0x0000_3000_0000_0405`, terrain water
    /// shapes (position) `0x0000_1000_0000_0404`, object LOD shapes with every attribute
    /// `0x0003_b000_0765_0408`.
    pub fn sse(attributes: u16) -> Self {
        let a = attributes & (va::VERTEX | va::UVS | va::NORMALS | va::TANGENTS | va::COLORS);
        let mut size = 0u64;
        let mut desc = 0u64;
        if a & va::VERTEX != 0 {
            size += 4;
            desc |= 4 << 8;
        }
        for (flag, shift) in [(va::UVS, None), (va::NORMALS, Some(16)), (va::TANGENTS, Some(20)), (va::COLORS, Some(24))] {
            if a & flag != 0 {
                if let Some(sh) = shift {
                    desc |= size << sh;
                }
                size += 1;
            }
        }
        VertexDesc(desc | size | (u64::from(a) << 44))
    }

    /// [`VertexDesc::sse`] from presence flags.
    pub fn with_attributes(positions: bool, uvs: bool, normals: bool, tangents: bool, colors: bool) -> Self {
        let mut a = 0;
        for (present, flag) in [(positions, va::VERTEX), (uvs, va::UVS), (normals, va::NORMALS), (tangents, va::TANGENTS), (colors, va::COLORS)] {
            if present {
                a |= flag;
            }
        }
        Self::sse(a)
    }
}

/// Byte offsets of each present vertex attribute and the total vertex size.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexLayout {
    pub position: Option<usize>,
    pub uv: Option<usize>,
    pub normal: Option<usize>,
    pub tangent: Option<usize>,
    pub color: Option<usize>,
    pub size: usize,
}

/// One BSSubIndexTriShape segment as SSE (BS version 100) stores it (nif.xml
/// `BSGeometrySegmentData`): flags u8, start index u32 (= 3 x the segment's first triangle),
/// num primitives u32 (its triangle count); 9 bytes. The sub-segment fields are FO4-only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Segment {
    pub flags: u8,
    pub start: u32,
    pub count: u32,
}

/// BSTriShape / BSSubIndexTriShape / BSMeshLODTriShape (BS version 100).
///
/// Layout after NiAVObject: bound center vec3, radius f32, skin ref, shader ref, alpha ref,
/// vertex desc u64, triangle count u16, vertex count u16, data size u32 (= verts * stride +
/// tris * 6), vertex data, triangles u16[3][], particle data size u32 (+ data), then subclass
/// fields (BSSubIndexTriShape: segment count u32 + [`Segment`]s; BSMeshLODTriShape: 3 u32).
///
/// SSE vertex data per vertex (nif.xml `BSVertexDataSSE`, see [`VertexDesc::layout`]): position
/// f32[3] + bitangent X f32, UV half[2], normal u8[3] + bitangent Y u8, tangent u8[3] + bitangent
/// Z u8, colour u8[4]. Bytes map to floats as `b / 255 * 2 - 1` ([`byte_to_float`]).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TriShape {
    pub av: AvObject,
    pub bound_center: [f32; 3],
    pub bound_radius: f32,
    pub skin: Ref,
    pub shader_property: Ref,
    pub alpha_property: Ref,
    /// Written as stored; must agree with which attribute vectors are filled.
    pub vertex_desc: u64,
    pub positions: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub normals: Vec<[f32; 3]>,
    pub tangents: Vec<[f32; 3]>,
    /// Per-vertex bitangent stored in the W slots of position (X, f32), normal (Y, byte) and
    /// tangent (Z, byte). Empty means all zero (what shapes without tangents carry).
    pub bitangents: Vec<[f32; 3]>,
    /// RGBA8 vertex colours.
    pub colors: Vec<[u8; 4]>,
    pub triangles: Vec<[u16; 3]>,
    /// BSMeshLODTriShape: triangle counts of LOD0..2.
    pub lod_sizes: Option<[u32; 3]>,
    /// BSSubIndexTriShape: segments (`Some` marks the shape as a BSSubIndexTriShape when building).
    pub segments: Option<Vec<Segment>>,
    /// Skyrim LE NiTriShape / NiTriStrips: the geometry came from a NiTriShapeData /
    /// NiTriStripsData block. Normals, tangents and bitangents are the stored floats (tangents
    /// and bitangents only when the data has them, not one per vertex), and vertex colours are
    /// float RGBA in [`TriShape::colors_f32`] (`colors` holds them rounded to bytes).
    pub legacy: bool,
    /// LE vertex colours as stored (RGBA floats); empty for SSE shapes.
    pub colors_f32: Vec<[f32; 4]>,
}

impl TriShape {
    /// Recomputes `vertex_desc` from the filled attribute vectors ([`VertexDesc::with_attributes`]).
    pub fn update_vertex_desc(&mut self) {
        self.vertex_desc = VertexDesc::with_attributes(!self.positions.is_empty(), !self.uvs.is_empty(), !self.normals.is_empty(), !self.tangents.is_empty(), !self.colors.is_empty()).0;
    }
}

/// Shader-type-specific tail of BSLightingShaderProperty (SSE).
#[derive(Debug, Clone, Default, PartialEq)]
pub enum LightingExtra {
    /// Shader types without extra fields (0 default, 2 glow, 18 LOD landscape, ...).
    #[default]
    None,
    /// Type 1: environment map scale.
    EnvironmentMap { scale: f32 },
    /// Type 5: skin tint colour.
    SkinTint([f32; 3]),
    /// Type 6: hair tint colour.
    HairTint([f32; 3]),
    /// Type 7: max passes, scale.
    ParallaxOcclusion { max_passes: f32, scale: f32 },
    /// Type 11.
    MultiLayerParallax { inner_layer_thickness: f32, refraction_scale: f32, inner_layer_texture_scale: [f32; 2], envmap_strength: f32 },
    /// Type 14.
    SparkleSnow([f32; 4]),
    /// Type 16: cubemap scale, left and right eye reflection centres.
    EyeEnvironment { cubemap_scale: f32, left: [f32; 3], right: [f32; 3] },
}

impl LightingExtra {
    /// Shader type whose tail this is; `None` for [`LightingExtra::None`].
    pub fn shader_type(&self) -> Option<u32> {
        Some(match self {
            LightingExtra::None => return None,
            LightingExtra::EnvironmentMap { .. } => 1,
            LightingExtra::SkinTint(_) => 5,
            LightingExtra::HairTint(_) => 6,
            LightingExtra::ParallaxOcclusion { .. } => 7,
            LightingExtra::MultiLayerParallax { .. } => 11,
            LightingExtra::SparkleSnow(_) => 14,
            LightingExtra::EyeEnvironment { .. } => 16,
        })
    }
}

/// BSLightingShaderProperty (SSE). Layout: shader type u32, NiObjectNET, flags1 u32, flags2 u32,
/// UV offset f32[2], UV scale f32[2], texture set ref, emissive colour f32[3], emissive multiple,
/// texture clamp mode u32, alpha, refraction strength, glossiness, specular colour f32[3],
/// specular strength, lighting effect 1, lighting effect 2, then [`LightingExtra`] by shader type.
#[derive(Debug, Clone, PartialEq)]
pub struct LightingShader {
    pub shader_type: u32,
    pub net: ObjectNet,
    pub flags1: u32,
    pub flags2: u32,
    pub uv_offset: [f32; 2],
    pub uv_scale: [f32; 2],
    pub texture_set: Ref,
    pub emissive_color: [f32; 3],
    pub emissive_multiple: f32,
    pub texture_clamp_mode: u32,
    pub alpha: f32,
    pub refraction_strength: f32,
    pub glossiness: f32,
    pub specular_color: [f32; 3],
    pub specular_strength: f32,
    pub lighting_effect_1: f32,
    pub lighting_effect_2: f32,
    pub extra: LightingExtra,
}

impl Default for LightingShader {
    /// Starting values for a shader built from scratch: ZBuffer_Test / ZBuffer_Write, wrap clamp
    /// mode, nif.xml's glossiness 80 and white specular, lighting effects 1. Generated files set
    /// every field they care about explicitly (the terrain LOD shader is in `lodforge-btr`).
    fn default() -> Self {
        LightingShader {
            shader_type: 0,
            net: ObjectNet::default(),
            flags1: 0x8000_0000,
            flags2: 1,
            uv_offset: [0.0; 2],
            uv_scale: [1.0; 2],
            texture_set: None,
            emissive_color: [0.0; 3],
            emissive_multiple: 1.0,
            texture_clamp_mode: 3,
            alpha: 1.0,
            refraction_strength: 0.0,
            glossiness: 80.0,
            specular_color: [1.0; 3],
            specular_strength: 1.0,
            lighting_effect_1: 1.0,
            lighting_effect_2: 1.0,
            extra: LightingExtra::None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EffectShader {
    pub net: ObjectNet,
    pub flags1: u32,
    pub flags2: u32,
    pub uv_offset: [f32; 2],
    pub uv_scale: [f32; 2],
    pub source_texture: String,
    pub texture_clamp_mode: u8,
    pub lighting_influence: u8,
    pub env_map_min_lod: u8,
    pub unknown: u8,
    /// Falloff start angle, stop angle, start opacity, stop opacity.
    pub falloff: [f32; 4],
    pub emissive_color: [f32; 4],
    pub emissive_multiple: f32,
    pub soft_falloff_depth: f32,
    pub greyscale_texture: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// NiNode, BSFadeNode, BSLeafAnimNode, BSMultiBoundNode, BSOrderedNode, ...
    Node(Node),
    /// BSTriShape, BSSubIndexTriShape, BSMeshLODTriShape, BSDynamicTriShape (static part).
    TriShape(TriShape),
    LightingShader(LightingShader),
    EffectShader(EffectShader),
    TextureSet(Vec<String>),
    Alpha { net: ObjectNet, flags: u16, threshold: u8 },
    MultiBound { data: Ref },
    MultiBoundAabb { position: [f32; 3], extent: [f32; 3] },
    /// BSDistantObjectLargeRefExtraData: NiExtraData name + large-reference byte.
    LargeRefExtra { name: Option<String>, large_ref: u8 },
    Unknown,
}

impl Block {
    /// Block type name used when the header has no entry for the block (blocks built from
    /// scratch): BSMultiBoundNode if `culling_mode` is set, else NiNode; BSSubIndexTriShape if
    /// `segments` is set, BSMeshLODTriShape if `lod_sizes` is set, else BSTriShape.
    pub fn default_type_name(&self) -> Option<&'static str> {
        Some(match self {
            Block::Node(n) if n.culling_mode.is_some() => "BSMultiBoundNode",
            Block::Node(_) => "NiNode",
            Block::TriShape(s) if s.segments.is_some() => "BSSubIndexTriShape",
            Block::TriShape(s) if s.lod_sizes.is_some() => "BSMeshLODTriShape",
            Block::TriShape(_) => "BSTriShape",
            Block::LightingShader(_) => "BSLightingShaderProperty",
            Block::EffectShader(_) => "BSEffectShaderProperty",
            Block::TextureSet(_) => "BSShaderTextureSet",
            Block::Alpha { .. } => "NiAlphaProperty",
            Block::MultiBound { .. } => "BSMultiBound",
            Block::MultiBoundAabb { .. } => "BSMultiBoundAABB",
            Block::LargeRefExtra { .. } => "BSDistantObjectLargeRefExtraData",
            Block::Unknown => return None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Nif {
    pub header: Header,
    pub blocks: Vec<Block>,
    pub roots: Vec<Ref>,
    /// Verbatim bytes of blocks the writer cannot re-encode (unknown types, partially decoded
    /// types such as BSDynamicTriShape, skinned shapes, blocks with undecoded trailing bytes).
    /// [`Nif::to_bytes`] emits these unchanged; remove an entry to force re-encoding.
    pub raw_blocks: BTreeMap<usize, Vec<u8>>,
}

impl Default for Nif {
    fn default() -> Self {
        Nif::new()
    }
}

impl Nif {
    /// An empty SSE NIF with LODForge's creator string and the footer root `[0]`.
    pub fn new() -> Self {
        Nif { header: Header::default(), blocks: Vec::new(), roots: vec![Some(0)], raw_blocks: BTreeMap::new() }
    }

    /// Appends a block and returns its index.
    pub fn add_block(&mut self, block: Block) -> u32 {
        self.blocks.push(block);
        (self.blocks.len() - 1) as u32
    }

    /// Type name of block `index`: the header's entry if the block came from a parsed file,
    /// otherwise [`Block::default_type_name`]. `"Unknown"` for an index out of range (block
    /// references read from a file are not validated).
    pub fn block_type(&self, index: usize) -> &str {
        match self.header.block_type_index.get(index).and_then(|&t| self.header.block_types.get(t as usize)) {
            Some(t) => t,
            None => self.blocks.get(index).and_then(Block::default_type_name).unwrap_or("Unknown"),
        }
    }

    pub fn get(&self, r: Ref) -> Option<&Block> {
        r.and_then(|i| self.blocks.get(i as usize))
    }

    /// Texture paths of a shape's shader (lighting: texture set slots; effect: source texture).
    pub fn shape_textures(&self, shape: &TriShape) -> Vec<String> {
        match self.get(shape.shader_property) {
            Some(Block::LightingShader(s)) => match self.get(s.texture_set) {
                Some(Block::TextureSet(t)) => t.clone(),
                _ => Vec::new(),
            },
            Some(Block::EffectShader(s)) => vec![s.source_texture.clone()],
            _ => Vec::new(),
        }
    }

    /// Serializes the file. See [`writer::write`]. Skyrim LE (BS 83) files cannot be written.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        if self.header.bs_version == LE_BS_VERSION {
            return Err(Error::Write("Skyrim LE (BS 83) files are read-only".into()));
        }
        writer::write(self)
    }
}
