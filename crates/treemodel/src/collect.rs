//! Derived from TreeLODGen, Copyright (C) 2026 Clemus (GPL-3.0, commit dc4cc8a); ported to Rust and
//! modified for LODForge 2026-10-23. See THIRD-PARTY-NOTICES.txt part 1.7.
//!
//! Source shapes of a tree NIF (TreeLODGen `Split.SourceShapes`, `NifUtil.GlobalTransform`;
//! spec 2.1-2.2).
//!
//! Every triangle shape with triangles, as TreeLODGen takes them (no filtering of hidden shapes
//! or effect shaders: spec "port risks" 1), except that a switch node contributes its first child
//! with geometry only. Vanilla trees hold the
//! geometry twice, skinned for wind and static for distance; the static copy is used when its
//! triangles are at least half the skinned ones', else the skinned one (wind-only mods).
//! Transforms: every node between the shape and the root, the root's own transform left out (the
//! game replaces it with the reference's placement; Ulvenwald scales trees there).

use lodforge_nif::Nif;

use crate::xf::Xf;

#[derive(Debug, Clone)]
pub struct SourceShape {
    /// Block index of the shape.
    pub block: usize,
    pub name: String,
    /// Shape transform with its parents', without the root's.
    pub xf: Xf,
    pub skinned: bool,
    pub triangles: usize,
}

/// The shapes to build the LOD from, in file order. The node walk is
/// [`lodforge_nif::scene::WalkPolicy::TREE_MODEL`]: from block 0, no node skipped for being hidden
/// or a marker, and a switch node shows one child. That last point diverges from TreeLODGen,
/// which takes them all: vanilla trees keep a second, static copy of every shape there, and both
/// copies made the crown twice as dense. It is the first child with geometry: vanilla trees put
/// the skinned copy first, whose triangles live in the skin partitions and do not count here.
pub fn collect(nif: &Nif) -> Vec<SourceShape> {
    let mut all = Vec::new();
    lodforge_nif::scene::walk(
        nif,
        &lodforge_nif::scene::WalkPolicy::TREE_MODEL,
        Xf::IDENTITY,
        // The root's own transform is left out.
        &mut |_, node, parent, is_root| if is_root { *parent } else { Xf::of(&node.av.transform).then(parent) },
        &mut |idx, s, parent, _| {
            all.push(SourceShape {
                block: idx,
                name: s.av.net.name.clone().unwrap_or_default(),
                xf: Xf::of(&s.av.transform).then(parent),
                skinned: s.skin.is_some(),
                triangles: s.triangles.len(),
            })
        },
    );
    // A transform that is not finite places nothing.
    all.retain(|s| s.triangles > 0 && s.xf.is_finite());
    let tris = |skinned: bool| all.iter().filter(|s| s.skinned == skinned).map(|s| s.triangles).sum::<usize>();
    let (fixed, skinned) = (tris(false), tris(true));
    if fixed == 0 || skinned == 0 {
        return all;
    }
    let use_skinned = fixed * 2 < skinned;
    all.retain(|s| s.skinned == use_skinned);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodforge_nif::{Block, Node, TriShape};

    /// Child references that form a cycle (a damaged file) end the walk; the shapes on the way
    /// are still found, and one under a transform that is not finite is left out.
    #[test]
    fn cyclic_children_and_broken_transforms() {
        let tri = || TriShape { positions: vec![[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]], triangles: vec![[0, 1, 2]], ..Default::default() };
        let mut nif = Nif::new();
        nif.add_block(Block::Node(Node { children: vec![Some(1)], ..Default::default() }));
        nif.add_block(Block::Node(Node { children: vec![Some(2), Some(1), Some(0), Some(3), Some(50)], ..Default::default() }));
        nif.add_block(Block::TriShape(tri()));
        let mut broken = tri();
        broken.av.transform.scale = f32::NAN;
        nif.add_block(Block::TriShape(broken));
        let shapes = collect(&nif);
        assert!(!shapes.is_empty() && shapes.iter().all(|s| s.block == 2), "{shapes:?}");
    }
}
