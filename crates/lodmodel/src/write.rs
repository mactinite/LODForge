//! Step 4, write: one BSTriShape per material (more past the 16-bit limits) under a BSFadeNode.

use super::*;

pub(crate) fn bounds(points: &[[f32; 3]]) -> ([f32; 3], f32) {
    if points.is_empty() {
        return ([0.0; 3], 0.0);
    }
    let mut lo = [f32::MAX; 3];
    let mut hi = [f32::MIN; 3];
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let c = [(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0, (lo[2] + hi[2]) / 2.0];
    let r = points.iter().map(|p| ((p[0] - c[0]).powi(2) + (p[1] - c[1]).powi(2) + (p[2] - c[2]).powi(2)).sqrt()).fold(0.0f32, f32::max);
    (c, r)
}

/// Most vertices and most triangles one BSTriShape holds (both are stored as u16).
pub(crate) const SHAPE_LIMIT: usize = u16::MAX as usize;

/// Cuts a triangle list (`idx`, three mesh vertex indices each) into shapes of at most `limit`
/// vertices and `limit` triangles: per shape the mesh vertices it uses, in first-use order, and
/// its triangles over them. One shape, in the list's own order, when everything fits.
pub(crate) fn split_shapes(idx: &[u32], limit: usize) -> Vec<(Vec<usize>, Vec<[u16; 3]>)> {
    let mut out = Vec::new();
    let mut remap: HashMap<u32, u16> = HashMap::new();
    let mut order: Vec<usize> = Vec::new();
    let mut tris: Vec<[u16; 3]> = Vec::new();
    for t in idx.chunks_exact(3) {
        // A triangle adds at most three vertices.
        if !tris.is_empty() && (order.len() + 3 > limit || tris.len() >= limit) {
            out.push((std::mem::take(&mut order), std::mem::take(&mut tris)));
            remap.clear();
        }
        let mut tri = [0u16; 3];
        for (k, &v) in t.iter().enumerate() {
            let next = order.len() as u16;
            tri[k] = *remap.entry(v).or_insert_with(|| {
                order.push(v as usize);
                next
            });
        }
        tris.push(tri);
    }
    if !tris.is_empty() {
        out.push((order, tris));
    }
    out
}

pub(crate) fn generate_impl(nif: &Nif, p: &LevelParams, name: &str, keep_names: bool, pose: Option<&Pose>) -> Result<(Nif, Stats), Skip> {
    let mut st = Stats::default();
    let mut meshes = Vec::new();
    let mut keys = HashMap::new();
    collect(nif, pose, &mut meshes, &mut keys, &mut st);
    meshes.retain(|m| !m.triangles.is_empty());
    if meshes.is_empty() {
        return Err(Skip::NoGeometry);
    }
    let (per, moved, sim) = simplify(&meshes, p);
    if std::env::var_os("LODFORGE_LODMODEL_DEBUG").is_some() {
        eprintln!("meshes {} tris {:?} -> {:?} err {} (limit {}) fill {:.2} loss {:.2}", meshes.len(), meshes.iter().map(|m| m.triangles.len()).collect::<Vec<_>>(), per.iter().map(|v| v.len() / 3).collect::<Vec<_>>(), sim.error, sim.error_limit, sim.fill, sim.loss);
    }
    st.error = sim.error;
    st.error_limit = sim.error_limit;
    st.fill = sim.fill;
    st.loss = sim.loss;
    st.shade = sim.shade;

    let mut out = Nif::new();
    out.header.block_types = vec!["BSFadeNode".into()];
    out.header.block_type_index = vec![0];
    out.add_block(Block::Node(Node { av: AvObject { net: ObjectNet::named(name), ..Default::default() }, ..Default::default() }));
    let mut children = Vec::new();
    for ((m, idx), moved) in meshes.iter().zip(per).zip(&moved) {
        if idx.is_empty() {
            continue;
        }
        // Compact the vertices this mesh still uses. A BSTriShape indexes its vertices and counts
        // its triangles in 16 bits, so a mesh beyond either limit goes on in a further shape
        // with the same material.
        for (order, tris) in split_shapes(&idx, SHAPE_LIMIT) {
            let pick3 = |src: &Vec<[f32; 3]>| -> Vec<[f32; 3]> { order.iter().map(|&i| src[i]).collect() };
            let positions = pick3(moved);
            let (center, radius) = bounds(&positions);
            let ts = out.add_block(Block::TextureSet(m.textures.clone()));
            let mut sh = m.shader.clone().unwrap_or_default();
            sh.texture_set = Some(ts);
            let si = out.add_block(Block::LightingShader(sh));
            let ai = m.alpha.map(|(flags, threshold)| out.add_block(Block::Alpha { net: ObjectNet::default(), flags, threshold }));
            let shape_name = if keep_names { m.source_name.clone().unwrap_or_else(|| name.to_string()) } else { name.to_string() };
            let shape = TriShape {
                av: AvObject { net: ObjectNet::named(&shape_name), ..Default::default() },
                bound_center: center,
                bound_radius: radius,
                shader_property: Some(si),
                alpha_property: ai,
                vertex_desc: VertexDesc::with_attributes(true, m.has[1], m.has[2], m.has[3], m.has[4]).0,
                uvs: if m.has[1] { order.iter().map(|&i| m.uvs[i]).collect() } else { Vec::new() },
                normals: if m.has[2] { pick3(&m.normals) } else { Vec::new() },
                tangents: if m.has[3] { pick3(&m.tangents) } else { Vec::new() },
                bitangents: if m.has[3] { pick3(&m.bitangents) } else { Vec::new() },
                colors: if m.has[4] { order.iter().map(|&i| m.colors[i]).collect() } else { Vec::new() },
                positions,
                triangles: tris,
                ..Default::default()
            };
            st.triangles += shape.triangles.len();
            st.shapes += 1;
            children.push(Some(out.add_block(Block::TriShape(shape))));
        }
    }
    if children.is_empty() {
        return Err(Skip::NoGeometry);
    }
    if let Block::Node(r) = &mut out.blocks[0] {
        r.children = children;
    }
    Ok((out, st))
}
