//! Step 1, collect: the visible shapes of the source model, merged by material.

use super::*;

/// One merged material: source shader blocks plus geometry in model space.
#[derive(Default)]
pub(crate) struct Mesh {
    pub(crate) shader: Option<LightingShader>,
    pub(crate) textures: Vec<String>,
    pub(crate) alpha: Option<(u16, u8)>,
    pub(crate) positions: Vec<[f32; 3]>,
    pub(crate) normals: Vec<[f32; 3]>,
    pub(crate) tangents: Vec<[f32; 3]>,
    pub(crate) bitangents: Vec<[f32; 3]>,
    pub(crate) uvs: Vec<[f32; 2]>,
    pub(crate) colors: Vec<[u8; 4]>,
    pub(crate) triangles: Vec<[u32; 3]>,
    pub(crate) has: [bool; 5],
    /// A glow shader or glow map (lit windows): see `LevelParams::keep_glow`.
    pub(crate) glow: bool,
    /// Name of the first source shape merged into this mesh.
    pub(crate) source_name: Option<String>,
}

pub(crate) fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if l > 1e-12 { [v[0] / l, v[1] / l, v[2] / l] } else { v }
}

use lodforge_nif::flags::{ALPHA_BLEND, ALPHA_TEST, AV_HIDDEN, SLSF1_DECAL, SLSF1_DYNAMIC_DECAL, SLSF1_FIRE_REFRACTION, SLSF1_REFRACTION, SLSF2_GLOW_MAP};

/// BSLightingShaderProperty shader type of glow shaders.
pub(crate) const SHADER_TYPE_GLOW: u32 = 2;

/// The shapes of the model, each with the node transforms above it applied, merged by material
/// into `meshes`. The node walk is [`lodforge_nif::scene::WalkPolicy::LOD_MODEL`]: from the
/// footer's first root (a node, or a lone shape), hidden and marker nodes skipped, the first
/// child of a switch node only. The root's own transform is left out (a root node's and a root
/// shape's alike): it is the reference's in the engine, not the file's. `pose` replaces the
/// transforms of the nodes and shapes it names.
pub(crate) fn collect(nif: &Nif, pose: Option<&Pose>, meshes: &mut Vec<Mesh>, keys: &mut HashMap<String, usize>, st: &mut Stats) {
    lodforge_nif::scene::walk(
        nif,
        &lodforge_nif::scene::WalkPolicy::LOD_MODEL,
        Xf::IDENTITY,
        &mut |_, node, parent, is_root| if is_root { *parent } else { Xf::of(&posed(&node.av.transform, node.av.net.name.as_deref(), pose)).then(parent) },
        &mut |_, s, parent, is_root| {
            st.source_shapes += 1;
            st.source_triangles += s.triangles.len();
            if !add_shape(nif, s, parent, !is_root, pose, meshes, keys) {
                st.skipped_shapes += 1;
            }
        },
    );
}

pub(crate) fn add_shape(nif: &Nif, s: &TriShape, parent: &Xf, own: bool, pose: Option<&Pose>, meshes: &mut Vec<Mesh>, keys: &mut HashMap<String, usize>) -> bool {
    if s.skin.is_some() || s.av.flags & AV_HIDDEN != 0 || s.triangles.is_empty() || s.positions.is_empty() || lodforge_nif::scene::is_marker_name(s.av.net.name.as_deref()) {
        return false;
    }
    let Some(Block::LightingShader(sh)) = s.shader_property.and_then(|r| nif.blocks.get(r as usize)) else { return false };
    // Refraction shapes are invisible distortion in the full model; kept, they drew as solid
    // surfaces with their distortion normal map on the diffuse atlas page (skyrim-cs-base
    // 2026-12-01: forges, campfires, beehives, the Eye of Magnus barrier).
    if sh.flags1 & (SLSF1_DECAL | SLSF1_DYNAMIC_DECAL | SLSF1_REFRACTION | SLSF1_FIRE_REFRACTION) != 0 {
        return false;
    }
    let alpha = match s.alpha_property.and_then(|r| nif.blocks.get(r as usize)) {
        Some(Block::Alpha { flags, threshold, .. }) => {
            let blend = flags & ALPHA_BLEND != 0;
            let test = flags & ALPHA_TEST != 0;
            if blend && !test {
                return false;
            }
            Some((*flags, *threshold))
        }
        _ => None,
    };
    let textures: Vec<String> = sh
        .texture_set
        .and_then(|r| match nif.blocks.get(r as usize) {
            Some(Block::TextureSet(t)) => Some(t.clone()),
            _ => None,
        })
        .unwrap_or_default();
    let mut shader = sh.clone();
    shader.net = ObjectNet { name: shader.net.name.clone(), ..Default::default() };
    shader.texture_set = None;
    let n = s.positions.len();
    let has = [true, s.uvs.len() == n, s.normals.len() == n, s.tangents.len() == n, s.colors.len() == n];
    let glow = sh.shader_type == SHADER_TYPE_GLOW || sh.flags2 & SLSF2_GLOW_MAP != 0;
    let key = format!("{shader:?}|{textures:?}|{alpha:?}|{has:?}");
    let mi = *keys.entry(key).or_insert_with(|| {
        meshes.push(Mesh { shader: Some(shader), textures, alpha, has, glow, source_name: s.av.net.name.clone(), ..Default::default() });
        meshes.len() - 1
    });
    let m = &mut meshes[mi];
    let xf = if own { Xf::of(&posed(&s.av.transform, s.av.net.name.as_deref(), pose)).then(parent) } else { *parent };
    let base = m.positions.len() as u32;
    // A position that is not finite (damaged data, or a transform that is not) cannot be
    // placed: its triangles are left out below, and the vertex itself is parked at the origin
    // so no later step meets a NaN.
    let placed: Vec<[f32; 3]> = s.positions.iter().map(|&p| xf.point(p)).collect();
    let finite: Vec<bool> = placed.iter().map(|p| p.iter().all(|c| c.is_finite())).collect();
    m.positions.extend(placed.iter().zip(&finite).map(|(&p, &ok)| if ok { p } else { [0.0; 3] }));
    let rot = |v: [f32; 3]| normalize(xf.rot(v));
    if has[2] {
        m.normals.extend(s.normals.iter().map(|&v| rot(v)));
    }
    if has[3] {
        m.tangents.extend(s.tangents.iter().map(|&v| rot(v)));
        if s.bitangents.len() == n {
            m.bitangents.extend(s.bitangents.iter().map(|&v| rot(v)));
        } else {
            m.bitangents.extend(std::iter::repeat_n([0.0; 3], n));
        }
    }
    if has[1] {
        // Broken UVs in the source (USSEP's burntrubblenodirt05.nif stores infinite ones and
        // 56,352) would reach the LOD model, poison the simplifier's UV error and hang anything
        // that cuts along UV repeat lines.
        let mut uvs = s.uvs.clone();
        repair_uvs(&mut uvs, &s.triangles);
        m.uvs.extend_from_slice(&uvs);
    }
    if has[4] {
        m.colors.extend_from_slice(&s.colors);
    }
    m.triangles.extend(
        s.triangles
            .iter()
            .filter(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2] && t.iter().all(|&i| (i as usize) < n && finite[i as usize]))
            .map(|t| [base + u32::from(t[0]), base + u32::from(t[1]), base + u32::from(t[2])]),
    );
    true
}

/// UVs beyond this many texture repeats are broken data, not tiling.
pub const MAX_SANE_UV: f32 = 1024.0;

/// Replaces non-finite UVs and UVs beyond [`MAX_SANE_UV`] by the mean of the valid UVs of the
/// vertices sharing a triangle with them (0, 0 when there are none). Returns how many it replaced.
pub fn repair_uvs(uvs: &mut [[f32; 2]], triangles: &[[u16; 3]]) -> usize {
    let bad = |uv: &[f32; 2]| !(uv[0].is_finite() && uv[1].is_finite()) || uv[0].abs() > MAX_SANE_UV || uv[1].abs() > MAX_SANE_UV;
    let broken: Vec<usize> = (0..uvs.len()).filter(|&i| bad(&uvs[i])).collect();
    if broken.is_empty() {
        return 0;
    }
    // One pass over the triangles: each adds its valid corners to the sums of its broken ones.
    let mut slot = vec![usize::MAX; uvs.len()];
    for (k, &i) in broken.iter().enumerate() {
        slot[i] = k;
    }
    let mut sums = vec![([0.0f32; 2], 0u32); broken.len()];
    for t in triangles {
        for (c, &b) in t.iter().enumerate() {
            let i = usize::from(b);
            // A broken corner, once per triangle.
            let Some(&k) = slot.get(i).filter(|&&k| k != usize::MAX) else { continue };
            if t[..c].contains(&b) {
                continue;
            }
            for &v in t {
                let uv = uvs.get(usize::from(v)).copied().unwrap_or([f32::NAN; 2]);
                if usize::from(v) != i && !bad(&uv) {
                    sums[k].0 = [sums[k].0[0] + uv[0], sums[k].0[1] + uv[1]];
                    sums[k].1 += 1;
                }
            }
        }
    }
    let fixed: Vec<[f32; 2]> = sums.iter().map(|&(sum, n)| if n > 0 { [sum[0] / n as f32, sum[1] / n as f32] } else { [0.0; 2] }).collect();
    for (&i, uv) in broken.iter().zip(fixed) {
        uvs[i] = uv;
    }
    broken.len()
}
