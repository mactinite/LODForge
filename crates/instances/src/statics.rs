//! `<World>[.<SEASON>].statics.bin` (docs/runtime/instance-formats.md section 6).

use std::collections::BTreeMap;

use half::f16;

use crate::container::{tags, Buf, Chunk, Common, Container, Cur, Kind, PluginLookup, RawSection, WriteOptions, fits_str, fits_u16, write};
use crate::hash::{angle_rad, angle_u16, position_hash, ref_hash};
use crate::{Error, Result};

pub const EXT: &str = "statics.bin";

pub const MESH_TREE: u32 = 1;
pub const MESH_PASSTHRU: u32 = 2;
pub const MESH_VERTEX_ALPHA: u32 = 4;

/// One `MESH` entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mesh {
    pub bounds: [f32; 6],
    pub flags: u32,
    pub triangles: u32,
    pub model: String,
    /// `MTEX`: per part of the model, the (diffuse, normal) this entry draws it with (AltTextures
    /// variants); empty = the model's own textures.
    pub textures: Vec<(String, String)>,
    /// `MCLS`: per part, the LOD material class (`meshpack::CLASS_*`); empty = all plain.
    pub classes: Vec<u8>,
    /// `MSNO`: the directional (snow) material of the entry's base records, as the engine gives
    /// their full models; `None` for none (or not known).
    pub snow: Option<Snow>,
}

/// A base record's single-pass directional material as the engine applies it to the full model
/// (`BSLightingShaderProperty::projectedUVParams` / `projectedUVColor`, SkyrimSE 1.7.104
/// `FUN_140277E20`): `params` = (falloff scale, falloff bias, 1 / noise UV scale,
/// cos(max angle)), `color` the single-pass colour, `flags` bit 0 the MATO snow flag.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Snow {
    pub params: [f32; 4],
    pub color: [f32; 3],
    pub flags: u32,
}

impl Snow {
    /// Exact identity (bit patterns), for keys.
    pub fn key(&self) -> String {
        let b = |v: f32| format!("{:08x}", v.to_bits());
        format!("{}{}{}{}{}{}{}{:x}", b(self.params[0]), b(self.params[1]), b(self.params[2]), b(self.params[3]), b(self.color[0]), b(self.color[1]), b(self.color[2]), self.flags)
    }

    pub fn write(&self, b: &mut Buf) {
        for v in self.params.iter().chain(&self.color) {
            b.f32(*v);
        }
        b.u32(self.flags);
    }

    pub fn read(r: &mut Cur<'_>) -> Result<Snow> {
        Ok(Snow { params: [r.f32()?, r.f32()?, r.f32()?, r.f32()?], color: [r.f32()?, r.f32()?, r.f32()?], flags: r.u32()? })
    }
}

/// `MESH.flags`: the entry's instances are large references (hidden while their 3D is loaded).
pub const MESH_LARGE_REF: u32 = 8;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StaticRecord {
    pub pos: [f32; 3],
    pub angles: [u16; 3],
    pub scale: f16,
    pub mesh: u16,
    pub plugin: u16,
    pub form: u32,
    pub hash: u32,
}

impl StaticRecord {
    pub fn angles_rad(&self) -> [f32; 3] {
        self.angles.map(angle_rad)
    }

    fn write(&self, b: &mut Buf) {
        for v in self.pos {
            b.f32(v);
        }
        for a in self.angles {
            b.u16(a);
        }
        b.u16(self.scale.to_bits());
        b.u16(self.mesh);
        b.u16(self.plugin);
        b.u32(self.form);
        b.u32(self.hash);
    }

    fn read(r: &mut Cur<'_>) -> Result<StaticRecord> {
        Ok(StaticRecord { pos: [r.f32()?, r.f32()?, r.f32()?], angles: [r.u16()?, r.u16()?, r.u16()?], scale: f16::from_bits(r.u16()?), mesh: r.u16()?, plugin: r.u16()?, form: r.u32()?, hash: r.u32()? })
    }
}

/// Plugin index of a synthetic reference.
pub const NO_PLUGIN: u16 = 0xFFFF;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StaticsFile {
    pub common: Common,
    pub meshes: Vec<Mesh>,
    /// `SMPK`: per `MESH` entry, its mesh index in `StaticMeshes.bin` (`meshpack::NO_MESH` for
    /// none); empty: no chunk.
    pub pack_meshes: Vec<u32>,
    /// Keyed by (level, block x, block y).
    pub blocks: BTreeMap<(u8, i16, i16), Vec<StaticRecord>>,
    /// `NEAR`: big references that are not large references; the runtime draws their full model
    /// between the loaded grid and the large-reference grid (full-model near tier).
    pub near: Vec<NearRef>,
    mesh_index: std::collections::HashMap<String, u16>,
    plugin_lookup: PluginLookup,
}

/// One near-tier reference: the reference (as its records name it), its full model (Data-relative,
/// `meshes\...`), its world bounding radius and its base's directional material as the engine gives
/// the full model (not its MESH entry's, which the detail bake adjusts for LOD).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NearRef {
    pub plugin: u16,
    pub form: u32,
    pub model: String,
    pub radius: f32,
    pub snow: Option<Snow>,
    /// Its base's alternate textures (MODS), as the engine gives its 3D (SoS winter bases swap in
    /// snow textures so).
    pub alt: Vec<NearAlt>,
    /// Community Shaders' PBR settings for that material (`Data\PBRMaterialObjects\<MATO
    /// EditorID>.json`), which CS gives a real reference's PBR shapes in its Clone3D hook.
    pub snow_pbr: Option<SnowPbr>,
}

/// Community Shaders' `PBRMaterialObjectData` (its JSON defaults for missing fields): the
/// projected material's base colour scale, roughness, specular level and glint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnowPbr {
    pub base_color_scale: [f32; 3],
    pub roughness: f32,
    pub specular_level: f32,
    pub glint_enabled: bool,
    /// Screen space scale, log microfacet density, microfacet roughness, density randomization.
    pub glint: [f32; 4],
}

impl Default for SnowPbr {
    fn default() -> SnowPbr {
        SnowPbr { base_color_scale: [1.0; 3], roughness: 1.0, specular_level: 1.0, glint_enabled: false, glint: [1.5, 40.0, 0.015, 2.0] }
    }
}

/// One alternate texture of a near-tier reference's base: the full model's shape (3D name and
/// index) and the TXST record (PLUG index, local form id) it takes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NearAlt {
    pub shape: String,
    pub index: i32,
    pub plugin: u16,
    pub form: u32,
}

impl StaticsFile {
    pub fn new(common: Common) -> StaticsFile {
        StaticsFile { common, ..Default::default() }
    }

    /// The `MESH` index of `model`, added with `make` when new.
    pub fn mesh(&mut self, model: &str, make: impl FnOnce() -> Mesh) -> u16 {
        let key = model.to_ascii_lowercase();
        self.mesh_variant(&key.clone(), || Mesh { model: key, ..make() })
    }

    /// The `MESH` index of a variant (`key` names model, textures and flags), added with `make`
    /// (which sets `model`) when new. The keys are the caller's and are not stored in the file:
    /// a file read with [`StaticsFile::from_bytes`] knows none, so every call on it adds an entry.
    /// More than 65,535 entries do not fit the `u16`: [`StaticsFile::to_bytes`] refuses such a file.
    pub fn mesh_variant(&mut self, key: &str, make: impl FnOnce() -> Mesh) -> u16 {
        if let Some(&i) = self.mesh_index.get(key) {
            return i;
        }
        self.meshes.push(make());
        let i = (self.meshes.len() - 1) as u16;
        self.mesh_index.insert(key.to_string(), i);
        i
    }

    /// Adds an instance. `angles` in radians as the plugin stores them; `plugin` `None` for a
    /// synthetic reference.
    #[allow(clippy::too_many_arguments)]
    pub fn add(&mut self, level: u8, block: (i16, i16), pos: [f32; 3], angles: [f32; 3], scale: f32, mesh: u16, plugin: Option<&str>, form: u32) {
        let (p, hash) = match plugin {
            Some(name) => (self.plugin_lookup.index(&mut self.common, name), ref_hash(name, form)),
            None => (NO_PLUGIN, position_hash(pos)),
        };
        let rec = StaticRecord { pos, angles: angles.map(angle_u16), scale: f16::from_f32(scale), mesh, plugin: p, form, hash };
        self.blocks.entry((level, block.0, block.1)).or_default().push(rec);
    }

    /// Adds a near-tier reference (plugin names as in `add`).
    /// `alt`: (shape, index, TXST plugin, TXST local form id).
    pub fn add_near(&mut self, plugin: &str, form: u32, model: &str, radius: f32, snow: Option<Snow>, alt: &[(&str, i32, &str, u32)]) -> &mut NearRef {
        let plugin = self.plugin_lookup.index(&mut self.common, plugin);
        let alt = alt.iter().map(|&(shape, index, p, f)| NearAlt { shape: shape.to_string(), index, plugin: self.plugin_lookup.index(&mut self.common, p), form: f }).collect();
        self.near.push(NearRef { plugin, form, model: model.to_ascii_lowercase(), radius, snow, alt, snow_pbr: None });
        self.near.last_mut().unwrap()
    }

    pub fn records(&self) -> usize {
        self.blocks.values().map(Vec::len).sum()
    }

    fn mesh_chunk(&self) -> Chunk {
        let mut b = Buf::default();
        b.u32(self.meshes.len() as u32);
        for m in &self.meshes {
            for v in m.bounds {
                b.f32(v);
            }
            b.u32(m.flags);
            b.u32(m.triangles);
            b.str(&m.model);
        }
        Chunk { tag: tags::MESH, data: b.0 }
    }

    /// What the file stores in 16 bits must fit: records index `MESH` with a `u16`
    /// ([`StaticsFile::mesh_variant`] hands the index out as one), so a file with more entries
    /// would have records that name the wrong mesh.
    fn validate(&self) -> Result<()> {
        self.common.validate()?;
        fits_u16(self.meshes.len(), "more than 65,535 MESH entries")?;
        for m in &self.meshes {
            fits_u16(m.textures.len(), "more than 65,535 parts in MTEX")?;
            fits_u16(m.classes.len(), "more than 65,535 parts in MCLS")?;
            fits_str(&m.model)?;
            for (d, n) in &m.textures {
                fits_str(d)?;
                fits_str(n)?;
            }
        }
        for n in &self.near {
            if n.alt.len() > usize::from(u8::MAX) {
                return Err(Error::Invalid("more than 255 alternate textures in a NEAR entry"));
            }
            fits_str(&n.model)?;
            for a in &n.alt {
                fits_str(&a.shape)?;
            }
        }
        Ok(())
    }

    pub fn to_bytes(&self, opts: WriteOptions) -> Result<Vec<u8>> {
        self.validate()?;
        let mut chunks = self.common.chunks();
        chunks.push(self.mesh_chunk());
        if self.meshes.iter().any(|m| !m.textures.is_empty()) {
            let mut b = Buf::default();
            b.u32(self.meshes.len() as u32);
            for m in &self.meshes {
                b.u16(m.textures.len() as u16);
                for (d, n) in &m.textures {
                    b.str(d);
                    b.str(n);
                }
            }
            chunks.push(Chunk { tag: tags::MTEX, data: b.0 });
        }
        if self.meshes.iter().any(|m| !m.classes.is_empty()) {
            let mut b = Buf::default();
            b.u32(self.meshes.len() as u32);
            for m in &self.meshes {
                b.u16(m.classes.len() as u16);
                b.0.extend(&m.classes);
            }
            chunks.push(Chunk { tag: tags::MCLS, data: b.0 });
        }
        if self.meshes.iter().any(|m| m.snow.is_some()) {
            let mut b = Buf::default();
            b.u32(self.meshes.len() as u32);
            for m in &self.meshes {
                b.u8(u8::from(m.snow.is_some()));
                if let Some(sn) = &m.snow {
                    sn.write(&mut b);
                }
            }
            chunks.push(Chunk { tag: tags::MSNO, data: b.0 });
        }
        if !self.pack_meshes.is_empty() {
            let mut b = Buf::default();
            b.u32(self.pack_meshes.len() as u32);
            for &m in &self.pack_meshes {
                b.u32(m);
            }
            chunks.push(Chunk { tag: tags::SMPK, data: b.0 });
        }
        if !self.near.is_empty() {
            let mut b = Buf::default();
            b.u32(self.near.len() as u32);
            for n in &self.near {
                b.u16(n.plugin);
                b.u32(n.form);
                b.f32(n.radius);
                b.str(&n.model);
                b.u8(u8::from(n.snow.is_some()));
                if let Some(sn) = &n.snow {
                    sn.write(&mut b);
                }
                b.u8(n.alt.len().min(255) as u8);
                for a in n.alt.iter().take(255) {
                    b.str(&a.shape);
                    b.u32(a.index as u32);
                    b.u16(a.plugin);
                    b.u32(a.form);
                }
                b.u8(u8::from(n.snow_pbr.is_some()));
                if let Some(p) = &n.snow_pbr {
                    for v in p.base_color_scale.iter().chain([&p.roughness, &p.specular_level]) {
                        b.f32(*v);
                    }
                    b.u8(u8::from(p.glint_enabled));
                    for v in p.glint {
                        b.f32(v);
                    }
                }
            }
            chunks.push(Chunk { tag: tags::NEAR, data: b.0 });
        }
        let sections = self
            .blocks
            .iter()
            .map(|(&(level, x, y), recs)| {
                let mut sorted = recs.clone();
                sorted.sort_by_key(|r| (r.mesh, r.hash, r.plugin, r.form));
                let mut b = Buf(Vec::with_capacity(sorted.len() * 32));
                for r in &sorted {
                    r.write(&mut b);
                }
                RawSection { level, x, y, data: b.0, records: sorted.len() as u32 }
            })
            .collect();
        write(Kind::Statics, &chunks, sections, opts)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<StaticsFile> {
        let c = Container::parse(bytes, Kind::Statics)?;
        c.verify()?;
        let common = c.common()?;
        let mut f = StaticsFile { common, ..Default::default() };
        if let Some(ch) = c.chunk(&tags::MESH) {
            let mut r = Cur::new(&ch.data);
            let n = r.u32()?;
            for _ in 0..n {
                let mut bounds = [0f32; 6];
                for v in &mut bounds {
                    *v = r.f32()?;
                }
                let m = Mesh { bounds, flags: r.u32()?, triangles: r.u32()?, model: r.str()?, textures: Vec::new(), classes: Vec::new(), snow: None };
                f.meshes.push(m);
            }
        }
        if let Some(ch) = c.chunk(&tags::MTEX) {
            let mut r = Cur::new(&ch.data);
            let n = r.u32()? as usize;
            for i in 0..n {
                let k = usize::from(r.u16()?);
                let t = (0..k).map(|_| Ok((r.str()?, r.str()?))).collect::<Result<Vec<_>>>()?;
                if let Some(m) = f.meshes.get_mut(i) {
                    m.textures = t;
                }
            }
        }
        if let Some(ch) = c.chunk(&tags::MCLS) {
            let mut r = Cur::new(&ch.data);
            let n = r.u32()? as usize;
            for i in 0..n {
                let k = usize::from(r.u16()?);
                let v = r.take(k)?.to_vec();
                if let Some(m) = f.meshes.get_mut(i) {
                    m.classes = v;
                }
            }
        }
        if let Some(ch) = c.chunk(&tags::MSNO) {
            let mut r = Cur::new(&ch.data);
            let n = r.u32()? as usize;
            for i in 0..n {
                let sn = if r.u8()? != 0 { Some(Snow::read(&mut r)?) } else { None };
                if let Some(m) = f.meshes.get_mut(i) {
                    m.snow = sn;
                }
            }
        }
        if let Some(ch) = c.chunk(&tags::SMPK) {
            let mut r = Cur::new(&ch.data);
            let n = r.u32()?;
            f.pack_meshes = (0..n).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
        }
        if let Some(ch) = c.chunk(&tags::NEAR) {
            let mut r = Cur::new(&ch.data);
            let n = r.u32()?;
            for _ in 0..n {
                let (plugin, form, radius) = (r.u16()?, r.u32()?, r.f32()?);
                let model = r.str()?;
                let snow = if r.u8()? != 0 { Some(Snow::read(&mut r)?) } else { None };
                let mut alt = Vec::new();
                for _ in 0..r.u8()? {
                    let shape = r.str()?;
                    alt.push(NearAlt { shape, index: r.u32()? as i32, plugin: r.u16()?, form: r.u32()? });
                }
                let snow_pbr = if r.u8()? != 0 {
                    let (c, rough, spec) = ([r.f32()?, r.f32()?, r.f32()?], r.f32()?, r.f32()?);
                    let glint_enabled = r.u8()? != 0;
                    Some(SnowPbr { base_color_scale: c, roughness: rough, specular_level: spec, glint_enabled, glint: [r.f32()?, r.f32()?, r.f32()?, r.f32()?] })
                } else {
                    None
                };
                f.near.push(NearRef { plugin, form, radius, model, snow, alt, snow_pbr });
            }
        }
        let stride = c.header.record_size as usize;
        for e in &c.index {
            let raw = c.payload(e)?;
            let mut v = Vec::with_capacity(e.record_count as usize);
            for i in 0..e.record_count as usize {
                let mut r = Cur::new(raw.get(i * stride..(i + 1) * stride).ok_or(Error::Truncated)?);
                v.push(StaticRecord::read(&mut r)?);
            }
            f.blocks.insert((e.level, e.x, e.y), v);
        }
        Ok(f)
    }

    /// Sorts every block as the writer stores it (mesh, then hash).
    pub fn finish(&mut self) {
        for v in self.blocks.values_mut() {
            v.sort_by_key(|r| (r.mesh, r.hash, r.plugin, r.form));
        }
    }
}
