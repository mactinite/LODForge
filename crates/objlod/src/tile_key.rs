//! The key of an atlas tile, typed: the text the atlas map, the atlas plan and the mesh packs
//! use to name what a tile holds,
//!
//! ```text
//! diffuse[,normal[,glow]][=N|=o|=tNNN][*RUxRV][~ct|~cb]
//! ```
//!
//! - the sources: the diffuse alone (xLODGen) or `diffuse,normal[,glow]` (DynDOLOD), lower-case
//!   `textures\...` paths;
//! - `=N`: the tile of an alpha-tested shape whose threshold is not 128, N = threshold / 16
//!   ([`crate::atlas_map::AtlasMap::alpha_suffix`]); `=o`: a shape without alpha test, whose
//!   tile is written opaque; `=tNNN`: a shape alpha-testing at NNN, whose tile alpha is remapped
//!   so that NNN lands on 128 (the last two in mesh packs);
//! - `*RUxRV`: a repeat tile holding the texture RU x RV times ([`crate::tiling`]);
//! - `~ct` / `~cb`: the top (colour) or bottom (normal, specular) half of a complex grass
//!   texture.
//!
//! [`TileKey::parse`] reads a key the way the code that splits it by hand does (the half suffix
//! first, then the repeats by [`crate::tiling::split_key`], then the first `=`), and
//! `to_string` writes it back; every string round-trips unchanged.

use std::fmt;

/// The suffix of the top half of a complex grass texture.
pub const HALF_TOP: &str = "~ct";
/// The suffix of the bottom half of a complex grass texture.
pub const HALF_BOTTOM: &str = "~cb";

/// The `=...` part of a key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum AlphaTag {
    /// No `=` part: alpha test at the default threshold (128).
    #[default]
    Default,
    /// `=N`: alpha test at another threshold, N = threshold / 16.
    Level(u8),
    /// `=o`: no alpha test, the tile is opaque.
    Opaque,
    /// `=tNNN`: alpha test at NNN, the tile's alpha is remapped.
    Threshold(u8),
    /// Anything else after the `=`, kept as written.
    Other(String),
}

/// Which half of a complex grass texture a tile holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Half {
    Top,
    Bottom,
}

/// A parsed tile key (see the module doc).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileKey {
    /// The comma-separated sources as written: diffuse, normal, glow (one to three in practice).
    pub sources: Vec<String>,
    pub alpha: AlphaTag,
    /// `*RUxRV`.
    pub repeats: Option<(u32, u32)>,
    pub half: Option<Half>,
}

impl TileKey {
    /// The key of a texture set without suffixes: `diffuse`, `diffuse,normal` or
    /// `diffuse,normal,glow` (an empty glow is left out).
    pub fn of_sources(diffuse: &str, normal: Option<&str>, glow: Option<&str>) -> TileKey {
        let mut sources = vec![diffuse.to_string()];
        if let Some(n) = normal {
            sources.push(n.to_string());
            if let Some(g) = glow.filter(|g| !g.is_empty()) {
                sources.push(g.to_string());
            }
        }
        TileKey { sources, alpha: AlphaTag::Default, repeats: None, half: None }
    }

    pub fn with_alpha(mut self, alpha: AlphaTag) -> TileKey {
        self.alpha = alpha;
        self
    }

    pub fn with_repeats(mut self, repeats: Option<(u32, u32)>) -> TileKey {
        self.repeats = repeats;
        self
    }

    pub fn with_half(mut self, half: Option<Half>) -> TileKey {
        self.half = half;
        self
    }

    /// Parses a key; never fails (what does not fit the grammar stays in the sources or in
    /// [`AlphaTag::Other`], so `to_string` gives the input back).
    pub fn parse(key: &str) -> TileKey {
        let (rest, half) = match key.strip_suffix(HALF_BOTTOM) {
            Some(r) => (r, Some(Half::Bottom)),
            None => match key.strip_suffix(HALF_TOP) {
                Some(r) => (r, Some(Half::Top)),
                None => (key, None),
            },
        };
        let (rest, repeats) = match crate::tiling::split_key(rest) {
            // `*03x2` is read as 3 x 2 by the hand-written split, but would not be written back
            // the same: such a key keeps its text.
            (base, Some(r)) if crate::tiling::tiled_key(base, r) == rest => (base, Some(r)),
            _ => (rest, None),
        };
        let (sources, alpha) = match rest.split_once('=') {
            None => (rest, AlphaTag::Default),
            Some((s, tail)) => (s, AlphaTag::parse(tail)),
        };
        TileKey { sources: sources.split(',').map(str::to_string).collect(), alpha, repeats, half }
    }

    /// The diffuse texture (the first source).
    pub fn diffuse(&self) -> &str {
        self.sources.first().map(String::as_str).unwrap_or("")
    }

    /// The normal map named by the key, if it names one.
    pub fn normal(&self) -> Option<&str> {
        self.sources.get(1).map(String::as_str)
    }

    /// The glow map named by the key, if it names one.
    pub fn glow(&self) -> Option<&str> {
        self.sources.get(2).map(String::as_str)
    }

    /// The sources without any suffix: the key of the same textures at the default alpha.
    pub fn sources_key(&self) -> String {
        self.sources.join(",")
    }

    /// The key without the repeats and the half (what [`crate::tiling::split_key`] calls the
    /// base, minus a half suffix).
    pub fn base(&self) -> TileKey {
        TileKey { sources: self.sources.clone(), alpha: self.alpha.clone(), repeats: None, half: None }
    }

    /// The key has a third source: its tile is written with a glow slot (`<page>_g.dds`).
    pub fn has_glow_slot(&self) -> bool {
        self.sources.len() >= 3
    }

    /// The key names three non-empty sources: its tile belongs on the glow page.
    pub fn is_glow(&self) -> bool {
        self.sources.iter().filter(|p| !p.trim().is_empty()).count() >= 3
    }

    /// A repeat tile (`*RUxRV`).
    pub fn is_repeat_tile(&self) -> bool {
        self.repeats.is_some()
    }

    /// A tile whose alpha is not the source's as stored: written opaque (`=o`) or remapped to
    /// the page threshold (`=tNNN`).
    pub fn rewrites_alpha(&self) -> bool {
        matches!(self.alpha, AlphaTag::Opaque | AlphaTag::Threshold(_))
    }

    /// The bottom half of a complex grass texture: a tile of normal and specular data, not of
    /// colour, placed below its top half.
    pub fn is_bottom_half(&self) -> bool {
        self.half == Some(Half::Bottom)
    }
}

impl AlphaTag {
    /// The text after the `=`.
    fn parse(tail: &str) -> AlphaTag {
        if tail == "o" {
            return AlphaTag::Opaque;
        }
        if let Ok(n) = tail.parse::<u8>()
            && n.to_string() == tail
        {
            return AlphaTag::Level(n);
        }
        if let Some(t) = tail.strip_prefix('t')
            && let Ok(n) = t.parse::<u8>()
            && n.to_string() == t
        {
            return AlphaTag::Threshold(n);
        }
        AlphaTag::Other(tail.to_string())
    }
}

impl fmt::Display for AlphaTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AlphaTag::Default => Ok(()),
            AlphaTag::Level(n) => write!(f, "={n}"),
            AlphaTag::Opaque => f.write_str("=o"),
            AlphaTag::Threshold(n) => write!(f, "=t{n}"),
            AlphaTag::Other(s) => write!(f, "={s}"),
        }
    }
}

impl fmt::Display for TileKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sources.join(","))?;
        write!(f, "{}", self.alpha)?;
        if let Some((ru, rv)) = self.repeats {
            write!(f, "*{ru}x{rv}")?;
        }
        match self.half {
            Some(Half::Top) => f.write_str(HALF_TOP),
            Some(Half::Bottom) => f.write_str(HALF_BOTTOM),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: &str = "textures\\a.dds";
    const N: &str = "textures\\a_n.dds";
    const G: &str = "textures\\a_g.dds";

    #[test]
    fn every_form_round_trips() {
        let sources = [D.to_string(), format!("{D},{N}"), format!("{D},{N},{G}")];
        let alphas = ["", "=0", "=4", "=15", "=o", "=t1", "=t64", "=t254"];
        let repeats = ["", "*1x1", "*3x2", "*8x8"];
        let halves = ["", HALF_TOP, HALF_BOTTOM];
        let mut n = 0;
        for s in &sources {
            for a in alphas {
                for r in repeats {
                    for h in halves {
                        let text = format!("{s}{a}{r}{h}");
                        let key = TileKey::parse(&text);
                        assert_eq!(key.to_string(), text);
                        assert_eq!(TileKey::parse(&key.to_string()), key);
                        assert_eq!(key.sources_key(), *s);
                        assert_eq!(key.diffuse(), D);
                        assert_eq!(key.alpha == AlphaTag::Default, a.is_empty(), "{text}");
                        assert_eq!(key.repeats.is_some(), !r.is_empty(), "{text}");
                        assert_eq!(key.half.is_some(), !h.is_empty(), "{text}");
                        assert!(!matches!(key.alpha, AlphaTag::Other(_)), "{text}");
                        n += 1;
                    }
                }
            }
        }
        assert_eq!(n, 3 * 8 * 4 * 3);
    }

    #[test]
    fn parts() {
        let k = TileKey::parse("textures\\a.dds,textures\\a_n.dds=8*3x2");
        assert_eq!((k.diffuse(), k.normal(), k.glow()), (D, Some(N), None));
        assert_eq!((&k.alpha, k.repeats, k.half), (&AlphaTag::Level(8), Some((3, 2)), None));
        assert_eq!(k.base().to_string(), "textures\\a.dds,textures\\a_n.dds=8");
        // The same split the hand-written code makes.
        assert_eq!(crate::tiling::split_key(&k.to_string()), ("textures\\a.dds,textures\\a_n.dds=8", Some((3, 2))));
        let k = TileKey::parse("textures\\g.dds,textures\\g_n.dds=o~ct");
        assert_eq!((&k.alpha, k.half), (&AlphaTag::Opaque, Some(Half::Top)));
        assert!(k.rewrites_alpha() && !k.is_bottom_half());
        assert!(k.clone().with_half(Some(Half::Bottom)).is_bottom_half());
        assert_eq!(k.with_half(Some(Half::Bottom)).to_string(), "textures\\g.dds,textures\\g_n.dds=o~cb");
        let k = TileKey::parse("textures\\t.dds,textures\\t_n.dds=t64");
        assert_eq!(k.alpha, AlphaTag::Threshold(64));
        assert_eq!(TileKey::of_sources(D, Some(N), Some("")).to_string(), format!("{D},{N}"));
        assert_eq!(TileKey::of_sources(D, Some(N), Some(G)).with_alpha(AlphaTag::Level(4)).with_repeats(Some((2, 1))).to_string(), format!("{D},{N},{G}=4*2x1"));
        assert_eq!(TileKey::of_sources(D, None, Some(G)).to_string(), D);
    }

    #[test]
    fn page_class_predicates() {
        // Glow: three non-empty sources, whatever the alpha suffix.
        assert!(TileKey::parse("a.dds,a_n.dds,a_g.dds").is_glow());
        assert!(TileKey::parse("a.dds,a_n.dds,a_g.dds=4").is_glow());
        assert!(!TileKey::parse("a.dds,a_n.dds").is_glow());
        assert!(!TileKey::parse("a.dds,a_n.dds=4").is_glow());
        // An empty third source still gives the written shape a glow slot, but not a glow tile.
        let k = TileKey::parse("a.dds,a_n.dds,");
        assert!(k.has_glow_slot() && !k.is_glow());
        assert!(TileKey::parse("a.dds,a_n.dds*4x2").is_repeat_tile());
        assert!(!TileKey::parse("a.dds,a_n.dds").is_repeat_tile());
        assert!(!TileKey::parse("a.dds,a_n.dds=4").rewrites_alpha());
        assert!(TileKey::parse("a.dds,a_n.dds=t200").rewrites_alpha());
    }

    #[test]
    fn text_outside_the_grammar_is_kept() {
        for text in ["", "a*b.dds", "a.dds=08", "a.dds=t300", "a.dds=tx", "a.dds=x=y", "a.dds*03x2", "a.dds*0x2", "a.dds,,,b", "a.dds~cx", "a.dds=o~ct~cb"] {
            assert_eq!(TileKey::parse(text).to_string(), text, "{text:?}");
        }
        assert_eq!(TileKey::parse("a.dds=08").alpha, AlphaTag::Other("08".into()));
        assert_eq!(TileKey::parse("a*b.dds").repeats, None);
        assert_eq!(TileKey::parse("a.dds*03x2").repeats, None);
    }
}
