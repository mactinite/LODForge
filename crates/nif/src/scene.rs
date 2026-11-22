//! The node walk every mesh consumer shares, and the transform type they compose with.
//!
//! A NIF's shapes hang in a tree of nodes. Each consumer flattens that tree its own way (TexGen's
//! billboards draw every child of a switch node, generated LOD models only the first, tree models
//! the first that has geometry; some skip hidden nodes, some do not). [`walk`] is the one guarded
//! traversal, and a [`WalkPolicy`] says which way: the differences are spelled out as fields, and
//! the policy each consumer uses is a constant here, next to the others.
//!
//! The walk validates what it follows: child references past the end of the block list are
//! ignored, a node met again on the way down from the root (a cycle of child references in a
//! damaged file) is not entered, and nesting stops at [`MAX_NODE_DEPTH`].

use std::collections::HashSet;

use crate::flags::AV_HIDDEN;
use crate::{Block, Nif, Node, Transform, TriShape};

/// Deepest node nesting the scene walkers follow. Shipped models stay far below it; a file whose
/// child references form a cycle would otherwise recurse until the stack overflows.
pub const MAX_NODE_DEPTH: usize = 256;

/// NIF node transform (`v' = R v * s + t`, R row-major), composed child-under-parent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Xf {
    pub r: [[f32; 3]; 3],
    pub s: f32,
    pub t: [f32; 3],
}

impl Xf {
    pub const IDENTITY: Xf = Xf { r: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], s: 1.0, t: [0.0; 3] };

    pub fn of(t: &Transform) -> Xf {
        Xf { r: t.rotation, s: t.scale, t: t.translation }
    }

    pub fn rot(&self, v: [f32; 3]) -> [f32; 3] {
        let r = &self.r;
        [r[0][0] * v[0] + r[0][1] * v[1] + r[0][2] * v[2], r[1][0] * v[0] + r[1][1] * v[1] + r[1][2] * v[2], r[2][0] * v[0] + r[2][1] * v[1] + r[2][2] * v[2]]
    }

    pub fn point(&self, v: [f32; 3]) -> [f32; 3] {
        let p = self.rot(v);
        [p[0] * self.s + self.t[0], p[1] * self.s + self.t[1], p[2] * self.s + self.t[2]]
    }

    /// The child's local transform `self` placed under `parent`.
    pub fn then(&self, parent: &Xf) -> Xf {
        let mut r = [[0.0f32; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = (0..3).map(|k| parent.r[i][k] * self.r[k][j]).sum();
            }
        }
        Xf { r, s: self.s * parent.s, t: parent.point(self.t) }
    }

    pub fn is_finite(&self) -> bool {
        self.s.is_finite() && self.t.iter().all(|v| v.is_finite()) && self.r.iter().flatten().all(|v| v.is_finite())
    }

    pub fn is_identity(&self) -> bool {
        *self == Xf::IDENTITY
    }
}

/// Whether a node or shape name marks an editor marker (`EditorMarker`, any case, anywhere in the
/// name).
pub fn is_marker_name(name: Option<&str>) -> bool {
    name.is_some_and(|n| n.to_ascii_lowercase().contains("editormarker"))
}

/// Where a walk starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Roots {
    /// Block 0, whatever the footer says.
    Block0,
    /// The footer's first root (block 0 when the footer has none or names -1).
    FirstFooter,
    /// Every root of the footer, in order.
    AllFooter,
}

/// Which children of a NiSwitchNode are followed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchChildren {
    /// All of them, as for any node.
    All,
    /// The first child that is not -1, whatever it is.
    First,
    /// The first child (not -1) under which the walk finds a shape with triangles; none when no
    /// child has one. Only meaningful with [`Guard::Path`].
    FirstWithGeometry,
}

/// What keeps the walk finite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    /// A node is not entered while it is on the path from the root (a cycle), nor below
    /// [`MAX_NODE_DEPTH`] nodes; a block reached twice along different paths is visited twice.
    Path,
    /// Every block (node, shape or other) is visited once per walk, the first time it is
    /// reached; there is no depth limit.
    Once,
}

/// How a consumer flattens the node tree: every point on which the walkers differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalkPolicy {
    pub roots: Roots,
    /// A root that is a shape is visited (else a walk whose root is not a node visits nothing).
    pub root_shape: bool,
    /// Nodes with the hidden flag are not entered.
    pub skip_hidden_nodes: bool,
    /// Nodes named as editor markers ([`is_marker_name`]) are not entered.
    pub skip_marker_nodes: bool,
    pub switch: SwitchChildren,
    /// The switch rule applies to a root that is a NiSwitchNode too (else all its children are
    /// followed).
    pub switch_at_root: bool,
    /// Shapes below [`MAX_NODE_DEPTH`] nodes are left out as nodes there are ([`Guard::Path`]).
    pub depth_limits_shapes: bool,
    pub guard: Guard,
}

impl WalkPolicy {
    /// `lodforge-texgen` (`Scene::from_nif`, TexGen's `LoadScene`): from block 0, which must be
    /// a node; hidden nodes skipped, marker nodes not (marker *shapes* are the caller's test);
    /// every child of a switch node; the depth limit applies to shapes as well.
    pub const BILLBOARD: WalkPolicy = WalkPolicy { roots: Roots::Block0, root_shape: false, skip_hidden_nodes: true, skip_marker_nodes: false, switch: SwitchChildren::All, switch_at_root: false, depth_limits_shapes: true, guard: Guard::Path };

    /// `lodforge-lodmodel` (`collect`): from the footer's first root, node or shape; hidden and
    /// marker nodes skipped; the first child of a switch node only (the root's too); shapes of a
    /// node at the depth limit are still taken.
    pub const LOD_MODEL: WalkPolicy = WalkPolicy { roots: Roots::FirstFooter, root_shape: true, skip_hidden_nodes: true, skip_marker_nodes: true, switch: SwitchChildren::First, switch_at_root: true, depth_limits_shapes: false, guard: Guard::Path };

    /// `lodforge-treemodel` (`collect`, after TreeLODGen's `Split.SourceShapes`): from block 0,
    /// which must be a node; no node is skipped for being hidden or a marker; a switch node below
    /// the root gives its first child with geometry; the depth limit applies to shapes as well.
    pub const TREE_MODEL: WalkPolicy = WalkPolicy { roots: Roots::Block0, root_shape: false, skip_hidden_nodes: false, skip_marker_nodes: false, switch: SwitchChildren::FirstWithGeometry, switch_at_root: false, depth_limits_shapes: true, guard: Guard::Path };

    /// What `lodforge-objlod`'s `mesh::import` does today (it has its own walk): every footer
    /// root in turn, node or shape; hidden nodes skipped; every child of a switch node; each
    /// block visited once.
    pub const OBJECT_LOD: WalkPolicy = WalkPolicy { roots: Roots::AllFooter, root_shape: true, skip_hidden_nodes: true, skip_marker_nodes: false, switch: SwitchChildren::All, switch_at_root: true, depth_limits_shapes: false, guard: Guard::Once };
}

struct Walker<'a> {
    nif: &'a Nif,
    policy: &'a WalkPolicy,
    /// The nodes from the root down to the block being visited.
    path: Vec<usize>,
    /// [`Guard::Once`]: the blocks reached so far.
    seen: HashSet<usize>,
}

/// Walks the node tree of `nif` as `policy` says.
///
/// `state` is whatever the caller carries down the tree (usually a transform): `enter` is called
/// for every node that is entered, with the node's index, the node, its parent's state and
/// whether it is a root, and returns the state for the node's children; `shape` is called for
/// every shape reached, with its index, its parent's state and whether it is itself a root.
/// Shapes come in file order of the tree (depth first, children in their stored order).
pub fn walk<T: Copy>(nif: &Nif, policy: &WalkPolicy, state: T, enter: &mut dyn FnMut(usize, &Node, &T, bool) -> T, shape: &mut dyn FnMut(usize, &TriShape, &T, bool)) {
    let mut w = Walker { nif, policy, path: Vec::new(), seen: HashSet::new() };
    let roots: Vec<usize> = match policy.roots {
        Roots::Block0 => vec![0],
        Roots::FirstFooter => vec![nif.roots.first().copied().flatten().unwrap_or(0) as usize],
        Roots::AllFooter => nif.roots.iter().flatten().map(|&r| r as usize).collect(),
    };
    for r in roots {
        w.visit(r, &state, true, enter, shape);
    }
}

impl Walker<'_> {
    /// Whether the node `idx` may be entered ([`Guard::Path`]).
    fn node_on_path_ok(&self, idx: usize) -> bool {
        !(self.path.len() > MAX_NODE_DEPTH || self.path.contains(&idx))
    }

    fn shape_depth_ok(&self) -> bool {
        !(self.policy.guard == Guard::Path && self.policy.depth_limits_shapes && self.path.len() > MAX_NODE_DEPTH)
    }

    fn node_skipped(&self, n: &Node) -> bool {
        (self.policy.skip_hidden_nodes && n.av.flags & AV_HIDDEN != 0) || (self.policy.skip_marker_nodes && is_marker_name(n.av.net.name.as_deref()))
    }

    fn switch_rule(&self, idx: usize, is_root: bool) -> SwitchChildren {
        if self.policy.switch != SwitchChildren::All && (self.policy.switch_at_root || !is_root) && self.nif.block_type(idx) == "NiSwitchNode" { self.policy.switch } else { SwitchChildren::All }
    }

    fn visit<T: Copy>(&mut self, idx: usize, state: &T, is_root: bool, enter: &mut dyn FnMut(usize, &Node, &T, bool) -> T, shape: &mut dyn FnMut(usize, &TriShape, &T, bool)) {
        if self.policy.guard == Guard::Once && !self.seen.insert(idx) {
            return;
        }
        let nif = self.nif;
        match nif.blocks.get(idx) {
            Some(Block::Node(n)) => {
                if self.policy.guard == Guard::Path && !self.node_on_path_ok(idx) {
                    return;
                }
                if self.node_skipped(n) {
                    return;
                }
                let below = enter(idx, n, state, is_root);
                let rule = self.switch_rule(idx, is_root);
                self.path.push(idx);
                match rule {
                    SwitchChildren::All => {
                        for c in n.children.iter().flatten() {
                            self.visit(*c as usize, &below, false, enter, shape);
                        }
                    }
                    SwitchChildren::First => {
                        if let Some(c) = n.children.iter().flatten().next() {
                            self.visit(*c as usize, &below, false, enter, shape);
                        }
                    }
                    SwitchChildren::FirstWithGeometry => {
                        for c in n.children.iter().flatten() {
                            if self.has_geometry(*c as usize) {
                                self.visit(*c as usize, &below, false, enter, shape);
                                break;
                            }
                        }
                    }
                }
                self.path.pop();
            }
            Some(Block::TriShape(s)) => {
                if (is_root && !self.policy.root_shape) || !self.shape_depth_ok() {
                    return;
                }
                shape(idx, s, state, is_root);
            }
            _ => {}
        }
    }

    /// Whether a walk of `idx` (never a root) would reach a shape with triangles: the test of
    /// [`SwitchChildren::FirstWithGeometry`], by the same rules as [`Walker::visit`].
    fn has_geometry(&mut self, idx: usize) -> bool {
        let nif = self.nif;
        match nif.blocks.get(idx) {
            Some(Block::Node(n)) => {
                if !self.node_on_path_ok(idx) || self.node_skipped(n) {
                    return false;
                }
                let rule = self.switch_rule(idx, false);
                self.path.push(idx);
                let found = match rule {
                    SwitchChildren::First => n.children.iter().flatten().next().is_some_and(|c| self.has_geometry(*c as usize)),
                    // The first child with geometry is walked: there is one or there is none.
                    SwitchChildren::All | SwitchChildren::FirstWithGeometry => n.children.iter().flatten().any(|c| self.has_geometry(*c as usize)),
                };
                self.path.pop();
                found
            }
            Some(Block::TriShape(s)) => self.shape_depth_ok() && !s.triangles.is_empty(),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AvObject, ObjectNet};

    fn tri(name: &str, triangles: usize) -> Block {
        Block::TriShape(TriShape { av: AvObject { net: ObjectNet::named(name), ..Default::default() }, positions: vec![[0.0; 3]; 3], triangles: vec![[0, 1, 2]; triangles], ..Default::default() })
    }

    fn node(name: &str, flags: u32, children: &[i32]) -> Block {
        Block::Node(Node { av: AvObject { net: ObjectNet::named(name), flags, ..Default::default() }, children: children.iter().map(|&c| (c >= 0).then_some(c as u32)).collect(), ..Default::default() })
    }

    /// 0 root -> 1 switch [2 empty shape, 3, 4], 5 hidden [6], 7 marker node [8], back to 0, 99.
    fn model() -> Nif {
        let mut nif = Nif::new();
        let types = ["NiNode", "NiSwitchNode", "BSTriShape", "BSTriShape", "BSTriShape", "NiNode", "BSTriShape", "NiNode", "BSTriShape"];
        for b in [node("Root", 14, &[1, -1, 5, 7, 0, 99]), node("Switch", 14, &[-1, 2, 3, 4]), tri("Empty", 0), tri("One", 1), tri("Two", 2), node("Hidden", 15, &[6]), tri("UnderHidden", 1), node("EditorMarker", 14, &[8]), tri("UnderMarker", 1)] {
            nif.add_block(b);
        }
        nif.header.block_types = vec!["NiNode".into(), "NiSwitchNode".into(), "BSTriShape".into()];
        nif.header.block_type_index = types.iter().map(|t| nif.header.block_types.iter().position(|x| x == t).unwrap() as u16).collect();
        nif
    }

    fn shapes(nif: &Nif, policy: &WalkPolicy) -> Vec<usize> {
        let mut out = Vec::new();
        walk(nif, policy, (), &mut |_, _, _, _| (), &mut |i, _, _, _| out.push(i));
        out
    }

    #[test]
    fn each_policy_takes_its_own_branches() {
        let nif = model();
        // Every switch child; hidden nodes skipped, marker nodes not.
        assert_eq!(shapes(&nif, &WalkPolicy::BILLBOARD), [2, 3, 4, 8]);
        // The first switch child, whatever it holds; hidden and marker nodes skipped.
        assert_eq!(shapes(&nif, &WalkPolicy::LOD_MODEL), [2]);
        // The first switch child with geometry; nothing skipped.
        assert_eq!(shapes(&nif, &WalkPolicy::TREE_MODEL), [3, 6, 8]);
        assert_eq!(shapes(&nif, &WalkPolicy::OBJECT_LOD), [2, 3, 4, 8]);
    }

    #[test]
    fn roots_and_the_once_guard() {
        let mut nif = model();
        // The footer names the shape 3 and the root twice: a shape root counts where allowed,
        // and with the once guard nothing is visited twice.
        nif.roots = vec![Some(3), None, Some(0), Some(0)];
        assert_eq!(shapes(&nif, &WalkPolicy::LOD_MODEL), [3]);
        assert_eq!(shapes(&nif, &WalkPolicy::OBJECT_LOD), [3, 2, 4, 8]);
        assert_eq!(shapes(&nif, &WalkPolicy::BILLBOARD), [2, 3, 4, 8]);
        nif.roots = vec![None];
        assert_eq!(shapes(&nif, &WalkPolicy::LOD_MODEL), [2]);
        // A root that is not a node visits nothing unless shape roots count.
        let mut lone = Nif::new();
        lone.add_block(tri("Lone", 1));
        assert!(shapes(&lone, &WalkPolicy::BILLBOARD).is_empty());
        assert_eq!(shapes(&lone, &WalkPolicy::LOD_MODEL), [0]);
    }

    #[test]
    fn state_is_carried_down_and_roots_are_flagged() {
        let nif = model();
        let mut seen = Vec::new();
        walk(&nif, &WalkPolicy::BILLBOARD, 0u32, &mut |_, _, depth, is_root| if is_root { *depth } else { depth + 1 }, &mut |i, _, depth, is_root| seen.push((i, *depth, is_root)));
        assert_eq!(seen, [(2, 1, false), (3, 1, false), (4, 1, false), (8, 1, false)]);
    }

    #[test]
    fn transforms_compose_child_under_parent() {
        let parent = Xf { r: [[0.0, -1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]], s: 2.0, t: [10.0, 0.0, 0.0] };
        let child = Xf { t: [1.0, 0.0, 0.0], ..Xf::IDENTITY };
        let x = child.then(&parent);
        assert_eq!(x.point([0.0, 0.0, 0.0]), [10.0, 2.0, 0.0]);
        assert!(x.is_finite() && !x.is_identity() && Xf::IDENTITY.is_identity());
    }
}
