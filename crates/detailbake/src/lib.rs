// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! Hi-to-lo detail bake for rock and mountain LOD models.
//!
//! A LOD model keeps a small share of its full model's triangles and shows the full model's
//! tiling texture, so at distance it loses the large-scale shape and shading of the rock and
//! reads as a flat, vertex-coloured slab. The bake gives the LOD model its own texture:
//!
//! 1. the LOD mesh is cut into non-overlapping planar charts (region growing within a 50 degree
//!    normal cone, a 2D overlap test per triangle), packed by their real shape on a 4-texel
//!    grid at one texel density, in a power-of-two texture (height cut to what the charts use);
//! 2. rays along the LOD surface normal find the full model under each texel (2 x 2 samples):
//!    albedo = full diffuse x vertex colours (PBR albedo x0.65, the brightness the LOD shader
//!    shows), normal = the full model's normal-mapped normal re-expressed in the LOD mesh's
//!    tangent frame, ambient occlusion = self-occlusion rays on the full model x RMAOS AO;
//! 3. AO only adds contrast: the albedo mean stays the mean of texture x vertex colour (the full
//!    model's vertex colours already carry the artist's occlusion);
//! 4. where the full model has no surface (LOD skirts, filled gaps) the texel shows what the LOD
//!    model itself shows, its tiling texture through its own UVs.
//!
//! Tangent frames follow the game: the Lighting vertex shader builds its TBN rows as
//! (bitangent field, tangent field, normal), so a normal map's x runs along the NIF bitangent
//! field and y along the tangent field (`objlod::mesh::tangents_from_uv` writes them that way).

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Result, anyhow, bail};
use glam::{Vec2, Vec3};
use lodforge_dds::mips::{self, Edge, MipKind};
use lodforge_gpu::{Bc7Quality, RgbaImage};
use lodforge_nif::{AvObject, Block, LightingShader, Nif, Node, ObjectNet, TriShape};
use lodforge_objlod::mesh::{LodMesh, MeshPart, ShaderSource};
use rayon::prelude::*;

use lodforge_nif::flags::{ALPHA_BLEND, ALPHA_TEST, SLSF2_VERTEX_COLORS};
/// The PBR albedo scale for LOD ([`lodforge_dds::pbr_scale`], a build's `--pbr-scale`).
pub fn pbr_scale() -> f32 {
    lodforge_dds::pbr_scale()
}
/// Supersamples per texel along each axis.
const SS: u32 = 2;
/// Packing grid cell in texels; charts keep one free cell around them (the gutter).
const BLOCK: u32 = 4;
/// Smallest texture side the unwrap tries.
const MIN_TEXTURE_SIZE: u32 = 32;
/// Widest angle (degrees) between a chart's seed normal and a triangle it takes in.
const CHART_CONE_DEGREES: f32 = 50.0;
/// Most vertices of a LOD model the bake takes on.
const MAX_LOD_VERTICES: usize = 60_000;
/// Ambient-occlusion ray length: this share of the full model's diagonal, within these bounds
/// (game units).
const AO_RADIUS: (f32, f32, f32) = (0.08, 128.0, 1024.0);
/// How far along the LOD normal (both ways) the full model's surface is looked for: share of the
/// diagonal and bounds, as [AO_RADIUS].
const SEARCH_DISTANCE: (f32, f32, f32) = (0.06, 64.0, 512.0);
/// Alpha-tested layers a bake ray passes through before it gives up.
const MAX_ALPHA_LAYERS: usize = 8;
/// Alpha cut-off of a blended (not alpha-tested) shape.
const BLEND_CUTOFF: f32 = 0.5;
/// Encoder of the baked textures (CPU, so bakes run beside each other without the GPU).
const BAKE_BC7_QUALITY: Bc7Quality = Bc7Quality::High;
/// Albedo alpha marker during the bake: a texel without AO (kept out of the balance).
const FIXED: f32 = 2.0;

/// Bake settings of one LOD model.
#[derive(Debug, Clone, Copy)]
pub struct Params {
    /// Target texels per world unit (lowered when the charts do not fit `max_size`).
    pub density: f32,
    pub max_size: u32,
    pub ao_rays: u32,
    /// 0..1: how much of the AO contrast reaches the albedo.
    pub ao_strength: f32,
    /// PBR bakes for PBR full models: albedo as it is plus an RMAOS map, for the static pack's
    /// PBR pages (TruePBR LOD shaders). Off by default: measured 2026-10-31 in Community Shaders
    /// 1.9.1, the TruePBR LOD path draws them about 25% brighter than the full rocks, while the
    /// vanilla bake (PBR albedo x the PBR scale, AO in the albedo) matches them.
    pub pbr: bool,
}

impl Params {
    /// The defaults per LOD level (4, 8, 16): about 1:1 texels on a 3440 px wide screen at
    /// the distance each level starts.
    pub fn for_level(level: u8) -> Params {
        let density = match level {
            0..=4 => 0.3,
            5..=8 => 0.08,
            _ => 0.04,
        };
        Params { density, max_size: 2048, ao_rays: 48, ao_strength: 0.85, pbr: false }
    }
}

mod bake;
mod bvh;
mod dilate;
mod source;
mod textures;
mod unwrap;
mod write;

pub use bake::{Baked, bake};
pub use source::{Source, has_cutout_parts};
pub use textures::{Tex, Textures, texture_path};
pub use write::encode_dds;

use bake::*;
use bvh::*;
use dilate::*;
use textures::*;
use unwrap::*;
use write::*;

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall of two triangles baked against itself: every sample hits, the bake writes a
    /// readable NIF and DDS, and the baked normal map is flat (the LOD and full surfaces agree).
    /// A 1000 x 1000 wall in the xz plane at `y`, facing -y, subdivided `nx` times.
    fn wall(nx: usize, y: f32, texture: &str) -> MeshPart {
        let mut positions = Vec::new();
        let mut uvs = Vec::new();
        for j in 0..=nx {
            for i in 0..=nx {
                let (u, v) = (i as f32 / nx as f32, j as f32 / nx as f32);
                positions.push([u * 1000.0, y, v * 1000.0]);
                uvs.push([u, v]);
            }
        }
        let mut triangles = Vec::new();
        let row = nx as u16 + 1;
        for j in 0..nx as u16 {
            for i in 0..nx as u16 {
                let a = j * row + i;
                triangles.push([a, a + row, a + 1]);
                triangles.push([a + 1, a + row, a + row + 1]);
            }
        }
        let normals = vec![[0.0, -1.0, 0.0]; positions.len()];
        let (tangents, bitangents) = lodforge_objlod::mesh::tangents_from_uv(&positions, &uvs, &normals, &triangles);
        let mut textures: [String; 9] = Default::default();
        textures[0] = texture.into();
        MeshPart { name: "Rock".into(), index: 0, textures, shader: ShaderSource::Lighting(LightingShader::default()), positions, uvs, normals, tangents, bitangents, colors: None, triangles, source_normals: true, source_tangents: true, legacy: false, alpha: None }
    }

    /// A one-colour 16 x 16 BC7 DDS.
    fn solid_dds(c: [u8; 4]) -> Vec<u8> {
        let rgba: Vec<u8> = (0..16 * 16).flat_map(|_| c).collect();
        lodforge_dds::write_bc7(16, 16, &[lodforge_gpu::bc7_cpu::encode(&RgbaImage { width: 16, height: 16, rgba: &rgba }, Bc7Quality::High)])
    }

    /// An alpha-tested overlay whose texels are all holes, 20 units in front of a rock wall: the
    /// bake shows the wall's colour, and a LOD model with such a part is reported as cut-out.
    #[test]
    fn rays_pass_through_alpha_holes() {
        let mut overlay = wall(4, -20.0, "textures\\test\\moss.dds");
        overlay.alpha = Some((0x200, 128));
        let full = LodMesh { path: "full.nif".into(), parts: vec![wall(8, 0.0, "textures\\test\\rock.dds"), overlay.clone()], warnings: vec![], skipped: 0 };
        let lod = LodMesh { path: "lod.nif".into(), parts: vec![wall(1, -30.0, "textures\\test\\rock.dds")], warnings: vec![], skipped: 0 };
        assert!(!has_cutout_parts(&lod));
        assert!(has_cutout_parts(&LodMesh { path: "x.nif".into(), parts: vec![overlay], warnings: vec![], skipped: 0 }));
        let (rock, moss) = (solid_dds([200, 40, 40, 255]), solid_dds([40, 200, 40, 0]));
        let read = move |p: &str| match p {
            "textures\\test\\rock.dds" => Some(rock.clone()),
            "textures\\test\\moss.dds" => Some(moss.clone()),
            _ => None,
        };
        let exists = |_: &str| false;
        let tex = Textures::new(&read, &exists);
        let src = Source::new(&full).expect("source");
        let b = bake(&src, &lod, &tex, &Params { density: 0.05, max_size: 256, ao_rays: 8, ao_strength: 0.0, pbr: false }, "textures\\out.dds", "textures\\out_n.dds").expect("bake");
        let info = lodforge_dds::parse(&b.diffuse).expect("dds");
        let img = lodforge_dds::decode(&b.diffuse, &info, 0).expect("decode");
        let c = &img.rgba[((img.height / 4) * img.width + img.width / 4) as usize * 4..][..3];
        assert!(c[0] > 150 && c[1] < 90, "the overlay's colour came through: {c:?}");
    }

    #[test]
    fn flat_wall_bakes_flat() {
        let full = LodMesh { path: "full.nif".into(), parts: vec![wall(8, 0.0, "textures\\test\\rock.dds")], warnings: vec![], skipped: 0 };
        let lod = LodMesh { path: "lod.nif".into(), parts: vec![wall(1, 0.0, "textures\\test\\rock.dds")], warnings: vec![], skipped: 0 };
        let dds = solid_dds([128, 100, 80, 255]);
        let read = move |p: &str| (p == "textures\\test\\rock.dds").then(|| dds.clone());
        let exists = |_: &str| false;
        let tex = Textures::new(&read, &exists);
        let src = Source::new(&full).expect("source");
        let b = bake(&src, &lod, &tex, &Params { density: 0.05, max_size: 256, ao_rays: 8, ao_strength: 0.85, pbr: false }, "textures\\out.dds", "textures\\out_n.dds").expect("bake");
        assert!(b.misses * 50 < b.samples, "{} of {} samples missed", b.misses, b.samples);
        assert!(b.width >= 32 && b.width <= 256, "{}x{}", b.width, b.height);
        let nif = lodforge_nif::parse(&b.nif).expect("nif");
        assert_eq!(nif.block_type(0), "BSFadeNode");
        assert!(nif.blocks.iter().any(|x| matches!(x, Block::TriShape(s) if s.triangles.len() == 2)));
        let info = lodforge_dds::parse(&b.normal).expect("dds");
        let img = lodforge_dds::decode(&b.normal, &info, 0).expect("decode");
        // Centre texel of the (single) chart: flat normal (128, 128, 255) within BC7 error.
        let c = &img.rgba[((img.height / 4) * img.width + img.width / 4) as usize * 4..][..3];
        assert!((c[0] as i32 - 128).abs() <= 6 && (c[1] as i32 - 128).abs() <= 6 && c[2] >= 245, "{c:?}");
    }
}

#[cfg(test)]
mod review_tests {
    use super::*;

    /// Every width at or above a texture's own is its top level: one decoded copy, one read.
    #[test]
    fn the_texture_cache_holds_a_level_once() {
        let rgba: Vec<u8> = (0..16 * 16).flat_map(|_| [10u8, 20, 30, 255]).collect();
        let dds = lodforge_dds::write_bc7(16, 16, &[lodforge_gpu::bc7_cpu::encode(&RgbaImage { width: 16, height: 16, rgba: &rgba }, Bc7Quality::High)]);
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = |p: &str| {
            reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            (p == "textures/a.dds").then(|| dds.clone())
        };
        let exists = |_: &str| false;
        let tex = Textures::new(&read, &exists);
        let a = tex.get("textures/a.dds", 16).expect("texture");
        for want in [1, 16, 64, 4096] {
            assert!(Arc::ptr_eq(&a, &tex.get("textures/a.dds", want).expect("texture")), "want {want}");
        }
        assert_eq!(tex.cache.lock().unwrap().len(), 1);
        assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 1);
        // A missing texture is remembered too.
        assert!(tex.get("textures/none.dds", 16).is_none() && tex.get("textures/none.dds", 32).is_none());
        assert_eq!(reads.load(std::sync::atomic::Ordering::Relaxed), 2);
        assert_eq!(level_for(1024, 11, 256), 2);
        assert_eq!(level_for(1024, 11, 4096), 0);
        assert_eq!(level_for(1024, 1, 16), 0);
    }

    /// Paths with folders before `textures\` resolve as they do for the renderers.
    #[test]
    fn texture_paths_drop_leading_folders() {
        assert_eq!(texture_path(r"SkyrimHD\build\PC\Data\Textures\Rock.dds").as_deref(), Some(r"textures\rock.dds"));
        assert_eq!(texture_path(" data/textures/a.dds ").as_deref(), Some(r"textures\a.dds"));
        assert_eq!(texture_path(r"landscape\a.dds").as_deref(), Some(r"textures\landscape\a.dds"));
        assert_eq!(texture_path("  "), None);
    }
}
