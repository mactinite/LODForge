//! A NIF flattened into renderable meshes: node transforms applied, textures and alpha test
//! resolved (TexGen's `LoadScene`).

use lodforge_nif::{Block, Nif, flags};

#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub uvs: Vec<[f32; 2]>,
    pub normals: Vec<[f32; 3]>,
    /// Per-vertex tangent frame as stored in the NIF (model space; empty when the shape has none).
    /// Skyrim's "tangent" runs along texture v and its "bitangent" along u.
    pub tangents: Vec<[f32; 3]>,
    pub bitangents: Vec<[f32; 3]>,
    /// RGBA 0..1 (white when the shape has none).
    pub colors: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    /// Diffuse and normal map paths (Data-relative, lower-case, `textures\...`).
    pub diffuse: String,
    pub normal: String,
    /// Glow / soft-light mask (texture set slot 2), when the shader uses one.
    pub glow: String,
    /// Texture-set slots 0..2 as stored in the NIF (original case, empty slots and repeats left out),
    /// for the `.txt` `Texture_k` list.
    pub texture_names: Vec<String>,
    /// NiAlphaProperty alpha-test threshold (0..255) when alpha testing is on.
    pub alpha_test: Option<u8>,
    pub double_sided: bool,
    /// The shape's BSLightingShaderProperty (material values for shading).
    pub shader: Option<lodforge_nif::LightingShader>,
    /// ENB complex grass texture: diffuse in the top half, normal map in the bottom half.
    pub complex: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Scene {
    pub meshes: Vec<Mesh>,
}

type M3 = [[f32; 3]; 3];

fn mul3(a: &M3, b: &M3) -> M3 {
    let mut m = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            m[i][j] = a[i][0] * b[0][j] + a[i][1] * b[1][j] + a[i][2] * b[2][j];
        }
    }
    m
}

fn apply3(m: &M3, v: [f32; 3]) -> [f32; 3] {
    [m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2], m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2], m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2]]
}

#[derive(Clone, Copy)]
struct Xf {
    rot: M3,
    trans: [f32; 3],
    scale: f32,
}

impl Xf {
    const ID: Xf = Xf { rot: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], trans: [0.0; 3], scale: 1.0 };

    /// parent ∘ child (NIF: v_parent = R * (s * v) + t).
    fn then(&self, child: &lodforge_nif::Transform) -> Xf {
        let t = apply3(&self.rot, child.translation);
        Xf {
            rot: mul3(&self.rot, &child.rotation),
            trans: [self.trans[0] + t[0] * self.scale, self.trans[1] + t[1] * self.scale, self.trans[2] + t[2] * self.scale],
            scale: self.scale * child.scale,
        }
    }

    fn point(&self, v: [f32; 3]) -> [f32; 3] {
        let r = apply3(&self.rot, v);
        [r[0] * self.scale + self.trans[0], r[1] * self.scale + self.trans[1], r[2] * self.scale + self.trans[2]]
    }
}

fn tex_path(t: &str) -> String {
    lodforge_nif::texture_path(t)
}

/// A texture-set entry as TexGen names it in the `.txt`: original case, from the `textures\`
/// folder on (a leading `SkyrimHD\build\PC\data\` and the like is dropped).
fn tex_name(t: &str) -> Option<String> {
    let t = t.replace('/', "\\");
    let t = t.trim_start_matches('\\');
    if t.is_empty() {
        return None;
    }
    // ASCII lower-casing keeps byte offsets, so the offset applies to the original spelling.
    Some(match lodforge_nif::data_folder_start(&t.to_ascii_lowercase(), "textures") {
        Some(p) => t[p..].to_string(),
        None => format!("textures\\{t}"),
    })
}

impl Scene {
    /// The drawn shapes of a NIF: every child of switch nodes; skinned shapes (whose vertices
    /// live in the skin partition) are left out.
    pub fn from_nif(nif: &Nif) -> Scene {
        let mut s = Scene::default();
        if matches!(nif.blocks.first(), Some(Block::Node(_))) {
            s.walk(nif, 0, Xf::ID, &mut Vec::new());
        }
        s
    }

    /// `path`: the nodes from the root down to this block. A node already on it is a cycle of
    /// child references (a damaged file), which would recurse without end.
    fn walk(&mut self, nif: &Nif, idx: usize, parent: Xf, path: &mut Vec<usize>) {
        if path.len() > lodforge_nif::MAX_NODE_DEPTH || path.contains(&idx) {
            return;
        }
        match nif.blocks.get(idx) {
            Some(Block::Node(n)) => {
                if n.av.flags & flags::AV_HIDDEN != 0 {
                    return;
                }
                let x = if idx == 0 { parent } else { parent.then(&n.av.transform) };
                path.push(idx);
                for c in n.children.iter().flatten() {
                    self.walk(nif, *c as usize, x, path);
                }
                path.pop();
            }
            Some(Block::TriShape(t)) => {
                if t.av.flags & flags::AV_HIDDEN != 0 {
                    return;
                }
                if t.positions.is_empty() || t.uvs.is_empty() {
                    return;
                }
                if t.av.net.name.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains("editormarker")) {
                    return;
                }
                let x = parent.then(&t.av.transform);
                let mut m = Mesh {
                    positions: t.positions.iter().map(|p| x.point(*p)).collect(),
                    uvs: t.uvs.clone(),
                    normals: if t.normals.len() == t.positions.len() { t.normals.iter().map(|n| apply3(&x.rot, *n)).collect() } else { vec![[0.0, 0.0, 1.0]; t.positions.len()] },
                    tangents: if t.tangents.len() == t.positions.len() { t.tangents.iter().map(|v| apply3(&x.rot, *v)).collect() } else { Vec::new() },
                    bitangents: if t.bitangents.len() == t.positions.len() { t.bitangents.iter().map(|v| apply3(&x.rot, *v)).collect() } else { Vec::new() },
                    colors: Vec::new(),
                    indices: t.triangles.iter().flat_map(|tr| tr.map(u32::from)).collect(),
                    ..Default::default()
                };
                let mut use_vc = false;
                match nif.get(t.shader_property) {
                    Some(Block::LightingShader(l)) => {
                        use_vc = l.flags2 & flags::SLSF2_VERTEX_COLORS != 0;
                        m.shader = Some(l.clone());
                        m.double_sided = l.flags2 & flags::SLSF2_DOUBLE_SIDED != 0;
                        if let Some(Block::TextureSet(ts)) = nif.get(l.texture_set) {
                            m.diffuse = ts.first().map(|v| tex_path(v)).unwrap_or_default();
                            m.normal = ts.get(1).map(|v| tex_path(v)).unwrap_or_default();
                            m.glow = ts.get(2).map(|v| tex_path(v)).unwrap_or_default();
                            // Slots TexGen loads: diffuse, normal, glow, back light.
                            for v in [0, 1, 2, 7].iter().filter_map(|&k| ts.get(k)) {
                                let Some(name) = tex_name(v) else { continue };
                                if !m.texture_names.iter().any(|t| t.eq_ignore_ascii_case(&name)) {
                                    m.texture_names.push(name);
                                }
                            }
                        }
                        if l.uv_scale != [1.0, 1.0] || l.uv_offset != [0.0, 0.0] {
                            for uv in &mut m.uvs {
                                uv[0] = uv[0] * l.uv_scale[0] + l.uv_offset[0];
                                uv[1] = uv[1] * l.uv_scale[1] + l.uv_offset[1];
                            }
                        }
                    }
                    Some(Block::EffectShader(_)) => return,
                    _ => {}
                }
                if let Some(Block::Alpha { flags: alpha_flags, threshold, .. }) = nif.get(t.alpha_property)
                    && alpha_flags & flags::ALPHA_TEST != 0
                {
                    m.alpha_test = Some(*threshold);
                }
                let n = m.positions.len();
                m.colors = if use_vc && t.legacy && t.colors_f32.len() == n {
                    t.colors_f32.clone()
                } else if use_vc && t.colors.len() == n {
                    t.colors.iter().map(|c| c.map(|b| f32::from(b) / 255.0)).collect()
                } else {
                    vec![[1.0; 4]; n]
                };
                // TexGen ignores vertex alpha even with the Vertex_Alpha flag: trees keep wind weights
                // there (0 on whole trunks), and the golden billboards are drawn without it.
                for c in &mut m.colors {
                    c[3] = 1.0;
                }
                if !m.diffuse.is_empty() && !m.indices.is_empty() {
                    self.meshes.push(m);
                }
            }
            _ => {}
        }
    }

    /// (min, max) of all vertices.
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut it = self.meshes.iter().flat_map(|m| m.positions.iter());
        let first = *it.next()?;
        Some(it.fold((first, first), |(mut lo, mut hi), p| {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
            (lo, hi)
        }))
    }
}

#[cfg(test)]
mod path_tests {
    use super::{tex_name, tex_path};

    #[test]
    fn texture_folder_is_a_whole_folder() {
        assert_eq!(tex_path("Data/Textures/A.dds"), r"textures\a.dds");
        assert_eq!(tex_path(r"XJKCoWTextures\Arch.dds"), r"textures\xjkcowtextures\arch.dds");
        assert_eq!(tex_name(r"SkyrimHD\build\PC\data\Textures\Arch.dds").as_deref(), Some(r"Textures\Arch.dds"));
        assert_eq!(tex_name(r"XJKCoWTextures\Arch.dds").as_deref(), Some(r"textures\XJKCoWTextures\Arch.dds"));
    }
}

#[cfg(test)]
mod walk_tests {
    use super::Scene;
    use lodforge_nif::{Block, Nif, Node};

    /// Child references that form a cycle (a damaged file) end the walk instead of the stack.
    #[test]
    fn cyclic_children_do_not_recurse_forever() {
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node { children: vec![Some(1)], ..Default::default() }));
        nif.add_block(Block::Node(Node { children: vec![Some(0), Some(1), Some(99)], ..Default::default() }));
        assert!(Scene::from_nif(&nif).meshes.is_empty());
    }
}
