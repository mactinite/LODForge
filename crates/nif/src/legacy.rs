//! Skyrim LE (BS version 83) geometry: NiTriShape / NiTriStrips and their data blocks.

use crate::parse::{av_object, to_ref};
use crate::reader::Reader;
use crate::types::*;
use crate::{Error, Ref, Result};

/// NiGeometryData + NiTriShapeData / NiTriStripsData (Skyrim LE).
#[derive(Debug, Default)]
pub(crate) struct LeGeometryData {
    pub(crate) vertices: Vec<[f32; 3]>,
    pub(crate) normals: Vec<[f32; 3]>,
    pub(crate) tangents: Vec<[f32; 3]>,
    pub(crate) bitangents: Vec<[f32; 3]>,
    pub(crate) center: [f32; 3],
    pub(crate) radius: f32,
    pub(crate) colors: Vec<[f32; 4]>,
    pub(crate) uvs: Vec<[f32; 2]>,
    pub(crate) triangles: Vec<[u16; 3]>,
}

/// NiTriShape / NiTriStrips (NiGeometry, Skyrim LE): NiAVObject, data ref, skin ref, material
/// data (count, names, extra data, active material, dirty flag), shader and alpha property refs.
pub(crate) fn le_tri_shape(r: &mut Reader<'_>, h: &Header) -> Result<(TriShape, Ref)> {
    let mut s = TriShape { av: av_object(r, h)?, legacy: true, ..Default::default() };
    let data = to_ref(r.i32()?);
    s.skin = to_ref(r.i32()?);
    let n = r.u32()? as usize;
    if n > r.rest().len() / 8 {
        return Err(Error::Truncated { offset: r.pos(), what: "material count" });
    }
    r.skip(n * 8)?;
    let _active_material = r.i32()?;
    let _dirty = r.u8()?;
    s.shader_property = to_ref(r.i32()?);
    s.alpha_property = to_ref(r.i32()?);
    Ok((s, data))
}

fn le_vec3s(r: &mut Reader<'_>, n: usize, what: &'static str) -> Result<Vec<[f32; 3]>> {
    if n * 12 > r.rest().len() {
        return Err(Error::Truncated { offset: r.pos(), what });
    }
    (0..n).map(|_| r.vec3()).collect()
}

/// NiGeometryData + NiTriShapeData / NiTriStripsData per nif.xml; strips are unrolled into
/// triangles (alternating winding, degenerate triangles skipped).
pub(crate) fn le_geometry_data(r: &mut Reader<'_>, strips: bool) -> Result<LeGeometryData> {
    let mut d = LeGeometryData::default();
    let _group_id = r.i32()?;
    let n = r.u16()? as usize;
    let _keep = r.u8()?;
    let _compress = r.u8()?;
    if r.u8()? != 0 {
        d.vertices = le_vec3s(r, n, "vertices")?;
    }
    let uv_sets = r.u8()?;
    let extra_vector_flags = r.u8()?;
    let _material_crc = r.u32()?;
    if r.u8()? != 0 {
        d.normals = le_vec3s(r, n, "normals")?;
        if extra_vector_flags & 0x10 != 0 {
            d.tangents = le_vec3s(r, n, "tangents")?;
            d.bitangents = le_vec3s(r, n, "bitangents")?;
        }
    }
    d.center = r.vec3()?;
    d.radius = r.f32()?;
    if r.u8()? != 0 {
        if n * 16 > r.rest().len() {
            return Err(Error::Truncated { offset: r.pos(), what: "vertex colours" });
        }
        d.colors = (0..n).map(|_| Ok([r.f32()?, r.f32()?, r.f32()?, r.f32()?])).collect::<Result<_>>()?;
    }
    if uv_sets & 1 == 1 {
        if n * 8 > r.rest().len() {
            return Err(Error::Truncated { offset: r.pos(), what: "uvs" });
        }
        d.uvs = (0..n).map(|_| Ok([r.f32()?, r.f32()?])).collect::<Result<_>>()?;
    }
    let _consistency = r.u16()?;
    let _additional = r.i32()?;
    let num_tris = r.u16()? as usize;
    if strips {
        let num_strips = r.u16()? as usize;
        let lengths = (0..num_strips).map(|_| r.u16().map(usize::from)).collect::<Result<Vec<_>>>()?;
        if r.u8()? != 0 {
            for len in lengths {
                let p = (0..len).map(|_| r.u16()).collect::<Result<Vec<_>>>()?;
                if p.len() < 2 {
                    continue;
                }
                let (mut a, mut b) = (p[0], p[1]);
                let mut flip = false;
                for &c in &p[2..] {
                    let o = a;
                    a = b;
                    b = c;
                    if o != a && a != b && b != o {
                        d.triangles.push(if flip { [o, b, a] } else { [o, a, b] });
                    }
                    flip = !flip;
                }
            }
        }
    } else {
        let _num_points = r.u32()?;
        if r.u8()? != 0 {
            if num_tris * 6 > r.rest().len() {
                return Err(Error::Truncated { offset: r.pos(), what: "triangles" });
            }
            d.triangles = (0..num_tris).map(|_| Ok([r.u16()?, r.u16()?, r.u16()?])).collect::<Result<_>>()?;
        }
        let groups = r.u16()? as usize;
        for _ in 0..groups {
            let m = r.u16()? as usize;
            r.skip(m * 2)?;
        }
    }
    if d.triangles.iter().flatten().any(|&i| i as usize >= n) {
        return Err(Error::Truncated { offset: r.pos(), what: "triangle index out of range" });
    }
    Ok(d)
}

