//! Texture access for the bake: decoded mip levels by path, shared by every model of a build.

use super::*;

/// One decoded mip level, RGBA8 as stored.
pub struct Tex {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) px: Vec<[u8; 4]>,
}

impl Tex {
    /// Bilinear, wrapping; 0..1 as stored (gamma space for colour).
    pub(crate) fn sample(&self, uv: Vec2) -> [f32; 4] {
        let x = uv.x * self.w as f32 - 0.5;
        let y = uv.y * self.h as f32 - 0.5;
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let wrap = |v: f32, n: u32| (v as i64).rem_euclid(n as i64) as usize;
        let (xa, xb) = (wrap(x0, self.w), wrap(x0 + 1.0, self.w));
        let (ya, yb) = (wrap(y0, self.h), wrap(y0 + 1.0, self.h));
        let w = self.w as usize;
        let p = |x: usize, y: usize| self.px[y * w + x];
        let (a, b, c, d) = (p(xa, ya), p(xb, ya), p(xa, yb), p(xb, yb));
        let mut o = [0.0; 4];
        for k in 0..4 {
            let f = |v: [u8; 4]| v[k] as f32 / 255.0;
            o[k] = (f(a) * (1.0 - fx) + f(b) * fx) * (1.0 - fy) + (f(c) * (1.0 - fx) + f(d) * fx) * fy;
        }
        o
    }
}

/// Texture access for the bake: a reader for Data-relative paths and a cache of decoded mip
/// levels shared by every model of a build (one rock texture serves many models).
pub struct Textures<'a> {
    pub(crate) read: &'a (dyn Fn(&str) -> Option<Vec<u8>> + Sync),
    pub(crate) exists: &'a (dyn Fn(&str) -> bool + Sync),
    /// Decoded levels by path and mip level (not by the width asked for: every width at or
    /// above a texture's own is its top level, which would be decoded and held once per width).
    pub(crate) cache: Mutex<HashMap<(String, u32), Option<Arc<Tex>>>>,
    /// Width and mip count of the textures read so far (`None`: missing or not a DDS).
    pub(crate) sizes: Mutex<HashMap<String, Option<(u32, u32)>>>,
}

/// The smallest mip level of a `width`-wide texture with `mip_count` levels that is at least
/// `want_w` wide (the top one if none is).
pub(crate) fn level_for(width: u32, mip_count: u32, want_w: u32) -> u32 {
    let mut level = 0;
    while level + 1 < mip_count && (width >> (level + 1)) >= want_w.max(1) {
        level += 1;
    }
    level
}

impl<'a> Textures<'a> {
    pub fn new(read: &'a (dyn Fn(&str) -> Option<Vec<u8>> + Sync), exists: &'a (dyn Fn(&str) -> bool + Sync)) -> Textures<'a> {
        Textures { read, exists, cache: Mutex::new(HashMap::new()), sizes: Mutex::new(HashMap::new()) }
    }

    /// The smallest mip level of `path` at least `want_w` wide (the top one if none is).
    pub(crate) fn get(&self, path: &str, want_w: u32) -> Option<Arc<Tex>> {
        // A texture seen before: its level is known without reading the file again.
        let known = self.sizes.lock().unwrap().get(path).copied();
        if let Some(size) = known {
            let (width, mip_count) = size?;
            if let Some(t) = self.cache.lock().unwrap().get(&(path.to_string(), level_for(width, mip_count, want_w))) {
                return t.clone();
            }
        }
        let loaded = (|| {
            let b = (self.read)(path)?;
            let info = lodforge_dds::parse(&b).ok()?;
            Some((b, info))
        })();
        let Some((b, info)) = loaded else {
            self.sizes.lock().unwrap().insert(path.to_string(), None);
            return None;
        };
        self.sizes.lock().unwrap().insert(path.to_string(), Some((info.width, info.mip_count)));
        let key = (path.to_string(), level_for(info.width, info.mip_count, want_w));
        if let Some(t) = self.cache.lock().unwrap().get(&key) {
            return t.clone();
        }
        let t = lodforge_dds::decode(&b, &info, key.1).ok().map(|img| Arc::new(Tex { w: img.width, h: img.height, px: img.rgba.chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect() }));
        self.cache.lock().unwrap().insert(key, t.clone());
        t
    }

    /// Drops the decoded textures (between worldspaces or when memory matters).
    pub fn clear(&self) {
        self.cache.lock().unwrap().clear();
        self.sizes.lock().unwrap().clear();
    }
}

/// A texture slot as a Data-relative lower-case path (`textures\...`), `None` when empty.
/// The normalisation every renderer uses ([`lodforge_nif::texture_path`]): folders before
/// `textures\` (`data\`, `SkyrimHD\build\PC\data\`) are dropped.
pub fn texture_path(slot: &str) -> Option<String> {
    let t = lodforge_nif::texture_path(slot.trim());
    (!t.is_empty()).then_some(t)
}

pub(crate) fn srgb_to_linear(v: f32) -> f32 {
    mips::srgb_to_linear(v.clamp(0.0, 1.0))
}

pub(crate) fn linear_to_srgb(v: f32) -> f32 {
    mips::linear_to_srgb(v.clamp(0.0, 1.0))
}
