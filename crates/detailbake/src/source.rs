//! The full model prepared for baking: its lighting shapes and their triangles in a BVH.

use super::*;

pub(crate) struct SrcShape {
    pub(crate) part: MeshPart,
    pub(crate) diffuse: Option<String>,
    pub(crate) normal: Option<String>,
    pub(crate) rmaos: Option<String>,
    pub(crate) pbr: bool,
    pub(crate) vertex_colors: bool,
    pub(crate) uv_scale: Vec2,
    pub(crate) uv_offset: Vec2,
    /// Alpha cut-off (0..1) of an alpha-tested or blended shape: texels below it are holes the
    /// bake rays pass through (moss, roots and rock-skirt overlays fade out by alpha, and the
    /// colour under their transparent texels is filler).
    pub(crate) cutoff: Option<f32>,
}

/// NiAlphaProperty flags of a shape -> its alpha cut-off (test threshold, or 0.5 for blending).
pub(crate) fn cutoff_of(alpha: Option<(u16, u8)>) -> Option<f32> {
    let (flags, threshold) = alpha?;
    if flags & ALPHA_TEST != 0 {
        Some(threshold as f32 / 255.0)
    } else if flags & ALPHA_BLEND != 0 {
        Some(BLEND_CUTOFF)
    } else {
        None
    }
}

/// Whether a LOD model has parts the bake cannot carry over: alpha-tested or blended shapes
/// (skirts that fade into the terrain) and effect shaders. Merged into one opaque shape they
/// would turn into solid sheets.
pub fn has_cutout_parts(m: &LodMesh) -> bool {
    m.parts.iter().any(|p| matches!(p.shader, ShaderSource::Effect(_)) || cutoff_of(p.alpha).is_some())
}

/// A full model prepared for baking (its triangles in a BVH).
pub struct Source {
    pub(crate) shapes: Vec<SrcShape>,
    /// Per BVH triangle: shape and triangle index.
    pub(crate) tri_ref: Vec<(u32, u32)>,
    pub(crate) bvh: Bvh,
    /// The opaque shapes only (ambient occlusion rays ignore cut-out overlays).
    pub(crate) bvh_opaque: Bvh,
    /// Median texture repeats per world unit.
    pub(crate) uv_per_unit: f32,
    pub(crate) min: Vec3,
    pub(crate) max: Vec3,
}

impl Source {
    /// The lighting shapes of `full` with UVs and a diffuse texture; `None` without any.
    pub fn new(full: &LodMesh) -> Option<Source> {
        let mut shapes = Vec::new();
        for p in &full.parts {
            let ShaderSource::Lighting(l) = &p.shader else { continue };
            if p.triangles.is_empty() || p.uvs.len() != p.positions.len() {
                continue;
            }
            let diffuse = texture_path(&p.textures[0]);
            if diffuse.is_none() {
                continue;
            }
            shapes.push(SrcShape {
                pbr: diffuse.as_deref().is_some_and(|d| d.contains("\\pbr\\")),
                diffuse,
                normal: texture_path(&p.textures[1]),
                rmaos: texture_path(&p.textures[5]).filter(|t| t.ends_with("_rmaos.dds")),
                vertex_colors: l.flags2 & SLSF2_VERTEX_COLORS != 0 && p.colors.as_ref().is_some_and(|c| c.len() == p.positions.len()),
                uv_scale: Vec2::from(l.uv_scale),
                uv_offset: Vec2::from(l.uv_offset),
                cutoff: cutoff_of(p.alpha),
                part: p.clone(),
            });
        }
        if shapes.is_empty() {
            return None;
        }
        let mut tris = Vec::new();
        let mut tri_ref = Vec::new();
        let mut ratios = Vec::new();
        let (mut mn, mut mx) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
        for (si, s) in shapes.iter().enumerate() {
            let p = &s.part;
            for (k, t) in p.triangles.iter().enumerate() {
                let v = t.map(|i| Vec3::from(p.positions[i as usize]));
                for q in v {
                    mn = mn.min(q);
                    mx = mx.max(q);
                }
                let wa = (v[1] - v[0]).cross(v[2] - v[0]).length();
                let u = t.map(|i| Vec2::from(p.uvs[i as usize]) * s.uv_scale);
                let ua = (u[1] - u[0]).perp_dot(u[2] - u[0]).abs();
                if wa > 1e-3 && ua > 0.0 {
                    ratios.push((ua / wa).sqrt());
                }
                tris.push(v);
                tri_ref.push((si as u32, k as u32));
            }
        }
        ratios.sort_by(f32::total_cmp);
        let uv_per_unit = ratios.get(ratios.len() / 2).copied().unwrap_or(1.0 / 1024.0);
        let opaque: Vec<[Vec3; 3]> = tris.iter().zip(&tri_ref).filter(|(_, (si, _))| shapes[*si as usize].cutoff.is_none()).map(|(t, _)| *t).collect();
        Some(Source { shapes, tri_ref, bvh: Bvh::new(tris), bvh_opaque: Bvh::new(opaque), uv_per_unit, min: mn, max: mx })
    }

    /// Diffuse textures of the model's shapes (lower case, `textures\...`).
    pub fn diffuses(&self) -> Vec<String> {
        self.shapes.iter().filter_map(|s| s.diffuse.clone()).collect()
    }

    /// Whether most of the model's surface uses PBR textures (Community Shaders lights it
    /// with its PBR path, which also draws directional snow darker and without the vanilla snow
    /// sparkle).
    pub fn is_pbr(&self) -> bool {
        let pbr = self.tri_ref.iter().filter(|(si, _)| self.shapes[*si as usize].pbr).count();
        pbr * 2 > self.tri_ref.len()
    }

    pub fn triangles(&self) -> usize {
        self.tri_ref.len()
    }
}
