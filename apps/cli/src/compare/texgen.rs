//! TexGen comparison with a golden TexGen run: billboard statistics (`texgen-billboards
//! --golden`, tree, rendered and HD grass billboards with their sidecars) and the stitched /
//! rendered object-LOD textures (`texgen-stitched --golden`).

use std::collections::HashMap;
use std::path::Path;

use anyhow::Result;

use crate::texgen_billboards::{TreeBillboard, bc7_dds};
use crate::texgen_stitched::Out;

fn parse_txt(t: &str) -> HashMap<String, String> {
    t.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_ascii_uppercase(), v.trim().to_string())).collect()
}

/// Comparison of tree billboards with a golden TexGen run.
#[derive(Default)]
pub(crate) struct TreeStats {
    n: usize,
    same_size: usize,
    near_size: usize,
    shift_ok: usize,
    depth_ok: usize,
    cmp_n: usize,
    /// Uncompressed PSNR (golden-opaque, both-opaque), alpha agreement, BC7 PSNR (golden-opaque,
    /// both-opaque), 4x4 block PSNR.
    sums: [f64; 6],
    /// Width, height ratio and ShiftZ difference.
    dims: [f64; 3],
    sidecars: SidecarStats,
}

impl TreeStats {
    pub(crate) fn add(&mut self, gpu: &lodforge_gpu::Gpu, root: &std::path::Path, tb: &TreeBillboard) -> Result<()> {
        let txt_path = root.join(&tb.cand.plugin).join(format!("{}.txt", tb.stem));
        let Ok(text) = std::fs::read_to_string(&txt_path) else { return Ok(()) };
        let gold_txt = parse_txt(&text);
        let bb = &tb.billboard;
        let stem = &tb.stem;
        self.n += 1;
        self.sidecars.add(&gold_txt, &tb.source);
        let g = |k: &str| gold_txt.get(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        for (s, v) in self.dims.iter_mut().zip([bb.width / g("WIDTH"), bb.height / g("HEIGHT"), bb.shift_z - g("SHIFTZ")]) {
            *s += f64::from(v);
        }
        let gold_dds = std::fs::read(txt_path.with_extension("dds"))?;
        let gimg = lodforge_dds::decode(&gold_dds, &lodforge_dds::parse(&gold_dds)?, 0)?;
        self.near_size += usize::from(gimg.height == bb.height_px && gimg.width.abs_diff(bb.width_px) <= 4);
        self.shift_ok += usize::from((bb.shift_z - g("SHIFTZ")).abs() <= 1.0);
        self.depth_ok += usize::from((bb.depth - g("DEPTH")).abs() <= 0.5);
        if std::env::var_os("TG_FIT").is_some() {
            println!("SIZE\t{}\\{stem}\t{}x{}\t{}x{}\tH {:.2}/{:.2}\tSz {:.2}/{:.2}\tW {:.2}/{:.2}\tD {:.2}/{:.2}", tb.cand.plugin, bb.width_px, bb.height_px, gimg.width, gimg.height, bb.height, g("HEIGHT"), bb.shift_z, g("SHIFTZ"), bb.width, g("WIDTH"), bb.depth, g("DEPTH"));
        }
        let same = gimg.width == bb.width_px && gimg.height == bb.height_px;
        if std::env::var_os("TG_PNG").is_some() {
            let save = |path: String, w: u32, h: u32, d: &[u8]| -> Result<()> { super::write_png(Path::new(&path), w, h, d) };
            save(format!("bench/tg_{stem}_ours.png"), bb.width_px, bb.height_px, &bb.rgba)?;
            save(format!("bench/tg_{stem}_gold.png"), gimg.width, gimg.height, &gimg.rgba)?;
            if same {
                // Golden | ours | 4x colour difference, each 3x nearest-upscaled, black background.
                let (gw, gh, z) = (gimg.width as usize, gimg.height as usize, 3usize);
                let sw = gw * 3 * z;
                let mut strip = vec![0u8; sw * gh * z * 4];
                for y in 0..gh * z {
                    for x in 0..sw {
                        let (panel, px, py) = (x / (gw * z), (x % (gw * z)) / z, y / z);
                        let i = (py * gw + px) * 4;
                        let (g, o) = (&gimg.rgba[i..i + 4], &bb.rgba[i..i + 4]);
                        let c = match panel {
                            0 if g[3] >= 128 => [g[0], g[1], g[2]],
                            1 if o[3] >= 128 => [o[0], o[1], o[2]],
                            2 if g[3] >= 128 && o[3] >= 128 => [0, 1, 2].map(|k| (u32::from(g[k].abs_diff(o[k])) * 4).min(255) as u8),
                            _ => [0, 0, 0],
                        };
                        strip[(y * sw + x) * 4..(y * sw + x) * 4 + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                }
                save(format!("bench/tg_{stem}_strip.png"), sw as u32, (gh * z) as u32, &strip)?;
            }
        }
        if same {
            self.same_size += 1;
            let cmp = lodforge_texgen::compare_sized(&gimg.rgba, &bb.rgba, bb.width_px);
            // The same after our BC7 encode (the golden is BC7 too).
            let ours_dds = bc7_dds(gpu, bb.width_px, bb.height_px, &bb.rgba)?;
            let ours_bc7 = lodforge_dds::decode(&ours_dds, &lodforge_dds::parse(&ours_dds)?, 0)?;
            let cmp7 = lodforge_texgen::compare(&gimg.rgba, &ours_bc7.rgba);
            if std::env::var_os("TG_FIT").is_some() {
                println!("MEAN\t{}\\{stem}\t{:?}\t{:?}\t{:.2}\t{:.2}", tb.cand.plugin, mean_opaque(&gimg.rgba).map(|v| v.round()), mean_opaque(&bb.rgba).map(|v| v.round()), cmp.psnr_ref_opaque, cmp.psnr_both_opaque);
            }
            for (s, v) in self.sums.iter_mut().zip([cmp.psnr_ref_opaque, cmp.psnr_both_opaque, cmp.alpha_agreement, cmp7.psnr_ref_opaque, cmp7.psnr_both_opaque, cmp.psnr_blocks]) {
                *s += v;
            }
            self.cmp_n += 1;
        }
        Ok(())
    }

    pub(crate) fn print(&self) {
        let c = self.cmp_n.max(1) as f64;
        let n = self.n.max(1) as f64;
        println!(
            "golden: {} compared; {} the golden size ({} within 4 px), ShiftZ within 1 unit {}, Depth equal {}; PSNR uncompressed {:.2} dB on golden-opaque texels, {:.2} dB on texels opaque in both, BC7 {:.2} / {:.2} dB, 4x4 block means {:.2} dB; alpha agreement {:.1}%; width ratio {:.3}, height ratio {:.3}, shiftZ diff {:.1}",
            self.n, self.same_size, self.near_size, self.shift_ok, self.depth_ok,
            self.sums[0] / c, self.sums[1] / c, self.sums[3] / c, self.sums[4] / c, self.sums[5] / c, 100.0 * self.sums[2] / c,
            self.dims[0] / n, self.dims[1] / n, self.dims[2] / n
        );
        self.sidecars.print();
    }
}

/// How many sidecars agree with the golden ones, field by field.
#[derive(Default)]
struct SidecarStats {
    n: usize,
    model: usize,
    model_crc: usize,
    texture_set: usize,
    texture_order: usize,
    texture_crcs: usize,
}

impl SidecarStats {
    pub(crate) fn add(&mut self, gold: &HashMap<String, String>, src: &lodforge_texgen::Source) {
        self.n += 1;
        let g = |k: &str| gold.get(k).cloned().unwrap_or_default();
        self.model += usize::from(g("MODEL") == src.model);
        if g("MODEL") != src.model && !src.model.starts_with("DynDOLOD") && self.n - self.model <= 16 {
            println!("  Model= golden {} ours {}", g("MODEL"), src.model);
        }
        self.model_crc += usize::from(g("MODELCRC32").eq_ignore_ascii_case(&format!("{:08X}", src.model_crc)));
        let gold_tex: Vec<(String, String)> = (1..).map_while(|k| gold.get(&format!("TEXTURE_{k}")).map(|t| (t.to_ascii_lowercase(), g(&format!("TEXTURECRC32_{k}"))))).collect();
        let ours: Vec<(String, String)> = src.textures.iter().map(|(t, c)| (t.to_ascii_lowercase(), format!("{c:08X}"))).collect();
        let (mut a, mut b) = (gold_tex.clone(), ours.clone());
        a.sort();
        b.sort();
        let names = |v: &[(String, String)]| v.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
        self.texture_set += usize::from(names(&a) == names(&b));
        if names(&a) != names(&b) {
            println!("  textures: golden {:?} ours {:?}", names(&a), names(&b));
        }
        self.texture_crcs += usize::from(a == b);
        self.texture_order += usize::from(names(&gold_tex) == names(&ours));
    }

    pub(crate) fn print(&self) {
        println!(
            "sidecars: {} compared; Model= {}, ModelCRC32 {}, texture set {} (same order {}), texture CRC32s {}",
            self.n, self.model, self.model_crc, self.texture_set, self.texture_order, self.texture_crcs
        );
    }
}

fn mean_opaque(rgba: &[u8]) -> [f64; 3] {
    let (mut s, mut k) = ([0f64; 3], 0f64);
    for px in rgba.chunks_exact(4).filter(|p| p[3] >= 128) {
        for c in 0..3 {
            s[c] += f64::from(px[c]);
        }
        k += 1.0;
    }
    s.map(|v| v / k.max(1.0))
}

/// Comparison of rendered billboards (both views, `_n`, sidecar values) with golden ones.
#[derive(Default)]
pub(crate) struct RenderedStats {
    n: usize,
    cmp_n: usize,
    size_ok: [usize; 2],
    /// Width, Depth, Height, ShiftZ, Adjust_1, Adjust_2 within tolerance.
    fields_ok: [usize; 6],
    /// Diffuse PSNR (golden-opaque, both-opaque), alpha agreement, normal PSNR (both-opaque).
    sums: [f64; 4],
    nmean: [[f64; 3]; 2],
    /// Least-squares sums for golden normal (R, G) against ours.
    ncov: [f64; 7],
    sidecars: SidecarStats,
}

impl RenderedStats {
    pub(crate) fn add(&mut self, rb: &lodforge_texgen::RenderedBillboard, gold_dir: &std::path::Path, stem: &str, src: &lodforge_texgen::Source) -> Result<()> {
        let Ok(gt) = std::fs::read_to_string(gold_dir.join(format!("{stem}.txt"))) else { return Ok(()) };
        let gold = parse_txt(&gt);
        self.n += 1;
        self.sidecars.add(&gold, src);
        let g = |k: &str| gold.get(k).and_then(|v| v.parse::<f32>().ok()).unwrap_or(f32::NAN);
        for (i, (k, ours, tol)) in [("WIDTH", rb.width, 0.5), ("DEPTH", rb.depth, 0.5), ("HEIGHT", rb.height, 1.0), ("SHIFTZ", rb.shift_z, 1.0), ("ADJUST_1", rb.views[0].adjust, 1.0), ("ADJUST_2", rb.views[1].adjust, 1.0)].into_iter().enumerate() {
            self.fields_ok[i] += usize::from((ours - g(k)).abs() <= tol);
        }
        if std::env::var_os("TG_FIT").is_some() {
            println!(
                "RENDERED\t{stem}\t{}x{} {}x{}\tW {:.2}/{:.2} D {:.2}/{:.2} H {:.2}/{:.2} Sz {:.2}/{:.2}\tW1 {:.2}/{:.2} A1 {:.2}/{:.2}\tW2 {:.2}/{:.2} H2 {:.2}/{:.2} A2 {:.2}/{:.2}",
                rb.views[0].width_px, rb.views[0].height_px, rb.views[1].width_px, rb.views[1].height_px,
                rb.width, g("WIDTH"), rb.depth, g("DEPTH"), rb.height, g("HEIGHT"), rb.shift_z, g("SHIFTZ"),
                rb.views[0].width, g("WIDTH_1"), rb.views[0].adjust, g("ADJUST_1"),
                rb.views[1].width, g("WIDTH_2"), rb.views[1].height, g("HEIGHT_2"), rb.views[1].adjust, g("ADJUST_2")
            );
        }
        for (k, v) in rb.views.iter().enumerate() {
            let (Ok(gd), Ok(gn)) = (std::fs::read(gold_dir.join(format!("{stem}_{}.dds", k + 1))), std::fs::read(gold_dir.join(format!("{stem}_{}_n.dds", k + 1)))) else { continue };
            let gi = lodforge_dds::decode(&gd, &lodforge_dds::parse(&gd)?, 0)?;
            let gni = lodforge_dds::decode(&gn, &lodforge_dds::parse(&gn)?, 0)?;
            if std::env::var_os("TG_PNG").is_some() {
                for (name, w, h, d) in [("gold", gi.width, gi.height, &gi.rgba), ("ours", v.width_px, v.height_px, &v.rgba), ("goldn", gni.width, gni.height, &gni.rgba), ("oursn", v.width_px, v.height_px, &v.normal)] {
                    let opaque: Vec<u8> = d.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2], 255]).collect();
                    super::write_png(Path::new(&format!("bench/tr_{stem}_{}_{name}.png", k + 1)), w, h, &opaque)?;
                }
            }
            for (side, img) in [(0, &gni.rgba), (1, &v.normal)] {
                let m = mean_opaque(img);
                for c in 0..3 {
                    self.nmean[side][c] += m[c];
                }
            }
            if gi.width == v.width_px && gi.height == v.height_px {
                self.size_ok[k] += 1;
                let c = lodforge_texgen::compare(&gi.rgba, &v.rgba);
                let cn = lodforge_texgen::compare(&gni.rgba, &v.normal);
                for (s, x) in self.sums.iter_mut().zip([c.psnr_ref_opaque, c.psnr_both_opaque, c.alpha_agreement, cn.psnr_both_opaque]) {
                    *s += x;
                }
                self.cmp_n += 1;
                for (g, o) in gni.rgba.chunks_exact(4).zip(v.normal.chunks_exact(4)).filter(|(g, o)| g[3] >= 128 && o[3] >= 128) {
                    let (gx, gy, ox, oy) = (f64::from(g[0]) - 128.0, f64::from(g[1]) - 128.0, f64::from(o[0]) - 128.0, f64::from(o[1]) - 128.0);
                    for (i, x) in [ox * ox, ox * oy, oy * oy, gx * ox, gx * oy, gy * ox, gy * oy].into_iter().enumerate() {
                        self.ncov[i] += x;
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn print(&self, what: &str, ms: u128) {
        let c = self.cmp_n.max(1) as f64;
        let views = (2 * self.n).max(1) as f64;
        let f = &self.fields_ok;
        let (g, o) = (self.nmean[0].map(|v| v / views), self.nmean[1].map(|v| v / views));
        println!(
            "{what}: {} in {ms} ms; golden size {}/{} front, {}/{} side; Width {}, Depth {}, Height {}, ShiftZ {}, Adjust_1 {}, Adjust_2 {} within tolerance; diffuse PSNR {:.2} dB golden-opaque, {:.2} dB both-opaque, alpha agreement {:.1}%; normal PSNR {:.2} dB; normal means golden ({:.0}, {:.0}, {:.0}) ours ({:.0}, {:.0}, {:.0})",
            self.n, self.size_ok[0], self.n, self.size_ok[1], self.n, f[0], f[1], f[2], f[3], f[4], f[5],
            self.sums[0] / c, self.sums[1] / c, 100.0 * self.sums[2] / c, self.sums[3] / c, g[0], g[1], g[2], o[0], o[1], o[2]
        );
        // Least-squares 2x2 map golden (R, G) = M * ours (R, G).
        let v = &self.ncov;
        let det = v[0] * v[2] - v[1] * v[1];
        let m = [(v[3] * v[2] - v[4] * v[1]) / det, (v[4] * v[0] - v[3] * v[1]) / det, (v[5] * v[2] - v[6] * v[1]) / det, (v[6] * v[0] - v[5] * v[1]) / det];
        println!("normal fit: golden R = {:.2} R + {:.2} G, golden G = {:.2} R + {:.2} G", m[0], m[1], m[2], m[3]);
        self.sidecars.print();
    }
}

/// PSNR (dB) of RGB, and of alpha, between two same-size RGBA8 images.
pub fn psnr(a: &[u8], b: &[u8]) -> (f64, f64) {
    let (mut se, mut sa, mut n) = (0f64, 0f64, 0u64);
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        se += (0..3).map(|k| (f64::from(pa[k]) - f64::from(pb[k])).powi(2)).sum::<f64>();
        sa += (f64::from(pa[3]) - f64::from(pb[3])).powi(2);
        n += 1;
    }
    let p = |se: f64, n: f64| if se == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / (se / n)).log10() };
    (p(se, n as f64 * 3.0), p(sa, n as f64))
}

/// Comparison totals.
#[derive(Default)]
pub(crate) struct Stats {
    rows: Vec<(String, u32, u32, bool, f64, f64)>,
    size_mismatch: Vec<String>,
    no_golden: Vec<String>,
}

impl Stats {
    pub(crate) fn add(&mut self, golden: &Path, o: &Out, verbose: bool) {
        let gp = golden.join(&o.path);
        let Some(gb) = std::fs::read(&gp).ok() else {
            self.no_golden.push(o.path.clone());
            return;
        };
        let Some(gi) = lodforge_dds::parse(&gb).ok().and_then(|i| lodforge_dds::decode(&gb, &i, 0).ok()) else {
            self.no_golden.push(format!("{} (unreadable golden)", o.path));
            return;
        };
        if (gi.width, gi.height) != (o.w, o.h) {
            self.size_mismatch.push(format!("{} ours {}x{} golden {}x{}", o.path, o.w, o.h, gi.width, gi.height));
            return;
        }
        let (prgb, pa) = psnr(&gi.rgba, &o.rgba);
        if std::env::var_os("TG_PNG").is_some() {
            // Golden | ours, opaque, for eyeballing.
            let (w, h) = (o.w as usize, o.h as usize);
            let mut img = vec![0u8; w * 2 * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let s = (y * w + x) * 4;
                    for (k, src) in [&gi.rgba, &o.rgba].into_iter().enumerate() {
                        let d = (y * w * 2 + k * w + x) * 4;
                        img[d..d + 3].copy_from_slice(&src[s..s + 3]);
                        img[d + 3] = 255;
                    }
                }
            }
            let name = o.path.rsplit('\\').next().unwrap_or("x").replace(".dds", ".png");
            let _ = std::fs::create_dir_all("bench/png");
            let _ = super::write_png(Path::new(&format!("bench/png/{name}")), (w * 2) as u32, h as u32, &img);
        }
        if verbose {
            let mean = |v: &[u8]| { let n = (v.len() / 4) as f64; let mut m = [0f64; 4]; for p in v.chunks_exact(4) { for k in 0..4 { m[k] += f64::from(p[k]) / n; } } m };
            let (mg, mo) = (mean(&gi.rgba), mean(&o.rgba));
            println!("  {:<64} {:>4}x{:<4} rgb {:6.2} dB  alpha {:6.2} dB  mean golden {:.0} {:.0} {:.0} {:.0} ours {:.0} {:.0} {:.0} {:.0}", o.path, o.w, o.h, prgb, pa, mg[0], mg[1], mg[2], mg[3], mo[0], mo[1], mo[2], mo[3]);
        }
        self.rows.push((o.path.clone(), o.w, o.h, o.path.ends_with("_n.dds"), prgb, pa));
    }
    pub(crate) fn print(&self) {
        let summary = |name: &str, f: &dyn Fn(&&(String, u32, u32, bool, f64, f64)) -> bool| {
            let r: Vec<_> = self.rows.iter().filter(f).collect();
            if r.is_empty() {
                return;
            }
            let mut v: Vec<f64> = r.iter().map(|x| x.4).collect();
            v.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mean = v.iter().sum::<f64>() / v.len() as f64;
            let ge30 = v.iter().filter(|x| **x >= 30.0).count();
            println!("  {name:<10} {:>4} compared: mean {:.2} dB, median {:.2}, min {:.2}, >=30 dB {}", v.len(), mean, v[v.len() / 2], v[0], ge30);
        };
        summary("diffuse", &|x| !x.3 && !x.0.contains("\\pbr\\") && !x.0.contains("pbr_lod"));
        summary("pbr", &|x| !x.3 && (x.0.contains("\\pbr\\") || x.0.contains("pbr_lod")));
        summary("normal", &|x| x.3);
        let mut worst: Vec<_> = self.rows.iter().collect();
        worst.sort_by(|a, b| a.4.partial_cmp(&b.4).unwrap());
        println!("  worst:");
        for w in worst.iter().take(12) {
            println!("    {:<64} {:6.2} dB", w.0, w.4);
        }
        if !self.size_mismatch.is_empty() {
            println!("  size mismatches: {}", self.size_mismatch.len());
            for s in self.size_mismatch.iter().take(20) {
                println!("    {s}");
            }
        }
        if !self.no_golden.is_empty() {
            println!("  not in golden: {}", self.no_golden.len());
            for s in self.no_golden.iter().take(20) {
                println!("    {s}");
            }
        }
    }
}

/// The paths a golden TexGen output has for stitched textures: everything under `textures\`
/// except billboards (`terrain\lodgen`, `DynDOLOD\LOD`).
pub(crate) fn golden_files(golden: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let root = golden.join("textures");
    let mut stack = vec![root.clone()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dds")) {
                let rel = p.strip_prefix(golden).unwrap().to_string_lossy().to_ascii_lowercase();
                if !rel.starts_with("textures\\terrain\\lodgen") && !rel.starts_with("textures\\dyndolod\\") {
                    out.push(rel);
                }
            }
        }
    }
    out.sort();
    out
}

