// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! wgpu rendering of loaded LOD: mesh pipelines (opaque, double-sided, blended), classic tree
//! billboards, overlay lines and the selection wireframe, over a reversed-Z depth buffer so the
//! whole of Tamriel fits one frustum.

pub mod textures;

use std::borrow::Cow;
use std::ops::Range;
use std::sync::Arc;

use wgpu::util::DeviceExt;

use crate::mesh::{ShapeKind, ShapeMesh};
use textures::{GpuTexture, TexCache};
use crate::files::Files;

pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Mesh vertex (36 bytes): world position, UV, packed normal / tangent / bitangent, colour.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct Vertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub normal: [i8; 4],
    pub tangent: [i8; 4],
    pub bitangent: [i8; 4],
    pub color: [u8; 4],
}

impl Vertex {
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: 36,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 12,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Snorm8x4,
                offset: 20,
                shader_location: 2,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Snorm8x4,
                offset: 24,
                shader_location: 3,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Snorm8x4,
                offset: 28,
                shader_location: 4,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Unorm8x4,
                offset: 32,
                shader_location: 5,
            },
        ],
    };
}

/// Vertex of a runtime mesh pack (40 bytes): model-space [`Vertex`] plus its atlas page (the
/// index of the page's material).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct PackVertex {
    pub pos: [f32; 3],
    pub uv: [f32; 2],
    pub normal: [i8; 4],
    pub tangent: [i8; 4],
    pub bitangent: [i8; 4],
    pub color: [u8; 4],
    pub page: u32,
}

const PACK_VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 40,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x2, 2 => Snorm8x4, 3 => Snorm8x4, 4 => Snorm8x4, 5 => Unorm8x4, 6 => Uint32],
};

/// [`crate::runtime::PackInstance`]: three rows of the model -> world transform.
const PACK_INSTANCE_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: 48,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![7 => Float32x4, 8 => Float32x4, 9 => Float32x4],
};

pub fn snorm(v: [f32; 3]) -> [i8; 4] {
    let q = |x: f32| (x.clamp(-1.0, 1.0) * 127.0).round() as i8;
    [q(v[0]), q(v[1]), q(v[2]), 0]
}

/// Packs a shape's vertices.
pub fn vertices_of(s: &ShapeMesh) -> Vec<Vertex> {
    (0..s.positions.len())
        .map(|i| Vertex {
            pos: s.positions[i],
            uv: s.uvs.get(i).copied().unwrap_or([0.0, 0.0]),
            normal: snorm(s.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0])),
            tangent: snorm(s.tangents.get(i).copied().unwrap_or([1.0, 0.0, 0.0])),
            bitangent: snorm(s.bitangents.get(i).copied().unwrap_or([0.0, 1.0, 0.0])),
            color: s.colors.get(i).copied().unwrap_or([255; 4]),
        })
        .collect()
}

/// Material as the shaders read it (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub struct MaterialGpu {
    pub flags: u32,
    pub threshold: f32,
    pub emissive_mult: f32,
    pub kind_level: u32,
    pub emissive: [f32; 4],
    pub uv: [f32; 4],
    pub tint: [f32; 4],
}

pub const F_ALPHA_TEST: u32 = 1;
pub const F_DOUBLE_SIDED: u32 = 2;
pub const F_VERTEX_COLORS: u32 = 4;
pub const F_NORMAL_MAP: u32 = 8;
pub const F_EMIT: u32 = 16;
pub const F_UNLIT: u32 = 32;
pub const F_TERRAIN: u32 = 64;
pub const F_WATER: u32 = 128;
pub const F_LARGE_REF: u32 = 256;
pub const F_HAS_NORMALS: u32 = 1024;
pub const F_HAS_TANGENTS: u32 = 2048;
pub const F_CLAMP: u32 = 4096;

pub fn kind_index(k: ShapeKind) -> u32 {
    match k {
        ShapeKind::Terrain => 0,
        ShapeKind::Water => 1,
        ShapeKind::Object => 2,
        ShapeKind::TreeBillboard => 3,
        ShapeKind::Grass => 4,
    }
}

impl MaterialGpu {
    pub fn of(s: &ShapeMesh, level_index: u32, has_normal_map: bool) -> MaterialGpu {
        let m = &s.material;
        let mut flags = 0;
        if m.alpha_test {
            flags |= F_ALPHA_TEST;
        }
        if m.double_sided {
            flags |= F_DOUBLE_SIDED;
        }
        if m.vertex_colors && !s.colors.is_empty() {
            flags |= F_VERTEX_COLORS;
        }
        if has_normal_map {
            flags |= F_NORMAL_MAP;
        }
        if (m.own_emit || m.glow_map) && m.emissive_multiple > 0.0 {
            flags |= F_EMIT;
        }
        if m.effect {
            flags |= F_UNLIT;
        }
        if s.kind == ShapeKind::Terrain {
            flags |= F_TERRAIN;
        }
        if s.kind == ShapeKind::Water {
            flags |= F_WATER;
        }
        if m.large_ref {
            flags |= F_LARGE_REF;
        }
        if !s.normals.is_empty() {
            flags |= F_HAS_NORMALS;
        }
        if !s.tangents.is_empty() && !s.bitangents.is_empty() {
            flags |= F_HAS_TANGENTS;
        }
        if m.clamp {
            flags |= F_CLAMP;
        }
        MaterialGpu {
            flags,
            threshold: f32::from(m.threshold) / 255.0,
            emissive_mult: m.emissive_multiple,
            kind_level: kind_index(s.kind) | (level_index.min(3) << 8) | (m.snow.index() << 16),
            emissive: [m.emissive[0], m.emissive[1], m.emissive[2], 0.0],
            uv: [m.uv_scale[0], m.uv_scale[1], m.uv_offset[0], m.uv_offset[1]],
            tint: [0.0; 4],
        }
    }
}

/// Per-frame constants (matches `Globals` in the shader).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GlobalsGpu {
    pub view_proj: [[f32; 4]; 4],
    pub cam_pos: [f32; 4],
    pub sun_dir: [f32; 4],
    pub params: [f32; 4],
    pub level_colors: [[f32; 4]; 4],
    pub kind_colors: [[f32; 4]; 6],
    /// Snow / ash LOD materials, see `snow::SnowMaterials::gpu`.
    pub snow: [[f32; 4]; 12],
    /// Inverse of `view_proj` (sky directions).
    pub inv_view_proj: [[f32; 4]; 4],
    /// Weather and water, see `atmosphere::Atmosphere::gpu`; `atmo_on.x` = 1 when used.
    pub atmo: [[f32; 4]; 11],
    pub atmo_on: [f32; 4],
    /// LODForge Runtime tree rules, see `runtime::RuntimeParams::gpu`.
    pub rt: [[f32; 4]; 3],
}

/// Shading modes (`params.x`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Shading {
    Textured,
    Unlit,
    Normals,
    Flat,
    Level,
    Kind,
    /// The sampled normal map, as stored.
    NormalMap,
}

impl Shading {
    pub const ALL: [Shading; 7] = [
        Shading::Textured,
        Shading::Unlit,
        Shading::Normals,
        Shading::Flat,
        Shading::Level,
        Shading::Kind,
        Shading::NormalMap,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Shading::Textured => "textured",
            Shading::Unlit => "unlit",
            Shading::Normals => "normals",
            Shading::Flat => "flat",
            Shading::Level => "by level",
            Shading::Kind => "by kind",
            Shading::NormalMap => "normal map",
        }
    }

    pub fn index(self) -> f32 {
        Shading::ALL.iter().position(|s| *s == self).unwrap_or(0) as f32
    }

    pub fn parse(s: &str) -> Option<Shading> {
        Shading::ALL.into_iter().find(|m| {
            m.label().eq_ignore_ascii_case(s)
                || m.label().replace(' ', "_").eq_ignore_ascii_case(s)
                || m.label().replace("by ", "").eq_ignore_ascii_case(s)
                || m.label().replace(' ', "").eq_ignore_ascii_case(s)
        })
    }
}

pub const LEVEL_COLORS: [[f32; 4]; 4] = [
    [0.35, 0.75, 0.35, 1.0],
    [0.85, 0.75, 0.3, 1.0],
    [0.85, 0.45, 0.25, 1.0],
    [0.6, 0.3, 0.7, 1.0],
];
pub const KIND_COLORS: [[f32; 4]; 6] = [
    [0.55, 0.5, 0.4, 1.0],
    [0.2, 0.4, 0.8, 1.0],
    [0.75, 0.75, 0.75, 1.0],
    [0.2, 0.6, 0.2, 1.0],
    [0.6, 0.85, 0.3, 1.0],
    [0.9, 0.5, 0.9, 1.0],
];

/// Overlay line vertex.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub struct LineVertex {
    pub pos: [f32; 3],
    pub color: [u8; 4],
}

impl LineVertex {
    pub const LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
        array_stride: 16,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x3,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Unorm8x4,
                offset: 12,
                shader_location: 1,
            },
        ],
    };
}

/// [`crate::impostors::ImpostorInstance`]: pos + yaw, centre + scale, rect, (quad, grid, frame px,
/// flags), tint (rgb, w pre-lit).
const IMPOSTOR_INSTANCE_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<crate::impostors::ImpostorInstance>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Uint32x4],
};

const TREE_INSTANCE_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: std::mem::size_of::<crate::trees::TreeInstance>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &[
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x3,
            offset: 0,
            shader_location: 0,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32,
            offset: 12,
            shader_location: 1,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 16,
            shader_location: 2,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 24,
            shader_location: 3,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Float32x2,
            offset: 32,
            shader_location: 4,
        },
        wgpu::VertexAttribute {
            format: wgpu::VertexFormat::Uint32,
            offset: 40,
            shader_location: 5,
        },
    ],
};

/// Bind group layouts, sampler and placeholder textures, shared with the loader threads.
#[derive(Clone)]
pub struct Layouts {
    pub globals: wgpu::BindGroupLayout,
    pub materials: wgpu::BindGroupLayout,
    pub textures: wgpu::BindGroupLayout,
    pub sampler: wgpu::Sampler,
    /// Clamp-to-edge twin of `sampler` for shapes with `TextureClampMode` 0.
    pub sampler_clamp: wgpu::Sampler,
    pub white: Arc<GpuTexture>,
    /// 50% grey (the projected noise before the game's texture is loaded).
    pub grey: Arc<GpuTexture>,
    pub flat_normal: Arc<GpuTexture>,
    pub missing: Arc<GpuTexture>,
}

/// A diffuse + normal pair bound together.
pub struct TextureBindGroup {
    pub bind_group: wgpu::BindGroup,
    pub diffuse: Option<Arc<GpuTexture>>,
    pub normal: Option<Arc<GpuTexture>>,
}

impl Layouts {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Layouts {
        let globals_tex = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let globals = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                // The game's projected-material textures (snow / ash LOD).
                globals_tex(1),
                globals_tex(2),
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let materials = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("materials"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tex = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let textures = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("textures"),
            entries: &[
                tex(0),
                tex(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lod"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        let sampler_clamp = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("lod clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            anisotropy_clamp: 8,
            ..Default::default()
        });
        Layouts {
            globals,
            materials,
            textures,
            sampler,
            sampler_clamp,
            white: Arc::new(textures::solid(
                device,
                queue,
                [255, 255, 255, 255],
                true,
                "white",
            )),
            grey: Arc::new(textures::solid(device, queue, [128, 128, 128, 255], false, "grey")),
            flat_normal: Arc::new(textures::solid(
                device,
                queue,
                [128, 128, 255, 255],
                false,
                "flat normal",
            )),
            missing: Arc::new(textures::missing_checker(device, queue)),
        }
    }

    /// Binds a diffuse / normal pair; `None` diffuse shows the missing checker, `None` normal a
    /// flat normal.
    pub fn texture_bind_group(
        &self,
        device: &wgpu::Device,
        diffuse: Option<Arc<GpuTexture>>,
        normal: Option<Arc<GpuTexture>>,
        missing_is_white: bool,
    ) -> TextureBindGroup {
        let d = diffuse.clone().unwrap_or_else(|| {
            if missing_is_white {
                self.white.clone()
            } else {
                self.missing.clone()
            }
        });
        let n = normal.clone().unwrap_or_else(|| self.flat_normal.clone());
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("textures"),
            layout: &self.textures,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&d.view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&n.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::Sampler(&self.sampler_clamp),
                },
            ],
        });
        TextureBindGroup {
            bind_group,
            diffuse,
            normal,
        }
    }

    pub fn materials_bind_group(
        &self,
        device: &wgpu::Device,
        buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("materials"),
            layout: &self.materials,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        })
    }
}

/// One shape to draw.
pub struct DrawShape<'a> {
    pub vbuf: &'a wgpu::Buffer,
    pub ibuf: &'a wgpu::Buffer,
    pub materials: &'a wgpu::BindGroup,
    pub textures: &'a wgpu::BindGroup,
    pub indices: Range<u32>,
    pub material_index: u32,
    pub blend: bool,
    pub double_sided: bool,
}

/// Everything one frame draws.
#[derive(Default)]
pub struct Frame<'a> {
    /// In drawing order: single-sided, then double-sided, then blended shapes
    /// (`viewstate::draw_order`).
    pub shapes: Vec<DrawShape<'a>>,
    /// Tree billboard instances, the instance ranges drawn and the atlas bind group.
    pub trees: Option<(&'a wgpu::Buffer, Vec<Range<u32>>, &'a wgpu::BindGroup)>,
    /// Impostor instances (one buffer) and per atlas page its instance range and bind group.
    pub impostors: Option<(&'a wgpu::Buffer, Vec<(Range<u32>, &'a wgpu::BindGroup)>)>,
    /// Runtime mesh packs (near-tier trees, repeated statics) with this frame's instances.
    pub packs: Vec<PackDraw<'a>>,
    /// Lines tested against depth.
    pub lines: Vec<LineVertex>,
    /// Lines drawn over everything.
    pub overlay: Vec<LineVertex>,
    /// Shapes drawn again as a wireframe (selection); needs the line polygon mode.
    pub wire: Vec<DrawShape<'a>>,
    pub clear: [f64; 4],
    /// Draw the weather's sky gradient behind everything (instead of the clear colour alone).
    pub sky: bool,
}

/// One runtime mesh pack in a frame: its buffers, per-page materials and textures, and the
/// frame's instances and draws (see [`crate::runtime::PackFrame`]).
pub struct PackDraw<'a> {
    pub vbuf: &'a wgpu::Buffer,
    pub ibuf: &'a wgpu::Buffer,
    pub materials: &'a wgpu::BindGroup,
    pub pages: Vec<&'a wgpu::BindGroup>,
    pub frame: Cow<'a, crate::runtime::PackFrame>,
    /// Which pack this is ([`PACK_TREES`], [`PACK_STATICS`]): the renderer keeps one instance
    /// buffer per slot.
    pub slot: usize,
    /// Changes whenever `frame.instances` does; with the revision the renderer last uploaded for
    /// the slot, the upload is skipped. `None`: not tracked, upload.
    pub revision: Option<u64>,
}

/// Slots of the runtime mesh packs' instance buffers.
pub const PACK_TREES: usize = 0;
pub const PACK_STATICS: usize = 1;
const PACK_SLOTS: usize = 2;

/// Smallest instance buffer of a pack (instances); it doubles from there as a frame needs more.
const PACK_BUFFER_MIN: u64 = 256;

/// The instance buffer of one pack slot, kept between frames.
struct PackBuffer {
    buffer: wgpu::Buffer,
    /// Instances the buffer holds room for.
    capacity: u64,
    /// The [`PackDraw::revision`] whose instances are in the buffer.
    revision: Option<u64>,
}

struct Targets {
    width: u32,
    height: u32,
    msaa: Option<wgpu::TextureView>,
    depth: wgpu::TextureView,
}

/// The viewer's pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pipe {
    /// Opaque single-sided shapes.
    MeshCull,
    /// Opaque double-sided shapes.
    MeshNoCull,
    /// Blended shapes (water), drawn last.
    MeshBlend,
    /// Runtime mesh packs: instanced model-space vertices, shaded by `fs_mesh` with the page's
    /// material; two-sided like the LOD material the runtime gives them.
    Pack,
    /// The selection as a wireframe (needs the line polygon mode).
    Wire,
    /// Classic tree billboards.
    Tree,
    /// Runtime tree impostors.
    Impostor,
    /// The weather's sky gradient: one full-screen triangle.
    Sky,
    /// Overlay lines tested against depth.
    LineDepth,
    /// Overlay lines over everything.
    LineOverlay,
}

/// Which bind groups a pipeline takes after the globals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PipeLayout {
    /// Materials and textures.
    Mesh,
    /// Textures (the tree atlas or an impostor page).
    Tree,
    /// Nothing more.
    Line,
}

/// What tells one pipeline from another. Everything else is the same for all of them: counter-
/// clockwise front faces, no strip index, clipped depth, no conservative rasterisation, the
/// reversed-Z [`DEPTH_FORMAT`] without stencil or bias, the renderer's sample count without
/// alpha to coverage, one colour target written in full.
struct PipeSpec {
    label: &'static str,
    layout: PipeLayout,
    vertex: &'static str,
    fragment: &'static str,
    buffers: Vec<wgpu::VertexBufferLayout<'static>>,
    topology: wgpu::PrimitiveTopology,
    cull: Option<wgpu::Face>,
    polygon: wgpu::PolygonMode,
    depth_write: bool,
    depth_compare: wgpu::CompareFunction,
    blend: Option<wgpu::BlendState>,
}

impl Pipe {
    /// `pack_cull`: cull the back faces of runtime mesh packs as for `.bto` shapes
    /// (`LODFORGE_VIEW_PACK_CULL`, shows flipped pack triangles).
    fn spec(self, pack_cull: bool) -> PipeSpec {
        use wgpu::CompareFunction::{Always, GreaterEqual};
        use wgpu::PrimitiveTopology::{LineList, TriangleList};
        let alpha = Some(wgpu::BlendState::ALPHA_BLENDING);
        let back = Some(wgpu::Face::Back);
        // label, layout, vertex, fragment, buffers, topology, cull, depth write, compare, blend
        let (label, layout, vertex, fragment, buffers, topology, cull, depth_write, depth_compare, blend) = match self {
            Pipe::MeshCull => ("mesh cull", PipeLayout::Mesh, "vs_mesh", "fs_mesh", vec![Vertex::LAYOUT], TriangleList, back, true, GreaterEqual, None),
            Pipe::MeshNoCull => ("mesh double-sided", PipeLayout::Mesh, "vs_mesh", "fs_mesh", vec![Vertex::LAYOUT], TriangleList, None, true, GreaterEqual, None),
            Pipe::MeshBlend => ("mesh blend", PipeLayout::Mesh, "vs_mesh", "fs_mesh", vec![Vertex::LAYOUT], TriangleList, None, false, GreaterEqual, alpha),
            Pipe::Pack => ("pack", PipeLayout::Mesh, "vs_pack", "fs_mesh", vec![PACK_VERTEX_LAYOUT, PACK_INSTANCE_LAYOUT], TriangleList, if pack_cull { back } else { None }, true, GreaterEqual, None),
            Pipe::Wire => ("wire", PipeLayout::Mesh, "vs_mesh", "fs_solid", vec![Vertex::LAYOUT], TriangleList, None, true, Always, None),
            Pipe::Tree => ("tree", PipeLayout::Tree, "vs_tree", "fs_tree", vec![TREE_INSTANCE_LAYOUT], TriangleList, None, true, GreaterEqual, None),
            Pipe::Impostor => ("impostor", PipeLayout::Tree, "vs_impostor", "fs_impostor", vec![IMPOSTOR_INSTANCE_LAYOUT], TriangleList, None, true, GreaterEqual, None),
            Pipe::Sky => ("sky", PipeLayout::Line, "vs_sky", "fs_sky", vec![], TriangleList, None, false, Always, None),
            Pipe::LineDepth => ("line depth", PipeLayout::Line, "vs_line", "fs_line", vec![LineVertex::LAYOUT], LineList, None, false, GreaterEqual, alpha),
            Pipe::LineOverlay => ("line overlay", PipeLayout::Line, "vs_line", "fs_line", vec![LineVertex::LAYOUT], LineList, None, false, Always, alpha),
        };
        let polygon = if self == Pipe::Wire { wgpu::PolygonMode::Line } else { wgpu::PolygonMode::Fill };
        PipeSpec { label, layout, vertex, fragment, buffers, topology, cull, polygon, depth_write, depth_compare, blend }
    }
}

pub struct Renderer {
    pub layouts: Layouts,
    pub samples: u32,
    pub color_format: wgpu::TextureFormat,
    mesh_cull: wgpu::RenderPipeline,
    mesh_nocull: wgpu::RenderPipeline,
    mesh_blend: wgpu::RenderPipeline,
    pack: wgpu::RenderPipeline,
    tree: wgpu::RenderPipeline,
    impostor: wgpu::RenderPipeline,
    sky: wgpu::RenderPipeline,
    line_depth: wgpu::RenderPipeline,
    line_overlay: wgpu::RenderPipeline,
    wire: Option<wgpu::RenderPipeline>,
    globals_buf: wgpu::Buffer,
    globals_bg: wgpu::BindGroup,
    tree_quad: wgpu::Buffer,
    targets: Option<Targets>,
    /// Instance buffers of the runtime mesh packs, by [`PackDraw::slot`].
    pack_buffers: [Option<PackBuffer>; PACK_SLOTS],
}

impl Renderer {
    pub fn new(
        device: &wgpu::Device,
        layouts: Layouts,
        color_format: wgpu::TextureFormat,
        samples: u32,
    ) -> Renderer {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("viewer"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders.wgsl").into()),
        });
        let mesh_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("mesh"),
            bind_group_layouts: &[&layouts.globals, &layouts.materials, &layouts.textures],
            push_constant_ranges: &[],
        });
        let tree_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("tree"),
            bind_group_layouts: &[&layouts.globals, &layouts.textures],
            push_constant_ranges: &[],
        });
        let line_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("line"),
            bind_group_layouts: &[&layouts.globals],
            push_constant_ranges: &[],
        });
        // LODFORGE_VIEW_PACK_CULL=1: cull back faces as for .bto shapes (shows flipped pack triangles).
        let pack_cull = std::env::var_os("LODFORGE_VIEW_PACK_CULL").is_some();
        let pipeline = |pipe: Pipe| {
            let spec = pipe.spec(pack_cull);
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(spec.label),
                layout: Some(match spec.layout {
                    PipeLayout::Mesh => &mesh_layout,
                    PipeLayout::Tree => &tree_layout,
                    PipeLayout::Line => &line_layout,
                }),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(spec.vertex),
                    buffers: &spec.buffers,
                    compilation_options: Default::default(),
                },
                primitive: wgpu::PrimitiveState {
                    topology: spec.topology,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: spec.cull,
                    polygon_mode: spec.polygon,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: spec.depth_write,
                    depth_compare: spec.depth_compare,
                    stencil: Default::default(),
                    bias: Default::default(),
                }),
                multisample: wgpu::MultisampleState {
                    count: samples,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(spec.fragment),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: color_format,
                        blend: spec.blend,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: Default::default(),
                }),
                multiview: None,
                cache: None,
            })
        };
        let wireframe_supported = device
            .features()
            .contains(wgpu::Features::POLYGON_MODE_LINE);
        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<GlobalsGpu>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let globals_bg = globals_bind_group(device, &layouts, &globals_buf, &layouts.white, &layouts.grey);
        let tree_quad = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("tree quad"),
            contents: bytemuck::cast_slice(&[0u16, 1, 2, 2, 1, 3]),
            usage: wgpu::BufferUsages::INDEX,
        });
        Renderer {
            mesh_cull: pipeline(Pipe::MeshCull),
            mesh_nocull: pipeline(Pipe::MeshNoCull),
            mesh_blend: pipeline(Pipe::MeshBlend),
            pack: pipeline(Pipe::Pack),
            tree: pipeline(Pipe::Tree),
            impostor: pipeline(Pipe::Impostor),
            sky: pipeline(Pipe::Sky),
            line_depth: pipeline(Pipe::LineDepth),
            line_overlay: pipeline(Pipe::LineOverlay),
            wire: wireframe_supported.then(|| pipeline(Pipe::Wire)),
            layouts,
            samples,
            color_format,
            globals_buf,
            globals_bg,
            tree_quad,
            targets: None,
            pack_buffers: [None, None],
        }
    }

    /// Binds the game's projected diffuse and noise textures (snow / ash LOD) from the load
    /// order; keeps the placeholders when they are absent.
    pub fn set_projected(&mut self, device: &wgpu::Device, cache: &TexCache, files: &dyn Files) {
        let diffuse = cache.get(files, crate::snow::PROJECTED_DIFFUSE, true);
        let noise = cache.get(files, crate::snow::PROJECTED_NOISE, false);
        let d = diffuse.unwrap_or_else(|| self.layouts.white.clone());
        let n = noise.unwrap_or_else(|| self.layouts.grey.clone());
        self.globals_bg = globals_bind_group(device, &self.layouts, &self.globals_buf, &d, &n);
    }

    fn targets(&mut self, device: &wgpu::Device, width: u32, height: u32) -> &Targets {
        if self
            .targets
            .as_ref()
            .is_none_or(|t| t.width != width || t.height != height)
        {
            let size = wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            };
            let msaa = (self.samples > 1).then(|| {
                device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("msaa"),
                        size,
                        mip_level_count: 1,
                        sample_count: self.samples,
                        dimension: wgpu::TextureDimension::D2,
                        format: self.color_format,
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            });
            let depth = device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("depth"),
                    size,
                    mip_level_count: 1,
                    sample_count: self.samples,
                    dimension: wgpu::TextureDimension::D2,
                    format: DEPTH_FORMAT,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            self.targets = Some(Targets {
                width,
                height,
                msaa,
                depth,
            });
        }
        self.targets.as_ref().unwrap()
    }

    /// Puts the instances of the frame's mesh packs into their slots' buffers: a buffer grows
    /// (doubling) when a frame needs more room and is written only when the instances changed.
    fn upload_pack_instances(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, packs: &[PackDraw<'_>]) {
        let stride = std::mem::size_of::<crate::runtime::PackInstance>() as u64;
        for p in packs {
            let count = p.frame.instances.len() as u64;
            let Some(slot) = self.pack_buffers.get_mut(p.slot) else { continue };
            if count == 0 {
                continue;
            }
            if slot.as_ref().is_none_or(|b| b.capacity < count) {
                let capacity = count.next_power_of_two().max(PACK_BUFFER_MIN);
                *slot = Some(PackBuffer {
                    buffer: device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("pack instances"),
                        size: capacity * stride,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }),
                    capacity,
                    revision: None,
                });
            }
            let b = slot.as_mut().expect("the slot's buffer");
            if p.revision.is_none() || b.revision != p.revision {
                queue.write_buffer(&b.buffer, 0, bytemuck::cast_slice(&p.frame.instances));
                b.revision = p.revision;
            }
        }
    }

    /// Draws a frame into `target` (resolving MSAA), clearing colour and depth first.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        width: u32,
        height: u32,
        globals: &GlobalsGpu,
        frame: &Frame<'_>,
    ) {
        queue.write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(globals));
        let line_buf = |v: &[LineVertex]| {
            (!v.is_empty()).then(|| {
                device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("lines"),
                    contents: bytemuck::cast_slice(v),
                    usage: wgpu::BufferUsages::VERTEX,
                })
            })
        };
        let (lines, overlay) = (line_buf(&frame.lines), line_buf(&frame.overlay));
        self.upload_pack_instances(device, queue, &frame.packs);
        let t = self.targets(device, width.max(1), height.max(1));
        let (view, resolve) = match &t.msaa {
            Some(m) => (m, Some(target)),
            None => (target, None),
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("scene"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: frame.clear[0],
                        g: frame.clear[1],
                        b: frame.clear[2],
                        a: frame.clear[3],
                    }),
                    store: if resolve.is_some() {
                        wgpu::StoreOp::Discard
                    } else {
                        wgpu::StoreOp::Store
                    },
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &t.depth,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_bind_group(0, &self.globals_bg, &[]);
        if frame.sky {
            pass.set_pipeline(&self.sky);
            pass.draw(0..3, 0..1);
        }
        // Opaque: single-sided, then double-sided; blended last.
        let (single, double, blended) = split_shapes(&frame.shapes);
        draw_shapes(&mut pass, &self.mesh_cull, single);
        draw_shapes(&mut pass, &self.mesh_nocull, double);
        if !frame.packs.is_empty() {
            pass.set_pipeline(&self.pack);
            for p in &frame.packs {
                let Some(buf) = self.pack_buffers.get(p.slot).and_then(|b| b.as_ref()) else { continue };
                if p.frame.instances.is_empty() {
                    continue;
                }
                pass.set_bind_group(1, p.materials, &[]);
                pass.set_vertex_buffer(0, p.vbuf.slice(..));
                pass.set_vertex_buffer(1, buf.buffer.slice(..));
                pass.set_index_buffer(p.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                let mut last = u16::MAX;
                for (page, idx, inst) in &p.frame.draws {
                    let Some(bg) = p.pages.get(usize::from(*page)) else { continue };
                    if *page != last {
                        pass.set_bind_group(2, *bg, &[]);
                        last = *page;
                    }
                    pass.draw_indexed(idx.clone(), 0, inst.clone());
                }
            }
        }
        if let Some((inst, ranges, atlas)) = &frame.trees {
            if !ranges.is_empty() {
                pass.set_pipeline(&self.tree);
                pass.set_bind_group(1, *atlas, &[]);
                pass.set_vertex_buffer(0, inst.slice(..));
                pass.set_index_buffer(self.tree_quad.slice(..), wgpu::IndexFormat::Uint16);
                for r in ranges {
                    pass.draw_indexed(0..6, 0, r.clone());
                }
            }
        }
        if let Some((inst, pages)) = &frame.impostors {
            pass.set_pipeline(&self.impostor);
            pass.set_vertex_buffer(0, inst.slice(..));
            pass.set_index_buffer(self.tree_quad.slice(..), wgpu::IndexFormat::Uint16);
            for (range, bg) in pages {
                if !range.is_empty() {
                    pass.set_bind_group(1, *bg, &[]);
                    pass.draw_indexed(0..6, 0, range.clone());
                }
            }
        }
        draw_shapes(&mut pass, &self.mesh_blend, blended);
        if let Some(b) = &lines {
            pass.set_pipeline(&self.line_depth);
            pass.set_vertex_buffer(0, b.slice(..));
            pass.draw(0..frame.lines.len() as u32, 0..1);
        }
        if let (Some(w), false) = (&self.wire, frame.wire.is_empty()) {
            pass.set_pipeline(w);
            for s in &frame.wire {
                pass.set_bind_group(1, s.materials, &[]);
                pass.set_bind_group(2, s.textures, &[]);
                pass.set_vertex_buffer(0, s.vbuf.slice(..));
                pass.set_index_buffer(s.ibuf.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(s.indices.clone(), 0, s.material_index..s.material_index + 1);
            }
        }
        if let Some(b) = &overlay {
            pass.set_pipeline(&self.line_overlay);
            pass.set_vertex_buffer(0, b.slice(..));
            pass.draw(0..frame.overlay.len() as u32, 0..1);
        }
    }
}

/// The frame's shapes by pipeline: single-sided opaque, double-sided opaque, blended. The list
/// is in that order already ([`Frame::shapes`]), so each group is one stretch of it.
fn split_shapes<'f, 'a>(shapes: &'f [DrawShape<'a>]) -> (&'f [DrawShape<'a>], &'f [DrawShape<'a>], &'f [DrawShape<'a>]) {
    let (single, rest) = shapes.split_at(shapes.partition_point(|s| !s.blend && !s.double_sided));
    let (double, blended) = rest.split_at(rest.partition_point(|s| !s.blend));
    debug_assert!(double.iter().all(|s| !s.blend && s.double_sided) && blended.iter().all(|s| s.blend), "the frame's shapes are not in drawing order");
    (single, double, blended)
}

/// Draws one group of shapes with its pipeline, binding only what changes from shape to shape.
fn draw_shapes(pass: &mut wgpu::RenderPass<'_>, pipeline: &wgpu::RenderPipeline, shapes: &[DrawShape<'_>]) {
    pass.set_pipeline(pipeline);
    let mut last_tex: *const wgpu::BindGroup = std::ptr::null();
    let mut last_mat: *const wgpu::BindGroup = std::ptr::null();
    let mut last_v: *const wgpu::Buffer = std::ptr::null();
    for s in shapes {
        if !std::ptr::eq(s.materials, last_mat) {
            pass.set_bind_group(1, s.materials, &[]);
            last_mat = s.materials;
        }
        if !std::ptr::eq(s.textures, last_tex) {
            pass.set_bind_group(2, s.textures, &[]);
            last_tex = s.textures;
        }
        if !std::ptr::eq(s.vbuf, last_v) {
            pass.set_vertex_buffer(0, s.vbuf.slice(..));
            pass.set_index_buffer(s.ibuf.slice(..), wgpu::IndexFormat::Uint32);
            last_v = s.vbuf;
        }
        pass.draw_indexed(s.indices.clone(), 0, s.material_index..s.material_index + 1);
    }
}

fn globals_bind_group(
    device: &wgpu::Device,
    layouts: &Layouts,
    buffer: &wgpu::Buffer,
    projected_diffuse: &GpuTexture,
    projected_noise: &GpuTexture,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("globals"),
        layout: &layouts.globals,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&projected_diffuse.view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(&projected_noise.view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(&layouts.sampler),
            },
        ],
    })
}

/// Line segments of an axis-aligned box.
pub fn box_lines(min: [f32; 3], max: [f32; 3], color: [u8; 4], out: &mut Vec<LineVertex>) {
    let c = |x: usize, y: usize, z: usize| LineVertex {
        pos: [
            if x == 0 { min[0] } else { max[0] },
            if y == 0 { min[1] } else { max[1] },
            if z == 0 { min[2] } else { max[2] },
        ],
        color,
    };
    for z in 0..2 {
        out.extend([
            c(0, 0, z),
            c(1, 0, z),
            c(1, 0, z),
            c(1, 1, z),
            c(1, 1, z),
            c(0, 1, z),
            c(0, 1, z),
            c(0, 0, z),
        ]);
    }
    for (x, y) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
        out.extend([c(x, y, 0), c(x, y, 1)]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shader text is only compiled when a window or a screenshot opens a device; this
    /// catches a broken edit without one.
    #[test]
    fn shader_parses_and_validates() {
        use wgpu::naga;
        let module = naga::front::wgsl::parse_str(include_str!("shaders.wgsl")).expect("shaders.wgsl parses");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all())
            .validate(&module)
            .expect("shaders.wgsl validates");
    }

    /// Every pipeline's state, written out as it was when each pipeline had its own descriptor:
    /// (label, bind groups, vertex and fragment entry, vertex buffers as (stride, per instance),
    /// lines, culled face, wireframe, depth write, depth test always passes, alpha blending).
    #[test]
    fn pipeline_specs_are_the_viewers_pipelines() {
        use PipeLayout::{Line, Mesh, Tree};
        let back = Some(wgpu::Face::Back);
        type Row = (Pipe, &'static str, PipeLayout, &'static str, &'static str, &'static [(u64, bool)], bool, Option<wgpu::Face>, bool, bool, bool, bool);
        let rows: [Row; 10] = [
            (Pipe::MeshCull, "mesh cull", Mesh, "vs_mesh", "fs_mesh", &[(36, false)], false, back, false, true, false, false),
            (Pipe::MeshNoCull, "mesh double-sided", Mesh, "vs_mesh", "fs_mesh", &[(36, false)], false, None, false, true, false, false),
            (Pipe::MeshBlend, "mesh blend", Mesh, "vs_mesh", "fs_mesh", &[(36, false)], false, None, false, false, false, true),
            (Pipe::Pack, "pack", Mesh, "vs_pack", "fs_mesh", &[(40, false), (48, true)], false, None, false, true, false, false),
            (Pipe::Wire, "wire", Mesh, "vs_mesh", "fs_solid", &[(36, false)], false, None, true, true, true, false),
            (Pipe::Tree, "tree", Tree, "vs_tree", "fs_tree", &[(48, true)], false, None, false, true, false, false),
            (Pipe::Impostor, "impostor", Tree, "vs_impostor", "fs_impostor", &[(96, true)], false, None, false, true, false, false),
            (Pipe::Sky, "sky", Line, "vs_sky", "fs_sky", &[], false, None, false, false, true, false),
            (Pipe::LineDepth, "line depth", Line, "vs_line", "fs_line", &[(16, false)], true, None, false, false, false, true),
            (Pipe::LineOverlay, "line overlay", Line, "vs_line", "fs_line", &[(16, false)], true, None, false, false, true, true),
        ];
        for (pipe, label, layout, vertex, fragment, buffers, lines, cull, wireframe, depth_write, always, blend) in rows {
            let s = pipe.spec(false);
            assert_eq!((s.label, s.layout, s.vertex, s.fragment), (label, layout, vertex, fragment), "{pipe:?}");
            let got: Vec<(u64, bool)> = s.buffers.iter().map(|b| (b.array_stride, b.step_mode == wgpu::VertexStepMode::Instance)).collect();
            assert_eq!(got, buffers, "{pipe:?}: vertex buffers");
            assert_eq!(s.topology, if lines { wgpu::PrimitiveTopology::LineList } else { wgpu::PrimitiveTopology::TriangleList }, "{pipe:?}");
            assert_eq!(s.cull, cull, "{pipe:?}: cull");
            assert_eq!(s.polygon, if wireframe { wgpu::PolygonMode::Line } else { wgpu::PolygonMode::Fill }, "{pipe:?}");
            assert_eq!(s.depth_write, depth_write, "{pipe:?}: depth write");
            assert_eq!(s.depth_compare, if always { wgpu::CompareFunction::Always } else { wgpu::CompareFunction::GreaterEqual }, "{pipe:?}");
            assert_eq!(s.blend, blend.then_some(wgpu::BlendState::ALPHA_BLENDING), "{pipe:?}: blend");
            // Every entry point is in the shader.
            let wgsl = include_str!("shaders.wgsl");
            assert!(wgsl.contains(&format!("fn {vertex}(")) && wgsl.contains(&format!("fn {fragment}(")), "{pipe:?}");
        }
        // LODFORGE_VIEW_PACK_CULL culls the packs' back faces and changes nothing else.
        assert_eq!(Pipe::Pack.spec(true).cull, back);
        assert_eq!(Pipe::MeshNoCull.spec(true).cull, None);
    }

    /// The shapes of a frame split into the three groups the passes used to filter out.
    #[test]
    fn shapes_split_by_pipeline() {
        let Ok(gpu) = lodforge_gpu::Gpu::new() else {
            eprintln!("no GPU adapter: shapes_split_by_pipeline skipped");
            return;
        };
        let layouts = Layouts::new(&gpu.device, &gpu.queue);
        let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 64, usage: wgpu::BufferUsages::STORAGE, mapped_at_creation: false });
        let (bg, tex) = (layouts.materials_bind_group(&gpu.device, &buf), layouts.texture_bind_group(&gpu.device, None, None, false));
        let shape = |blend: bool, double_sided: bool, i: u32| DrawShape { vbuf: &buf, ibuf: &buf, materials: &bg, textures: &tex.bind_group, indices: 0..3, material_index: i, blend, double_sided };
        for counts in [[0usize, 0, 0, 0], [3, 0, 0, 0], [0, 2, 0, 0], [0, 0, 1, 2], [2, 3, 1, 0], [1, 1, 2, 2]] {
            // In drawing order: (false, false), (false, true), (true, false), (true, true).
            let mut shapes = Vec::new();
            for (n, (blend, double_sided)) in counts.into_iter().zip([(false, false), (false, true), (true, false), (true, true)]) {
                for _ in 0..n {
                    let id = shapes.len() as u32;
                    shapes.push(shape(blend, double_sided, id));
                }
            }
            let (single, double, blended) = split_shapes(&shapes);
            let ids = |s: &[DrawShape<'_>]| s.iter().map(|d| d.material_index).collect::<Vec<_>>();
            let filtered = |f: fn(&DrawShape<'_>) -> bool| shapes.iter().filter(|d| f(d)).map(|d| d.material_index).collect::<Vec<_>>();
            assert_eq!(ids(single), filtered(|s| !s.blend && !s.double_sided));
            assert_eq!(ids(double), filtered(|s| !s.blend && s.double_sided));
            assert_eq!(ids(blended), filtered(|s| s.blend));
        }
    }

    /// A frame through the real pipelines on a device: every pipeline is created, a shape of
    /// each group and an instanced pack are drawn, and the pack's instance buffer is reused,
    /// skipped and grown without changing the picture. Skipped without a GPU.
    #[test]
    fn draws_a_frame_and_keeps_pack_buffers() {
        use crate::runtime::{PackFrame, PackInstance};
        let Ok(gpu) = lodforge_gpu::Gpu::new() else {
            eprintln!("no GPU adapter: draws_a_frame_and_keeps_pack_buffers skipped");
            return;
        };
        let (device, queue) = (&gpu.device, &gpu.queue);
        let layouts = Layouts::new(device, queue);
        let mut renderer = Renderer::new(device, layouts.clone(), crate::headless::HEADLESS_FORMAT, 4);
        let init = |contents: &[u8], usage| device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents, usage });
        // A triangle facing south at y = `y`, `half` wide and high around (x, z).
        let tri = |x: f32, y: f32, z: f32, half: f32| [[x - half, y, z - half], [x + half, y, z - half], [x, y, z + half]];
        let vertex = |pos: [f32; 3]| Vertex { pos, uv: [0.0; 2], normal: [0, -127, 0, 0], tangent: [127, 0, 0, 0], bitangent: [0, 0, 127, 0], color: [255; 4] };
        // Three shapes of one block: single-sided, double-sided, blended.
        let shape_tris = [tri(-600.0, 0.0, 300.0, 150.0), tri(0.0, 0.0, 300.0, 150.0), tri(600.0, 0.0, 300.0, 150.0)];
        let vertices: Vec<Vertex> = shape_tris.iter().flatten().map(|p| vertex(*p)).collect();
        let vbuf = init(bytemuck::cast_slice(&vertices), wgpu::BufferUsages::VERTEX);
        let ibuf = init(bytemuck::cast_slice(&[0u32, 1, 2, 3, 4, 5, 6, 7, 8]), wgpu::BufferUsages::INDEX);
        let materials = [MaterialGpu { flags: F_HAS_NORMALS, ..Default::default() }; 3];
        let materials_buf = init(bytemuck::cast_slice(&materials), wgpu::BufferUsages::STORAGE);
        let materials_bg = layouts.materials_bind_group(device, &materials_buf);
        let white = layouts.texture_bind_group(device, None, None, true);
        let shape = |i: u32, blend: bool, double_sided: bool| DrawShape { vbuf: &vbuf, ibuf: &ibuf, materials: &materials_bg, textures: &white.bind_group, indices: i * 3..i * 3 + 3, material_index: i, blend, double_sided };
        // A pack of one small triangle, instanced along x below the shapes.
        let pack_vertices: Vec<PackVertex> = tri(0.0, 0.0, 0.0, 20.0).iter().map(|p| PackVertex { pos: *p, uv: [0.0; 2], normal: [0, -127, 0, 0], tangent: [127, 0, 0, 0], bitangent: [0, 0, 127, 0], color: [255; 4], page: 0 }).collect();
        let pack_vbuf = init(bytemuck::cast_slice(&pack_vertices), wgpu::BufferUsages::VERTEX);
        let pack_ibuf = init(bytemuck::cast_slice(&[0u32, 1, 2]), wgpu::BufferUsages::INDEX);
        let pack_materials_buf = init(bytemuck::cast_slice(&[MaterialGpu { flags: F_HAS_NORMALS | F_DOUBLE_SIDED, ..Default::default() }]), wgpu::BufferUsages::STORAGE);
        let pack_materials = layouts.materials_bind_group(device, &pack_materials_buf);
        let pack_frame = |n: u32| PackFrame {
            instances: (0..n).map(|i| PackInstance { rows: [[1.0, 0.0, 0.0, -700.0 + i as f32 * 1400.0 / n as f32], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, -300.0]] }).collect(),
            draws: vec![(0, 0..3, 0..n)],
            triangles: u64::from(n),
        };
        let cam = crate::camera::FreeCam { pos: [0.0, -1500.0, 0.0], yaw: 0.0, pitch: 0.0, fov: 70.0 };
        let view = crate::camera::ViewParams::free(&cam, 1.0);
        let settings = crate::viewstate::ViewSettings { atmosphere: false, sky: [0.0; 3], ..Default::default() };
        let globals = crate::viewstate::globals(&crate::scene::Scene::new(0), &settings, &view);
        let draw = |renderer: &mut Renderer, pack: &PackFrame, revision: Option<u64>, with_shapes: bool| {
            let mut frame = crate::viewstate::empty_frame(&settings, &view);
            if with_shapes {
                frame.shapes = vec![shape(0, false, false), shape(1, false, true), shape(2, true, true)];
            }
            frame.packs.push(PackDraw { vbuf: &pack_vbuf, ibuf: &pack_ibuf, materials: &pack_materials, pages: vec![&white.bind_group], frame: Cow::Borrowed(pack), slot: PACK_STATICS, revision });
            frame.overlay.extend([LineVertex { pos: [-700.0, 0.0, 600.0], color: [255; 4] }, LineVertex { pos: [700.0, 0.0, 600.0], color: [255; 4] }]);
            crate::headless::render_rgba(device, queue, renderer, 256, 256, &globals, &frame).expect("a frame")
        };
        let lit = |image: &[u8], rows: std::ops::Range<usize>| image.chunks_exact(4).enumerate().filter(|(i, p)| rows.contains(&(i / 256)) && p[..3] != [0, 0, 0]).count();
        let few = pack_frame(8);
        let first = draw(&mut renderer, &few, None, true);
        // The shapes are in the upper half, the pack's instances in the lower one.
        assert!(lit(&first, 0..128) > 500, "shapes: {} pixels", lit(&first, 0..128));
        let pack_pixels = lit(&first, 128..256);
        assert!(pack_pixels > 20, "pack: {pack_pixels} pixels");
        // The same instances again, tracked: uploaded once, then left alone.
        assert_eq!(draw(&mut renderer, &few, Some(1), true), first);
        assert_eq!(draw(&mut renderer, &few, Some(1), true), first);
        // More instances than the buffer holds: it grows, and the new instances are drawn.
        let capacity = renderer.pack_buffers[PACK_STATICS].as_ref().unwrap().capacity;
        let many = pack_frame(capacity as u32 * 3);
        let grown = draw(&mut renderer, &many, Some(2), true);
        assert!(renderer.pack_buffers[PACK_STATICS].as_ref().unwrap().capacity >= capacity * 3);
        assert!(lit(&grown, 128..256) > pack_pixels * 2, "{} pixels", lit(&grown, 128..256));
        // Back to the few: the larger buffer is kept and holds the few again.
        assert_eq!(draw(&mut renderer, &few, Some(3), true), first);
        // Without the shapes only the pack and the overlay line remain.
        let pack_only = draw(&mut renderer, &few, Some(3), false);
        assert_eq!(lit(&pack_only, 128..256), pack_pixels);
        assert!(lit(&pack_only, 0..128) < lit(&first, 0..128));
    }

    #[test]
    fn layouts_match_struct_sizes() {
        assert_eq!(std::mem::size_of::<Vertex>(), 36);
        assert_eq!(std::mem::size_of::<MaterialGpu>(), 64);
        assert_eq!(std::mem::size_of::<LineVertex>(), 16);
        assert_eq!(std::mem::size_of::<crate::trees::TreeInstance>(), 48);
        assert_eq!(std::mem::size_of::<GlobalsGpu>() % 16, 0);
        assert_eq!(snorm([1.0, -1.0, 0.0]), [127, -127, 0, 0]);
        assert_eq!(Shading::parse("by level"), Some(Shading::Level));
        assert_eq!(Shading::parse("kind"), Some(Shading::Kind));
    }
}
