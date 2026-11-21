//! Object LOD texture atlas layout, ported from xEdit's `TwbBinPacker` and `wbBuildAtlas`
//! (`Core\wbLOD.pas`, MPL): where each LOD texture lands in the atlas, and the atlas map LODGen
//! reads. Which textures go in is decided by the caller; pixels are composed elsewhere.

/// Sort key for xEdit's case-insensitive `TStringList` order. Plain lower-case ordinal order; it
/// reproduces the golden atlas maps' line order (Delphi uses `AnsiCompareText`, which may order
/// some symbols differently).
pub fn collation_key(s: &str) -> String {
    s.to_lowercase()
}

/// One block for the packer.
#[derive(Debug, Clone, Copy)]
struct BinBlock {
    index: usize,
    w: u32,
    h: u32,
    x: u32,
    y: u32,
}

#[derive(Default)]
struct Node {
    used: bool,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    right: Option<Box<Node>>,
    down: Option<Box<Node>>,
}

/// `TwbBinPacker.FindNode`: depth-first, right before down; returns the path to the free node.
fn find_path(n: &Node, w: u32, h: u32, path: &mut Vec<bool>) -> bool {
    if n.used {
        for (down, child) in [(false, &n.right), (true, &n.down)] {
            if let Some(c) = child.as_deref() {
                path.push(down);
                if find_path(c, w, h, path) {
                    return true;
                }
                path.pop();
            }
        }
        false
    } else {
        w <= n.w && h <= n.h
    }
}

fn node_at<'a>(mut n: &'a mut Node, path: &[bool]) -> &'a mut Node {
    for &down in path {
        n = if down { n.down.as_deref_mut().unwrap() } else { n.right.as_deref_mut().unwrap() };
    }
    n
}
/// `TwbBinPacker.Fit` (no padding): stable bubble sort by height, then width, descending (xLODGen
/// 4.1.5o; the public xEdit source sorts by the larger side), then each block goes into the first
/// free node (depth-first, right before down), which is split into a right and a down node.
fn fit(blocks: &mut [BinBlock], width: u32, height: u32) -> bool {
    // Tallest first, then widest; stable (the same order the former bubble sort gave).
    blocks.sort_by(|a, b| (b.h, b.w).cmp(&(a.h, a.w)));
    let mut root = Node { w: width, h: height, ..Default::default() };
    let mut path = Vec::new();
    for b in blocks.iter_mut() {
        path.clear();
        if find_path(&root, b.w, b.h, &mut path) {
            let n = node_at(&mut root, &path);
            n.used = true;
            n.down = Some(Box::new(Node { x: n.x, y: n.y + b.h, w: n.w, h: n.h - b.h, ..Default::default() }));
            n.right = Some(Box::new(Node { x: n.x + b.w, y: n.y, w: n.w - b.w, h: b.h, ..Default::default() }));
            b.x = n.x;
            b.y = n.y;
        } else {
            // The caller drops blocks and retries; the positions of a failed fit are not used.
            return false;
        }
    }
    true
}

/// One atlas texture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasPage {
    /// Game path, e.g. `textures\terrain\Tamriel\Objects\TamrielObjectsLOD.dds`.
    pub name: String,
    pub width: u32,
    pub height: u32,
}

/// Where one source texture lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtlasEntry {
    pub texture: String,
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
    pub page: usize,
}

#[derive(Debug, Clone, Default)]
pub struct AtlasLayout {
    pub pages: Vec<AtlasPage>,
    /// In texture-list order (the map's line order).
    pub entries: Vec<AtlasEntry>,
    /// Ready-made lines that point a source into a mini atlas (DynDOLOD's 10-column re-UV rows,
    /// `source  w  h  x  y  miniatlas  W  H  scaleU  scaleV`), with their source.
    pub mini_rows: Vec<(String, String)>,
    /// Per diffuse (lower-case key): RGB factors applied to its tile when the page is composed
    /// (far-LOD bake matching, see the CLI's `object_atlas_plan`).
    pub tones: std::collections::BTreeMap<String, [f32; 3]>,
}

impl AtlasLayout {
    /// The atlas map text LODGen reads (`source  w  h  x  y  atlas  atlasW  atlasH`); with mini
    /// rows, all lines sorted by source (as DynDOLOD's map).
    pub fn map_text(&self) -> String {
        let mut lines: Vec<(String, String)> = self
            .entries
            .iter()
            .map(|e| {
                let p = &self.pages[e.page];
                (collation_key(&e.texture), format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}", e.texture, e.width, e.height, e.x, e.y, p.name, p.width, p.height))
            })
            .collect();
        if !self.mini_rows.is_empty() {
            lines.extend(self.mini_rows.iter().map(|(k, l)| (collation_key(k), l.clone())));
            lines.sort_by(|a, b| a.0.cmp(&b.0));
        }
        lines.into_iter().map(|(_, l)| l + "\r\n").collect()
    }
}

/// `wbBuildAtlas` layout: textures (in list order, with their sizes) packed onto `width` x
/// `height` pages. Blocks that do not fit are taken off the end and go to the next page. Pages
/// are cropped to the power of two covering their tiles. The first page is `<base>.dds`, further
/// ones `<base>01.dds`, `<base>02.dds`, ... (xLODGen 4.1.5o naming). A texture larger than a
/// page is left out of the result: every entry returned has a page.
pub fn layout(textures: &[(String, u32, u32)], width: u32, height: u32, base: &str) -> AtlasLayout {
    let mut out = AtlasLayout { pages: Vec::new(), mini_rows: Vec::new(), tones: Default::default(), entries: textures.iter().map(|(t, w, h)| AtlasEntry { texture: t.clone(), width: *w, height: *h, x: 0, y: 0, page: usize::MAX }).collect() };
    let mut blocks: Vec<BinBlock> = textures.iter().enumerate().map(|(i, (_, w, h))| BinBlock { index: i, w: *w, h: *h, x: 0, y: 0 }).collect();
    let mut num = 0usize;
    while !blocks.is_empty() {
        let mut rest: Vec<BinBlock> = Vec::new();
        // Blocks whose total area exceeds the page never fit: drop them (smallest first, the
        // order the retry loop below drops them in) without trying, so a page costs a few fits
        // instead of one per dropped block.
        blocks.sort_by(|a, b| (b.h, b.w).cmp(&(a.h, a.w)));
        let page_area = u64::from(width) * u64::from(height);
        let mut area: u64 = blocks.iter().map(|b| u64::from(b.w) * u64::from(b.h)).sum();
        while blocks.len() > 2 && area > page_area {
            let b = blocks.pop().unwrap();
            area -= u64::from(b.w) * u64::from(b.h);
            rest.push(b);
        }
        loop {
            if fit(&mut blocks, width, height) {
                break;
            }
            // xEdit gives up when two blocks do not fit one page; here the smaller one moves
            // on to the next page as well, and a single block larger than the page is left
            // out (its entry is removed below, so the map never names a missing page).
            match blocks.pop() {
                Some(b) if !blocks.is_empty() => rest.push(b),
                _ => break,
            }
        }
        if blocks.is_empty() {
            blocks = rest;
            continue;
        }
        let name = if num == 0 { format!("{base}.dds") } else { format!("{base}{num:02}.dds") };
        let (mut maxw, mut maxh) = (0, 0);
        for b in &blocks {
            maxw = maxw.max(b.x + b.w);
            maxh = maxh.max(b.y + b.h);
        }
        let pow2 = |v: u32| {
            let mut i = 1;
            while i < v {
                i *= 2;
            }
            i
        };
        let page = out.pages.len();
        out.pages.push(AtlasPage { name, width: pow2(maxw), height: pow2(maxh) });
        for b in &blocks {
            let e = &mut out.entries[b.index];
            e.x = b.x;
            e.y = b.y;
            e.page = page;
        }
        blocks = rest;
        num += 1;
    }
    out.entries.retain(|e| e.page != usize::MAX);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_and_spills() {
        let t: Vec<(String, u32, u32)> = vec![("a".into(), 1024, 1024), ("b".into(), 1024, 1024), ("c".into(), 512, 512), ("d".into(), 512, 512), ("e".into(), 1024, 1024), ("f".into(), 1024, 1024)];
        let l = layout(&t, 2048, 2048, "x");
        assert_eq!(l.pages[0], AtlasPage { name: "x.dds".into(), width: 2048, height: 2048 });
        assert_eq!(l.pages.len(), 2);
        assert_eq!(l.pages[1].name, "x01.dds");
        let a = l.entries.iter().find(|e| e.texture == "a").unwrap();
        assert_eq!((a.x, a.y, a.page), (0, 0, 0));
    }

    #[test]
    fn blocks_that_cannot_share_a_page_get_their_own_and_oversized_ones_are_left_out() {
        // Two page-sized tiles: one per page (the layout used to stop here and leave both
        // entries without a page, which `map_text` then indexed).
        let t: Vec<(String, u32, u32)> = vec![("a".into(), 2048, 2048), ("b".into(), 2048, 2048)];
        let l = layout(&t, 2048, 2048, "x");
        assert_eq!(l.pages.len(), 2);
        assert_eq!(l.entries.iter().map(|e| (e.texture.as_str(), e.page, e.x, e.y)).collect::<Vec<_>>(), [("a", 0, 0, 0), ("b", 1, 0, 0)]);
        assert_eq!(l.map_text().lines().count(), 2);
        // A tile larger than the page is dropped; the others are placed and the map is valid.
        let t: Vec<(String, u32, u32)> = vec![("big".into(), 4096, 4096), ("a".into(), 1024, 1024), ("b".into(), 1024, 1024), ("wide".into(), 4096, 16)];
        let l = layout(&t, 2048, 2048, "x");
        assert_eq!(l.entries.iter().map(|e| e.texture.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(l.entries.iter().all(|e| e.page < l.pages.len()));
        assert_eq!(l.pages, [AtlasPage { name: "x.dds".into(), width: 2048, height: 1024 }]);
        assert_eq!(l.map_text().lines().count(), 2);
        // Nothing fits: no pages, no entries, an empty map.
        let l = layout(&[("big".to_string(), 4096, 4096)], 2048, 2048, "x");
        assert!(l.pages.is_empty() && l.entries.is_empty() && l.map_text().is_empty());
    }
}

#[cfg(test)]
mod layout_equivalence {
    use super::*;

    /// The layout before the area pre-check, sort and early exit (2026-10-24), for comparison.
    fn old_fit(blocks: &mut [BinBlock], width: u32, height: u32) -> bool {
        let mut changed = true;
        while changed {
            changed = false;
            for i in 0..blocks.len().saturating_sub(1) {
                if (blocks[i].h, blocks[i].w) < (blocks[i + 1].h, blocks[i + 1].w) {
                    blocks.swap(i, i + 1);
                    changed = true;
                }
            }
        }
        let mut root = Node { w: width, h: height, ..Default::default() };
        let mut ok = true;
        let mut path = Vec::new();
        for b in blocks.iter_mut() {
            path.clear();
            if find_path(&root, b.w, b.h, &mut path) {
                let n = node_at(&mut root, &path);
                n.used = true;
                n.down = Some(Box::new(Node { x: n.x, y: n.y + b.h, w: n.w, h: n.h - b.h, ..Default::default() }));
                n.right = Some(Box::new(Node { x: n.x + b.w, y: n.y, w: n.w - b.w, h: b.h, ..Default::default() }));
                b.x = n.x;
                b.y = n.y;
            } else {
                ok = false;
            }
        }
        ok
    }

    fn old_layout(textures: &[(String, u32, u32)], width: u32, height: u32) -> Vec<(usize, u32, u32)> {
        let mut out = vec![(usize::MAX, 0, 0); textures.len()];
        let mut blocks: Vec<BinBlock> = textures.iter().enumerate().map(|(i, (_, w, h))| BinBlock { index: i, w: *w, h: *h, x: 0, y: 0 }).collect();
        let mut page = 0;
        while !blocks.is_empty() {
            let mut rest = Vec::new();
            loop {
                if old_fit(&mut blocks, width, height) {
                    break;
                }
                if blocks.len() > 2 {
                    rest.push(blocks.pop().unwrap());
                } else {
                    return out;
                }
            }
            for b in &blocks {
                out[b.index] = (page, b.x, b.y);
            }
            blocks = rest;
            page += 1;
        }
        out
    }

    #[test]
    fn same_layout_as_before() {
        let mut s = 0x1234_5678u64;
        let mut rnd = |n: u32| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s % u64::from(n)) as u32
        };
        for case in 0..40 {
            let n = 5 + rnd(300) as usize;
            let t: Vec<(String, u32, u32)> = (0..n).map(|i| (format!("t{i}"), 16 << rnd(6), 16 << rnd(6))).collect();
            let page = if case % 2 == 0 { 1024 } else { 2048 };
            let new = layout(&t, page, page, "x");
            let old = old_layout(&t, page, page);
            for (i, e) in new.entries.iter().enumerate() {
                let k = t.iter().position(|x| x.0 == e.texture).unwrap();
                assert_eq!((e.page, e.x, e.y), old[k], "case {case} entry {i}");
            }
            assert_eq!(new.entries.len(), old.iter().filter(|o| o.0 != usize::MAX).count());
        }
    }
}
