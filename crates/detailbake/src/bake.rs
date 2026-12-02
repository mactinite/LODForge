//! The bake: rays from the unwrapped LOD surface to the full model, ambient occlusion and the
//! brightness balance.

use super::*;

/// A baked LOD model.
pub struct Baked {
    /// The LOD model with its own UVs and tangent frame, white vertex RGB (alpha kept: the snow
    /// amount of `objSnow*` shapes), textures `out_diffuse` / `out_normal`.
    pub nif: Vec<u8>,
    /// BC7 DDS with full mips.
    pub diffuse: Vec<u8>,
    pub normal: Vec<u8>,
    /// PBR full models: BC7 RMAOS (roughness, metallic, AO, specular level; linear) for the
    /// TruePBR LOD shaders. The albedo is then the full model's own (no PBR scale, no AO: the
    /// baked self-occlusion goes into the AO channel, which only darkens indirect light).
    pub rmaos: Option<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    pub density: f32,
    pub charts: usize,
    pub triangles: usize,
    pub samples: usize,
    /// Samples without a full-model surface (filled from the LOD model's own texture).
    pub misses: usize,
    pub ao_balance: f32,
    pub ms: u128,
}

impl Baked {
    /// Bytes on the GPU at full resolution (BC7 diffuse + normal with mips).
    pub fn gpu_bytes(&self) -> u64 {
        (self.diffuse.len() + self.normal.len() + self.rmaos.as_ref().map_or(0, Vec::len)).saturating_sub(3 * 148) as u64
    }
}

pub(crate) fn hash(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^ (x >> 16)
}

pub(crate) fn rnd(a: u32, b: u32) -> f32 {
    (hash(a.wrapping_mul(0x9e37_79b9) ^ hash(b)) >> 8) as f32 / (1u32 << 24) as f32
}

/// The tiling textures a LOD model shows: its own diffuse (the PBR twin's `linear` LOD copy
/// when there is one) and normal map (the PBR one when there is one).
pub(crate) fn lod_textures(tex: &Textures<'_>, l: &Lod) -> Option<(String, String)> {
    let (d, n) = l.textures.clone()?;
    let pbr = |p: &str| -> String { if p.contains("\\pbr\\") { p.to_string() } else { p.replacen("textures\\", "textures\\pbr\\", 1) } };
    let dl = pbr(&d).replace(".dds", "linear.dds");
    let d = if (tex.exists)(&dl) { dl } else { d };
    let n = if !n.is_empty() && (tex.exists)(&pbr(&n)) { pbr(&n) } else { n };
    Some((d, n))
}

pub(crate) struct Surf {
    pub(crate) albedo: [f32; 3],
    pub(crate) normal: Vec3,
    pub(crate) geo: Vec3,
    pub(crate) pos: Vec3,
    pub(crate) mat_ao: f32,
    /// The full model's RMAOS at the hit ([`DEFAULT_RMAOS`] for shapes without one).
    pub(crate) rmaos: [f32; 4],
}

/// RMAOS of a surface without its own: fully rough, not metallic, no occlusion, the usual 0.04
/// specular level of a dielectric.
pub(crate) const DEFAULT_RMAOS: [f32; 4] = [1.0, 0.0, 1.0, 0.04];

/// Bakes `lod` (a LOD model of `src`'s full model). The NIF names `out_diffuse` / `out_normal`
/// (Data-relative) as its textures.
pub fn bake(src: &Source, lod_mesh: &LodMesh, tex: &Textures<'_>, p: &Params, out_diffuse: &str, out_normal: &str) -> Result<Baked> {
    let t0 = Instant::now();
    let lod = Lod::new(lod_mesh);
    if lod.tris.is_empty() {
        bail!("no lighting shapes");
    }
    if lod.pos.len() > MAX_LOD_VERTICES {
        bail!("too many vertices ({})", lod.pos.len());
    }
    let ext = src.max - src.min;
    let diag = ext.length();
    let ao_radius = (diag * AO_RADIUS.0).clamp(AO_RADIUS.1, AO_RADIUS.2);
    let search = (diag * SEARCH_DISTANCE.0).clamp(SEARCH_DISTANCE.1, SEARCH_DISTANCE.2);
    let uw = unwrap(&lod, p.density, p.max_size);
    // The unwrap gives a vertex to every chart it lies in; the written shape indexes them in
    // 16 bits, so more than that cannot be baked (found here, before the rays are cast).
    if uw.verts.len() > usize::from(u16::MAX) {
        bail!("too many vertices after unwrapping ({} in {} charts)", uw.verts.len(), uw.charts);
    }
    // With `pbr` (opt-in), a PBR full model gets a PBR bake (albedo as it is, RMAOS beside it)
    // for the TruePBR LOD shaders; otherwise the vanilla bake (PBR albedo x the PBR scale, AO in the
    // albedo).
    let pbr_out = p.pbr && src.is_pbr();
    // Output mesh attributes; the tangent frame in the Bethesda layout.
    let pos: Vec<[f32; 3]> = uw.verts.iter().map(|(s, _)| lod.pos[*s as usize].to_array()).collect();
    let nrm: Vec<[f32; 3]> = uw.verts.iter().map(|(s, _)| lod.nrm[*s as usize].to_array()).collect();
    let uv: Vec<[f32; 2]> = uw.verts.iter().map(|(_, u)| u.to_array()).collect();
    let tris16: Vec<[u16; 3]> = uw.tris.iter().map(|t| [t[0] as u16, t[1] as u16, t[2] as u16]).collect();
    let (tan, bit) = lodforge_objlod::mesh::tangents_from_uv(&pos, &uv, &nrm, &tris16);

    // Source textures at the mip a 2x2-supersampled bake at this density needs.
    let want = ((uw.density * SS as f32 / src.uv_per_unit).ceil() as u32).next_power_of_two();
    struct ShapeTex {
        diffuse: Option<Arc<Tex>>,
        normal: Option<Arc<Tex>>,
        rmaos: Option<Arc<Tex>>,
    }
    let stex: Vec<ShapeTex> = src
        .shapes
        .iter()
        .map(|s| ShapeTex {
            diffuse: s.diffuse.as_deref().and_then(|d| tex.get(d, want)),
            normal: s.normal.as_deref().and_then(|d| tex.get(d, want)),
            rmaos: s.rmaos.as_deref().and_then(|d| tex.get(d, want)),
        })
        .collect();
    if stex.iter().all(|t| t.diffuse.is_none()) {
        bail!("full model textures not found");
    }
    let fb_want = ((uw.density * SS as f32 / lod.uv_per_unit()).ceil() as u32).next_power_of_two();
    let fallback = lod_textures(tex, &lod).map(|(d, n)| (tex.get(&d, fb_want), if n.is_empty() { None } else { tex.get(&n, fb_want) }));
    let (fb_d, fb_n) = match &fallback {
        Some((d, n)) => (d.clone(), n.clone()),
        None => (None, None),
    };

    let (w, h) = (uw.width as usize, uw.height as usize);
    let (sw, sh) = (w * SS as usize, h * SS as usize);
    // Output triangles rasterised into the supersample grid: the triangle of each sample
    // (NO_COVER: none). Its barycentric weights are not stored (they tripled the grid): the bake
    // computes them again from the same corners by the same expressions (`corners`, `weights`),
    // which gives the same bits.
    const NO_COVER: u32 = u32::MAX;
    let corners = |t: &[u32; 3]| -> ([Vec2; 3], f32) {
        let q = t.map(|i| uw.verts[i as usize].1 * Vec2::new(sw as f32, sh as f32));
        let area = (q[1] - q[0]).perp_dot(q[2] - q[0]);
        (q, area)
    };
    let weights = |q: &[Vec2; 3], area: f32, x: usize, y: usize| -> (f32, f32) {
        let c = Vec2::new(x as f32 + 0.5, y as f32 + 0.5);
        let w1 = (c - q[0]).perp_dot(q[2] - q[0]) / area;
        let w2 = (q[1] - q[0]).perp_dot(c - q[0]) / area;
        (w1, w2)
    };
    let mut cover: Vec<u32> = vec![NO_COVER; sw * sh];
    for (ti, t) in uw.tris.iter().enumerate() {
        let (q, area) = corners(t);
        let (mn, mx) = (q[0].min(q[1]).min(q[2]), q[0].max(q[1]).max(q[2]));
        if area.abs() < 1e-9 {
            continue;
        }
        for y in (mn.y.floor().max(0.0) as usize)..=(mx.y.ceil() as usize).min(sh - 1) {
            for x in (mn.x.floor().max(0.0) as usize)..=(mx.x.ceil() as usize).min(sw - 1) {
                let (w1, w2) = weights(&q, area, x, y);
                if 1.0 - w1 - w2 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 {
                    cover[y * sw + x] = ti as u32;
                }
            }
        }
    }
    // Interpolated output frame (position, normal, tangent field, bitangent field) and the LOD
    // model's own attributes (UV, frame, vertex colour) at a point of an output triangle.
    let frame = |ti: u32, w1: f32, w2: f32| -> (Vec3, Vec3, Vec3, Vec3) {
        let t = uw.tris[ti as usize];
        let wt = [1.0 - w1 - w2, w1, w2];
        let (mut p, mut n, mut tt, mut bb) = (Vec3::ZERO, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO);
        for k in 0..3 {
            let o = t[k] as usize;
            p += Vec3::from(pos[o]) * wt[k];
            n += Vec3::from(nrm[o]) * wt[k];
            tt += Vec3::from(tan[o]) * wt[k];
            bb += Vec3::from(bit[o]) * wt[k];
        }
        (p, n.normalize_or(Vec3::Z), tt.normalize_or(Vec3::Y), bb.normalize_or(Vec3::X))
    };
    let orig = |ti: u32, w1: f32, w2: f32| -> (Vec2, Vec3, Vec3, Vec3, [f32; 3]) {
        let t = uw.tris[ti as usize];
        let wt = [1.0 - w1 - w2, w1, w2];
        let (mut u, mut tt, mut bb, mut nn, mut vc) = (Vec2::ZERO, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO, [0f32; 3]);
        for k in 0..3 {
            let s = uw.verts[t[k] as usize].0 as usize;
            u += lod.uv[s] * wt[k];
            tt += lod.tan.get(s).copied().unwrap_or(Vec3::Y) * wt[k];
            bb += lod.bit.get(s).copied().unwrap_or(Vec3::X) * wt[k];
            nn += lod.nrm[s] * wt[k];
            for c in 0..3 {
                vc[c] += lod.rgb[s][c] * wt[k];
            }
        }
        (u, tt.normalize_or(Vec3::Y), bb.normalize_or(Vec3::X), nn.normalize_or(Vec3::Z), vc)
    };
    let surf = |hit: &Hit, o: Vec3, d: Vec3| -> Surf {
        let (si, ti) = src.tri_ref[hit.tri as usize];
        let s = &src.shapes[si as usize];
        let st = &stex[si as usize];
        let part = &s.part;
        let idx = part.triangles[ti as usize].map(usize::from);
        let wt = [1.0 - hit.u - hit.v, hit.u, hit.v];
        let lerp3 = |v: &[[f32; 3]]| -> Option<Vec3> { (v.len() == part.positions.len()).then(|| idx.iter().zip(wt).map(|(&i, w)| Vec3::from(v[i]) * w).sum()) };
        let tri = &src.bvh.tris[hit.tri as usize];
        let mut geo = (tri[1] - tri[0]).cross(tri[2] - tri[0]).normalize_or(Vec3::Z);
        let ns = lerp3(&part.normals).map(|n| n.normalize_or(geo)).unwrap_or(geo);
        if geo.dot(ns) < 0.0 {
            geo = -geo;
        }
        let uv: Vec2 = idx.iter().zip(wt).map(|(&i, w)| Vec2::from(part.uvs[i]) * w).sum::<Vec2>() * s.uv_scale + s.uv_offset;
        let mut albedo = st.diffuse.as_ref().map_or([0.5; 3], |t| {
            let c = t.sample(uv);
            [c[0], c[1], c[2]]
        });
        if s.vertex_colors
            && let Some(cols) = &part.colors
        {
            for k in 0..3 {
                albedo[k] *= idx.iter().zip(wt).map(|(&i, w)| cols[i][k] as f32 / 255.0 * w).sum::<f32>();
            }
        }
        if s.pbr && !pbr_out {
            for c in &mut albedo {
                *c *= crate::pbr_scale();
            }
        }
        let mut normal = ns;
        if let (Some(nt), Some(t), Some(b)) = (st.normal.as_ref(), lerp3(&part.tangents), lerp3(&part.bitangents)) {
            let c = nt.sample(uv);
            let v = Vec3::new(c[0] * 2.0 - 1.0, c[1] * 2.0 - 1.0, c[2] * 2.0 - 1.0);
            // The game's frame: x along the bitangent field, y along the tangent field.
            normal = (b.normalize_or(Vec3::X) * v.x + t.normalize_or(Vec3::Y) * v.y + ns * v.z).normalize_or(ns);
        }
        let rmaos = st.rmaos.as_ref().map_or(DEFAULT_RMAOS, |t| t.sample(uv));
        Surf { albedo, normal, geo, pos: o + d * hit.t, mat_ao: rmaos[2], rmaos }
    };
    // The closest hit that is not a hole: texels of alpha-tested / blended shapes below their
    // cut-off are passed through (up to 8 layers).
    let trace_solid = |o: Vec3, d: Vec3, tmax: f32| -> Option<Hit> {
        let mut tmin = 0.0;
        for _ in 0..MAX_ALPHA_LAYERS {
            let hit = src.bvh.trace(o, d, tmin, tmax, false)?;
            let (si, ti) = src.tri_ref[hit.tri as usize];
            let s = &src.shapes[si as usize];
            let Some(cut) = s.cutoff else { return Some(hit) };
            let Some(tex) = stex[si as usize].diffuse.as_ref() else { return Some(hit) };
            let idx = s.part.triangles[ti as usize].map(usize::from);
            let wt = [1.0 - hit.u - hit.v, hit.u, hit.v];
            let uv: Vec2 = idx.iter().zip(wt).map(|(&i, w)| Vec2::from(s.part.uvs[i]) * w).sum::<Vec2>() * s.uv_scale + s.uv_offset;
            if tex.sample(uv)[3] >= cut {
                return Some(hit);
            }
            tmin = hit.t + 0.01;
        }
        None
    };
    let find = |p: Vec3, n: Vec3| -> Option<(Hit, Vec3, Vec3)> {
        let up = trace_solid(p, n, search);
        let down = trace_solid(p, -n, search);
        match (up, down) {
            (Some(a), Some(b)) => Some(if a.t <= b.t { (a, p, n) } else { (b, p, -n) }),
            (Some(a), None) => Some((a, p, n)),
            (None, Some(b)) => Some((b, p, -n)),
            (None, None) => None,
        }
    };
    // The images are written in place, a row per task. Without a PBR output no RMAOS image is
    // kept: a row then writes its RMAOS into a scratch row nothing reads.
    let mut alb: Vec<[f32; 4]> = vec![[0.0; 4]; w * h];
    let mut nrm_img: Vec<[f32; 4]> = vec![[0.0; 4]; w * h];
    let mut rm_img: Vec<[f32; 4]> = vec![[0.0; 4]; if pbr_out { w * h } else { 0 }];
    let rm_rows: Vec<Option<&mut [[f32; 4]]>> = if pbr_out { rm_img.chunks_mut(w).map(Some).collect() } else { (0..h).map(|_| None).collect() };
    let (misses, samples): (usize, usize) = alb
        .par_chunks_mut(w)
        .zip(nrm_img.par_chunks_mut(w))
        .zip(rm_rows)
        .enumerate()
        .map(|(y, ((alb, nrm_out), rm_row))| {
            let mut rm_scratch = Vec::new();
            let rm_out: &mut [[f32; 4]] = match rm_row {
                Some(r) => r,
                None => {
                    rm_scratch.resize(w, [0.0; 4]);
                    &mut rm_scratch
                }
            };
            let (mut misses, mut samples) = (0, 0);
            for x in 0..w {
                let (mut acc_a, mut acc_n, mut cnt) = ([0.0f32; 3], Vec3::ZERO, 0u32);
                let mut acc_r = [0.0f32; 4];
                let mut ao_at: Option<Surf> = None;
                let mut any_cover = false;
                for sy in 0..SS as usize {
                    for sx in 0..SS as usize {
                        let (px, py) = (x * SS as usize + sx, y * SS as usize + sy);
                        let ti = cover[py * sw + px];
                        if ti == NO_COVER {
                            continue;
                        }
                        let (q, area) = corners(&uw.tris[ti as usize]);
                        let (w1, w2) = weights(&q, area, px, py);
                        any_cover = true;
                        samples += 1;
                        let (fp, fnn, ft, fb) = frame(ti, w1, w2);
                        // Encoded for the game's frame: x along the bitangent field, y along the tangent field.
                        let enc = |v: Vec3| Vec3::new(v.dot(fb), v.dot(ft), v.dot(fnn));
                        let Some((hit, o, d)) = find(fp, fnn) else {
                            misses += 1;
                            if let Some(fd) = &fb_d {
                                let (u, t, b, n, vc) = orig(ti, w1, w2);
                                let c = fd.sample(u);
                                for k in 0..3 {
                                    acc_a[k] += srgb_to_linear(c[k] * vc[k]);
                                }
                                let wn = fb_n.as_ref().map_or(n, |nt| {
                                    let c = nt.sample(u);
                                    (b * (c[0] * 2.0 - 1.0) + t * (c[1] * 2.0 - 1.0) + n * (c[2] * 2.0 - 1.0)).normalize_or(n)
                                });
                                acc_n += enc(wn);
                                for k in 0..4 {
                                    acc_r[k] += DEFAULT_RMAOS[k];
                                }
                                cnt += 1;
                            }
                            continue;
                        };
                        let s = surf(&hit, o, d);
                        for k in 0..3 {
                            acc_a[k] += srgb_to_linear(s.albedo[k]);
                        }
                        acc_n += enc(s.normal);
                        for k in 0..4 {
                            acc_r[k] += s.rmaos[k];
                        }
                        cnt += 1;
                        if ao_at.is_none() {
                            ao_at = Some(s);
                        }
                    }
                }
                if cnt == 0 {
                    if any_cover {
                        alb[x] = [0.2, 0.2, 0.2, FIXED];
                        nrm_out[x] = [0.0, 0.0, 1.0, 1.0];
                        rm_out[x] = DEFAULT_RMAOS;
                    }
                    continue;
                }
                let n = acc_n.normalize_or(Vec3::Z);
                nrm_out[x] = [n.x, n.y, n.z, 1.0];
                rm_out[x] = acc_r.map(|v| v / cnt as f32);
                let mean = [acc_a[0] / cnt as f32, acc_a[1] / cnt as f32, acc_a[2] / cnt as f32];
                let Some(s) = ao_at else {
                    // Fallback only: no AO, kept out of the brightness balance.
                    alb[x] = [mean[0], mean[1], mean[2], FIXED];
                    continue;
                };
                // Ambient occlusion: cosine-weighted rays over the full model's surface.
                let (e1, e2) = basis(s.geo);
                let mut open = 0.0;
                let id = (y * w + x) as u32;
                for k in 0..p.ao_rays {
                    let r1 = (k as f32 + rnd(id, k)) / p.ao_rays as f32;
                    let r2 = rnd(k ^ 0x5bd1_e995, id);
                    let phi = std::f32::consts::TAU * r2;
                    let rad = r1.sqrt();
                    let dir = (e1 * (rad * phi.cos()) + e2 * (rad * phi.sin()) + s.geo * (1.0 - r1).max(0.0).sqrt()).normalize();
                    match src.bvh_opaque.trace(s.pos + s.geo * 0.5, dir, 0.25, ao_radius, true) {
                        Some(hh) => open += (hh.t / ao_radius).powi(2),
                        None => open += 1.0,
                    }
                }
                if pbr_out {
                    // Self-occlusion joins the material AO (which the texel mean already holds);
                    // the albedo stays as it is.
                    rm_out[x][2] *= 1.0 - p.ao_strength + p.ao_strength * (open / p.ao_rays as f32);
                    alb[x] = [mean[0], mean[1], mean[2], FIXED];
                    continue;
                }
                let total = open / p.ao_rays as f32 * s.mat_ao;
                // Alpha carries the AO factor until the brightness balance below.
                alb[x] = [mean[0], mean[1], mean[2], 1.0 - p.ao_strength + p.ao_strength * total];
            }
            (misses, samples)
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    // AO redistributes light: the mean of texture x vertex colour stays (linear luminance).
    let lum = |q: &[f32; 4]| 0.2126 * q[0] + 0.7152 * q[1] + 0.0722 * q[2];
    let (mut m0, mut m1) = (0f64, 0f64);
    for q in alb.iter().filter(|q| q[3] > 0.0 && q[3] < FIXED) {
        m0 += lum(q) as f64;
        m1 += (lum(q) * q[3]) as f64;
    }
    let balance = if m1 > 0.0 { (m0 / m1) as f32 } else { 1.0 };
    for q in alb.iter_mut().filter(|q| q[3] > 0.0) {
        let f = if q[3] >= FIXED { 1.0 } else { q[3] * balance };
        *q = [q[0] * f, q[1] * f, q[2] * f, 1.0];
    }
    dilate(&mut alb, &mut nrm_img, pbr_out.then_some(&mut rm_img[..]), w, h);
    let to8 = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let albedo8: Vec<u8> = alb.iter().flat_map(|q| [to8(linear_to_srgb(q[0])), to8(linear_to_srgb(q[1])), to8(linear_to_srgb(q[2])), 255]).collect();
    let normal8: Vec<u8> = nrm_img.iter().flat_map(|q| [to8(q[0] * 0.5 + 0.5), to8(q[1] * 0.5 + 0.5), to8(q[2] * 0.5 + 0.5), 255]).collect();
    let diffuse = encode_dds(uw.width, uw.height, &albedo8, MipKind::Color);
    let normal = encode_dds(uw.width, uw.height, &normal8, MipKind::Normal);
    let rmaos = pbr_out.then(|| {
        let rm8: Vec<u8> = rm_img.iter().flat_map(|q| q.map(to8)).collect();
        encode_dds(uw.width, uw.height, &rm8, MipKind::Data)
    });
    let mut shader = lod.shader.clone().unwrap_or_default();
    shader.texture_clamp_mode = 0;
    shader.flags2 |= SLSF2_VERTEX_COLORS;
    // Vertex alpha: the full model's snow mask (its vertex alpha, which the game's directional
    // material multiplies into its slope test; the LOD model's own alpha follows the HD LOD
    // convention, a bias around 0.5, and means something else). The mask varies far faster than
    // the LOD mesh, so a single sample at a LOD vertex can land on a small masked spot and strip
    // the snow off the whole fan of large triangles around it. Each LOD triangle takes the mean
    // over points spread across it instead, and each vertex the area-weighted mean of its
    // triangles. 255 where nothing is hit.
    let alpha_at = |p: Vec3, n: Vec3| -> Option<f32> {
        let (hit, _, _) = find(p, n)?;
        let (si, ti) = src.tri_ref[hit.tri as usize];
        let part = &src.shapes[si as usize].part;
        Some(match &part.colors {
            Some(c) if c.len() == part.positions.len() => {
                let idx = part.triangles[ti as usize].map(usize::from);
                let wt = [1.0 - hit.u - hit.v, hit.u, hit.v];
                idx.iter().zip(wt).map(|(&i, w)| f32::from(c[i][3]) * w).sum::<f32>()
            }
            _ => 255.0,
        })
    };
    // Barycentric sample points: centroid, the three vertex-side and three edge-side points.
    const SAMPLES: [[f32; 3]; 7] = [[1.0 / 3.0; 3], [0.6, 0.2, 0.2], [0.2, 0.6, 0.2], [0.2, 0.2, 0.6], [0.45, 0.45, 0.1], [0.1, 0.45, 0.45], [0.45, 0.1, 0.45]];
    let tri_alpha: Vec<(f32, f32)> = tris16
        .par_iter()
        .map(|t| {
            let v = t.map(|i| Vec3::from(pos[usize::from(i)]));
            let vn = t.map(|i| Vec3::from(nrm[usize::from(i)]));
            let area = (v[1] - v[0]).cross(v[2] - v[0]).length() * 0.5;
            let (mut sum, mut k) = (0.0f32, 0u32);
            for b in SAMPLES {
                let p = v[0] * b[0] + v[1] * b[1] + v[2] * b[2];
                let n = (vn[0] * b[0] + vn[1] * b[1] + vn[2] * b[2]).normalize_or_zero();
                if let Some(a) = alpha_at(p, n) {
                    sum += a;
                    k += 1;
                }
            }
            (if k > 0 { sum / k as f32 } else { 255.0 }, area.max(1e-6))
        })
        .collect();
    let mut acc = vec![(0.0f32, 0.0f32); pos.len()];
    for (t, (a, w)) in tris16.iter().zip(&tri_alpha) {
        for &i in t {
            acc[usize::from(i)].0 += a * w;
            acc[usize::from(i)].1 += w;
        }
    }
    let colors: Vec<[u8; 4]> = acc.iter().map(|(s, w)| [255, 255, 255, if *w > 0.0 { (s / w).round().clamp(0.0, 255.0) as u8 } else { 255 }]).collect();
    let nif = write_nif(pos, nrm, tan, bit, uv, colors, tris16.clone(), shader, out_diffuse, out_normal)?;
    Ok(Baked { nif, diffuse, normal, rmaos, width: uw.width, height: uw.height, density: uw.density, charts: uw.charts, triangles: tris16.len(), samples, misses, ao_balance: balance, ms: t0.elapsed().as_millis() })
}
