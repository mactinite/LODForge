// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! Skyrim SE NIF reader and writer (file version 20.2.0.7, user version 12, BS version 100),
//! written from the niftools NIF format specification (`nif.xml`, niftoolsxml 0.10.0.0, commit
//! `028cb35b`, 2023-06-17) and the layouts observed in generated LOD files.
//!
//! Skyrim LE files (BS version 83) are read too, for LOD meshes that mods and DynDOLOD Resources
//! still ship in that format: NiTriShape / NiTriStrips with their NiTriShapeData /
//! NiTriStripsData decode into [`Block::TriShape`] (geometry pulled from the data block, flagged
//! [`TriShape::legacy`]). LE files are read-only: [`Nif::to_bytes`] refuses them.
//!
//! The header lists every block's type and byte size, so blocks LOD does not need are kept as
//! [`Block::Unknown`] and skipped exactly (their bytes are kept in [`Nif::raw_blocks`] so they can
//! be written back verbatim). Decoded blocks: NiNode family, BSTriShape family (incl.
//! BSSubIndexTriShape segments), BSLightingShaderProperty (all SSE fields), BSEffectShaderProperty
//! (leading fields only), BSShaderTextureSet, NiAlphaProperty, BSMultiBound, BSMultiBoundAABB.
//!
//! Header layout (nif.xml `Header`): text line, version u32, endian u8, user version u32, block
//! count u32, BS version u32, 3 export strings (u8 length incl. NUL), block type count u16, block
//! types (u32-sized strings), block type index u16[n], block sizes u32[n], string count u32,
//! max string length u32, strings (u32-sized), group count u32, groups u32[]. Footer: root count
//! u32 + root refs.
//!
//! Writing: [`Nif::to_bytes`] re-encodes every decoded block (see [`writer`]) and rebuilds the
//! block type, block size and string tables (kept when present, else in first-use order), so a
//! parsed file round-trips byte for byte. Terrain LOD files are assembled by the `lodforge-btr`
//! crate on top of this writer.

//!
//! Layout of the crate: [`types`] (the data model), [`parse`] and [`legacy`] (SSE and LE
//! readers), [`codec`] (vertex number encodings), [`paths`] (asset paths), [`scene`] (the node
//! walk every mesh consumer shares, with its transform type), [`writer`] and [`anim`]. Everything
//! is re-exported here, so `lodforge_nif::Nif`, `lodforge_nif::parse` and the like stay as they
//! were.

pub mod anim;
pub mod codec;
mod legacy;
pub mod parse;
pub mod paths;
mod reader;
pub mod scene;
pub mod types;
pub mod writer;

pub use codec::{byte_to_float, f32_to_half, float_to_byte, half_to_f32};
pub use parse::{LE_BS_VERSION, ParseOptions, WRITABLE_TYPES, parse, parse_all_geometry, parse_with};
pub use paths::{data_folder_start, texture_path};
pub use scene::{MAX_NODE_DEPTH, Xf};
pub use types::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a NIF file")]
    NotNif,
    #[error("unsupported NIF version {version:#010x} / user {user_version} / BS {bs_version}")]
    Unsupported { version: u32, user_version: u32, bs_version: u32 },
    #[error("truncated NIF at {offset:#x} while reading {what}")]
    Truncated { offset: usize, what: &'static str },
    #[error("vertex attributes need {computed} bytes but the stride is {stride} (desc {desc:#018x})")]
    VertexLayout { desc: u64, computed: usize, stride: usize },
    #[error("block {index} ({type_name}): {what}")]
    BadBlock { index: usize, type_name: String, what: String },
    #[error("cannot write: {0}")]
    Write(String),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Block reference: index into [`Nif::blocks`], `None` for -1.
pub type Ref = Option<u32>;


#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy::le_geometry_data;
    use crate::reader::Reader;

    #[test]
    fn data_folder_is_a_whole_folder() {
        assert_eq!(data_folder_start(r"textures\a.dds", "textures"), Some(0));
        assert_eq!(data_folder_start(r"data\textures\a.dds", "textures"), Some(5));
        assert_eq!(data_folder_start(r"skyrimhd\build\pc\data\textures\a.dds", "textures"), Some(23));
        // Mod folders ending in the name are path, not prefix.
        assert_eq!(data_folder_start(r"xjkcowtextures\a.dds", "textures"), None);
        assert_eq!(data_folder_start(r"xjkcowmeshes\architecture\a.nif", "meshes"), None);
        assert_eq!(data_folder_start(r"data\xjkcowtextures\textures\a.dds", "textures"), Some(20));
        assert_eq!(data_folder_start(r"texturesx\a.dds", "textures"), None);
        assert_eq!(data_folder_start("textures", "textures"), None);
    }

    #[test]
    fn halves() {
        assert_eq!(half_to_f32(0x3C00), 1.0);
        assert_eq!(half_to_f32(0xC000), -2.0);
        assert_eq!(half_to_f32(0x3800), 0.5);
        assert_eq!(half_to_f32(0x0001), 5.960_464_5e-8);
    }

    #[test]
    fn half_round_trip_all() {
        // Every finite half decodes to an f32 that encodes back to the same bits.
        for h in 0..=u16::MAX {
            if (h >> 10) & 0x1F == 0x1F {
                continue;
            }
            assert_eq!(f32_to_half(half_to_f32(h)), h, "half {h:#06x}");
        }
    }

    #[test]
    fn half_rounding_is_ieee() {
        assert_eq!(f32_to_half(1.0), 0x3C00);
        assert_eq!(f32_to_half(-2.0), 0xC000);
        // 1 + 2^-11 is exactly between 0x3C00 and 0x3C01: ties go to even.
        assert_eq!(f32_to_half(1.0 + 1.0 / 2048.0), 0x3C00);
        assert_eq!(f32_to_half(1.0 + 3.0 / 2048.0), 0x3C02);
        assert_eq!(f32_to_half(1.0 + 1.0 / 4096.0), 0x3C00);
        // Values beyond the largest finite half become infinity.
        assert_eq!(f32_to_half(65519.0), 0x7BFF);
        assert_eq!(f32_to_half(65520.0), 0x7C00);
        assert_eq!(f32_to_half(70000.0), 0x7C00);
        assert_eq!(f32_to_half(f32::INFINITY), 0x7C00);
        assert_eq!(f32_to_half(-0.0), 0x8000);
        assert_eq!(f32_to_half(1e-9), 0x0000);
        // Subnormal halves: 2^-24 and its rounding neighbourhood.
        assert_eq!(f32_to_half(5.960_464_5e-8), 0x0001);
        assert_eq!(f32_to_half(2.0f32.powi(-25) * 1.5), 0x0001);
        // Terrain UVs: 1/32 steps across a quad.
        assert_eq!(f32_to_half(0.03125), 0x2800);
        assert_eq!(f32_to_half(0.5), 0x3800);
        assert_eq!(f32_to_half(1.0 / 3.0), 0x3555);
    }

    #[test]
    fn normal_bytes_round_trip() {
        for b in 0..=255u8 {
            assert_eq!(float_to_byte(byte_to_float(b)), b);
        }
        assert_eq!(float_to_byte(0.0), 128);
        assert_eq!(float_to_byte(-1.0), 0);
        assert_eq!(float_to_byte(1.0), 255);
        assert_eq!(float_to_byte(7.0), 255);
    }

    #[test]
    fn vertex_desc() {
        // pos(16) uv@16 normal@20 tangent@24 color@28, stride 32: nibbles 8 | uv 4 | normal 5 | tangent 6 | color 7.
        let d = VertexDesc(0x0765_0408 | (u64::from(va::VERTEX | va::UVS | va::NORMALS | va::TANGENTS | va::COLORS) << 44));
        assert_eq!(d.stride(), 32);
        assert!(d.has(va::COLORS));
        let l = d.layout();
        assert_eq!((l.uv, l.normal, l.tangent, l.color, l.size), (Some(16), Some(20), Some(24), Some(28), 32));
    }

    #[test]
    fn sse_desc_matches_observed_values() {
        let d = VertexDesc::sse(va::VERTEX | va::UVS);
        assert_eq!(d.0, 0x0000_3000_0000_0405);
        assert_eq!(d.stride(), 20);
        assert_eq!(d.layout().size, 20);
        let d = VertexDesc::sse(va::VERTEX);
        assert_eq!(d.0, 0x0000_1000_0000_0404);
        assert_eq!((d.stride(), d.layout().size), (16, 16));
        let d = VertexDesc::with_attributes(true, true, true, true, true);
        assert_eq!(d.0, 0x0003_b000_0765_0408);
        assert_eq!(d.layout().size, d.stride());
    }

    /// NiGeometryData header + per-vertex arrays for an LE data block test.
    fn le_data_bytes(verts: &[[f32; 3]], with_tangents: bool, colors: bool) -> Vec<u8> {
        let mut b = Vec::new();
        let f = |b: &mut Vec<u8>, v: f32| b.extend_from_slice(&v.to_le_bytes());
        b.extend_from_slice(&0i32.to_le_bytes()); // group id
        b.extend_from_slice(&(verts.len() as u16).to_le_bytes());
        b.extend_from_slice(&[0, 0, 1]); // keep, compress, has vertices
        for v in verts {
            v.iter().for_each(|&c| f(&mut b, c));
        }
        b.extend_from_slice(&[1, if with_tangents { 0x10 } else { 0 }]); // uv sets, extra vector flags
        b.extend_from_slice(&0u32.to_le_bytes()); // material crc
        b.push(1); // has normals
        for _ in verts {
            [0.0, 0.0, 1.0].iter().for_each(|&c| f(&mut b, c));
        }
        if with_tangents {
            for _ in 0..2 * verts.len() {
                [1.0, 0.0, 0.0].iter().for_each(|&c| f(&mut b, c));
            }
        }
        [0.5, 0.5, 0.0, 2.0].iter().for_each(|&c| f(&mut b, c)); // center, radius
        b.push(u8::from(colors));
        if colors {
            for _ in verts {
                [0.25, 0.5, 1.0, 1.0].iter().for_each(|&c| f(&mut b, c));
            }
        }
        for v in verts {
            f(&mut b, v[0]);
            f(&mut b, v[1]);
        }
        b.extend_from_slice(&0u16.to_le_bytes()); // consistency
        b.extend_from_slice(&(-1i32).to_le_bytes()); // additional data
        b
    }

    #[test]
    fn le_tri_shape_data() {
        let verts = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let mut b = le_data_bytes(&verts, true, true);
        b.extend_from_slice(&1u16.to_le_bytes()); // triangles
        b.extend_from_slice(&3u32.to_le_bytes()); // points
        b.push(1);
        [0u16, 1, 2].iter().for_each(|i| b.extend_from_slice(&i.to_le_bytes()));
        b.extend_from_slice(&0u16.to_le_bytes()); // match groups
        let mut r = Reader::new(&b);
        let d = le_geometry_data(&mut r, false).unwrap();
        assert!(r.rest().is_empty());
        assert_eq!(d.vertices, verts);
        assert_eq!((d.tangents.len(), d.bitangents.len()), (3, 3));
        assert_eq!(d.colors[0], [0.25, 0.5, 1.0, 1.0]);
        assert_eq!(d.uvs[1], [1.0, 0.0]);
        assert_eq!(d.triangles, vec![[0, 1, 2]]);
    }

    #[test]
    fn le_strips_become_triangles() {
        let verts = [[0.0; 3]; 5];
        let mut b = le_data_bytes(&verts, false, false);
        b.extend_from_slice(&3u16.to_le_bytes()); // triangles
        b.extend_from_slice(&1u16.to_le_bytes()); // strips
        b.extend_from_slice(&6u16.to_le_bytes()); // strip length
        b.push(1);
        // 0 1 2 3 3 4: the repeated 3 makes two degenerate triangles that are skipped.
        [0u16, 1, 2, 3, 3, 4].iter().for_each(|i| b.extend_from_slice(&i.to_le_bytes()));
        let mut r = Reader::new(&b);
        let d = le_geometry_data(&mut r, true).unwrap();
        assert!(d.tangents.is_empty() && d.colors.is_empty());
        assert_eq!(d.triangles, vec![[0, 1, 2], [1, 3, 2]]);
    }

    #[test]
    fn stale_offsets_use_flags() {
        // From vanilla dlc2horker01.nif: no UV flag, but the stored nibbles still count a UV slot.
        // The stored tangent nibble is 6 (byte 24), which is wrong.
        let d = VertexDesc(0x0001_9000_0065_0406);
        let l = d.layout();
        assert_eq!((l.position, l.uv, l.normal, l.tangent, l.size), (Some(0), None, Some(16), Some(20), 24));
        assert_eq!(l.size, d.stride());
    }
}
