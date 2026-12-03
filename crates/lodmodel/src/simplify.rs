//! Step 3, simplify: all merged meshes through meshoptimizer, group by group, with the extent,
//! silhouette and shading checks deciding each group's error limit and triangle goal.

use super::*;

/// Simplifies all meshes together; returns per-mesh index lists (mesh-local) and what the passes
/// reported.
/// Per mesh: the simplified triangles (indices into the mesh's vertices) and the vertex
/// positions to write (the source's, moved where [`fit_outward`] pushed them).
pub(crate) fn simplify(meshes: &[Mesh], p: &LevelParams) -> (Vec<Vec<u32>>, Vec<Vec<[f32; 3]>>, Simplified) {
    // One vertex buffer across meshes. Vertices are never shared between meshes, so material
    // borders are attribute seams for meshoptimizer and stay in place.
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut attrs: Vec<f32> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut owner: Vec<u32> = Vec::new();
    let mut starts: Vec<u32> = Vec::new();
    for (mi, m) in meshes.iter().enumerate() {
        let base = positions.len() as u32;
        starts.push(base);
        // Exact duplicates (same position and attributes) become one vertex, else
        // meshoptimizer treats them as seams and will not collapse across them.
        let canon = weld_duplicates(m);
        for v in 0..m.positions.len() {
            positions.push(m.positions[v]);
            let n = m.normals.get(v).copied().unwrap_or([0.0, 0.0, 1.0]);
            let uv = m.uvs.get(v).copied().unwrap_or([0.0, 0.0]);
            attrs.extend_from_slice(&[n[0], n[1], n[2], uv[0], uv[1]]);
            owner.push(mi as u32);
        }
        indices.extend(m.triangles.iter().flat_map(|t| t.iter().map(|&i| base + canon[i as usize])));
    }
    // Glow shapes are set aside from the size test and get a group of their own below.
    let is_glow = |t: &[u32]| p.keep_glow && meshes[owner[t[0] as usize] as usize].glow;
    let glow: Vec<u32> = indices.chunks_exact(3).filter(|t| is_glow(t)).flatten().copied().collect();
    let plain: Vec<u32> = indices.chunks_exact(3).filter(|t| !is_glow(t)).flatten().copied().collect();
    // The weld is the same for every part test of this model.
    let parts = Parts::new(&positions);
    let mut indices = drop_small_parts(&parts, &positions, &plain, 2.0 * p.max_error);
    let glow_from = indices.len();
    indices.extend_from_slice(&glow);
    let extent = extent_locks(&parts, &positions, &indices, p.max_error);
    let weights = [p.normal_weight, p.normal_weight, p.normal_weight, p.uv_weight, p.uv_weight];
    // Vertices on a material border (coincident with a vertex of another mesh) keep the border
    // in permissive mode.
    let mut meshes_at: HashMap<[u32; 3], u32> = HashMap::new();
    for (v, pos) in positions.iter().enumerate() {
        let e = meshes_at.entry(pos.map(f32::to_bits)).or_insert(owner[v]);
        if *e != owner[v] {
            *e = u32::MAX;
        }
    }
    let locks: Vec<meshopt::SimplifyVertex> = positions
        .iter()
        .enumerate()
        .map(|(v, pos)| {
            let mut l = if meshes_at[&pos.map(f32::to_bits)] == u32::MAX { meshopt::SimplifyVertex::Protect } else { meshopt::SimplifyVertex::None };
            if extent[v] {
                l |= meshopt::SimplifyVertex::Lock;
            }
            l
        })
        .collect();
    let opts = if p.permissive { meshopt::SimplifyOptions::ErrorAbsolute | meshopt::SimplifyOptions::Permissive } else { meshopt::SimplifyOptions::ErrorAbsolute };
    let dbg = std::env::var_os("LODFORGE_LODMODEL_DEBUG").is_some();
    let per_owner = |idx: &[u32]| -> Vec<usize> {
        let mut c = vec![0usize; meshes.len()];
        for t in idx.chunks_exact(3) {
            c[owner[t[0] as usize] as usize] += 1;
        }
        c
    };
    if dbg {
        eprintln!("  after drop: {:?} tris per mesh, {} locked vertices", per_owner(&indices), extent.iter().filter(|&&b| b).count());
    }
    // Each group on its own: the goal (the triangle count the error pass may reach) doubles
    // while the result falls short of the group's box, since the locks pin the corner vertices
    // but meshoptimizer may still collapse a corner's neighbours into it until no triangle is
    // left there, and a thin end (a rope, a spike, a post) then vanishes for almost no quadric
    // error; the error limit halves while the silhouette check fails ([`coverage`]). The cap
    // never goes below the goal.
    let shade = p.shade_tol.is_finite();
    let check = p.fill_tol < 1.0 || p.loss_tol < 1.0 || shade;
    let normal = |v: u32| -> [f32; 3] {
        let a = &attrs[v as usize * 5..];
        [a[0], a[1], a[2]]
    };
    let mut groups = groups(&parts, &positions, &indices[..glow_from], p.max_error, check, dbg);
    if !glow.is_empty() {
        groups.push(Group { part: None, indices: glow, keep: true });
    }
    let mut moved = positions.clone();
    let mut out: Vec<u32> = Vec::new();
    let mut rep = Simplified { error: 0.0, error_limit: p.max_error, fill: 0.0, loss: 0.0, shade: 0.0 };
    // One group's passes, from the error limit `start`; `uncapped` leaves the triangle cap out (a
    // rerun for the cover check, whose smaller limit the cap pass would undo).
    let run = |g: &Group, start: f32, uncapped_run: bool, moved: &mut Vec<[f32; 3]>| -> Option<GroupResult> {
        let source = g.indices.len() / 3;
        if source == 0 {
            return None;
        }
        // A part of its own keeps at least a few triangles; the rest keeps the level's floor.
        let (floor, min_goal) = if g.part.is_some() { (4usize, 4usize) } else { (p.min_triangles, p.min_triangles) };
        let mut cap = if g.keep || uncapped_run { source } else { ((source as f32 * p.max_ratio).ceil() as usize).max(floor) };
        let box_in = extent_of(&positions, &g.indices);
        let frames = check.then(|| Frames::new(&positions, &g.indices, p.max_error / 16.0));
        let source_masks = frames.as_ref().map(|f| f.masks(&positions, &g.indices));
        let source_shaded = frames.as_ref().filter(|_| shade).map(|f| f.shaded(&positions, &normal, &g.indices));
        let shading = |pos: &[[f32; 3]], idx: &[u32]| match (&frames, &source_shaded) {
            (Some(f), Some(s)) => shade::shading_error(s, &f.shaded(pos, &normal, idx)),
            _ => 0.0,
        };
        let mut goal = min_goal.min(source);
        let mut max_error = if g.keep { p.min_error } else { start };
        let mut err = 0.0f32;
        let mut cov;
        let mut lit;
        let mut got;
        loop {
            got = meshopt::simplify_with_attributes_and_locks_decoder(&g.indices, &positions, &attrs, &weights, 5 * 4, &locks, goal * 3, max_error, opts, Some(&mut err));
            let uncapped = got.len() / 3;
            if uncapped > cap.max(goal) {
                got = meshopt::simplify_with_attributes_and_locks_decoder(&got, &positions, &attrs, &weights, 5 * 4, &locks, cap.max(goal) * 3, f32::MAX, opts, None);
            }
            let box_out = extent_of(&positions, &got);
            let lost = extent_lost(&box_in, &box_out, p.max_error);
            cov = match (&frames, &source_masks) {
                (Some(f), Some(s)) => coverage(s, &f.masks(&positions, &got)),
                _ => (0.0, 0.0),
            };
            lit = shading(&positions, &got);
            let bad_shape = cov.0 > p.fill_tol || cov.1 > p.loss_tol || lit > p.shade_tol;
            if dbg && (lost || bad_shape) {
                eprintln!("    group {:?} at goal {goal}, error {max_error}: {} triangles, extent {box_in:?} -> {box_out:?} lost {lost}, fill {:.2} loss {:.2} shade {lit:.3}", g.part, got.len() / 3, cov.0, cov.1);
            }
            // A lost end: more triangles (the collapse was almost free, a smaller limit rarely
            // helps). A changed silhouette or shading: a smaller error limit (rims and bars survive it),
            // down to `min_error` even when a halving repeats the last pass: the goal stopped
            // that pass below both limits, and a further halving can still bind.
            if lost && goal < source {
                goal = (goal * 2).min(source);
            } else if bad_shape && p.checked_cap && uncapped > cap.max(goal) {
                cap = (cap.max(goal) * 2).min(uncapped);
            } else if bad_shape && max_error > p.min_error {
                max_error = (max_error * 0.5).max(p.min_error);
            } else {
                break;
            }
        }
        if p.fit_outward && got.len() < g.indices.len() {
            let before: Vec<(u32, [f32; 3])> = got.iter().map(|&v| (v, moved[v as usize])).collect();
            // The fit keeps itself only where it brings the surface closer to the source; it
            // must also not merge what the silhouette check keeps apart.
            if fit_outward(&positions, &g.indices, &got, &extent, p.max_error, moved) {
                let fitted = match (&frames, &source_masks) {
                    (Some(f), Some(s)) => coverage(s, &f.masks(moved, &got)),
                    _ => cov,
                };
                let fitted_lit = shading(moved, &got);
                if fitted.0 > p.fill_tol.max(cov.0) || fitted_lit > p.shade_tol.max(lit) {
                    for (v, q) in before {
                        moved[v as usize] = q;
                    }
                } else {
                    cov = fitted;
                    lit = fitted_lit;
                }
            }
        }
        if dbg {
            eprintln!("  group {:?}: {source} -> {} triangles, error {err:.1} (limit {max_error}), fill {:.2} loss {:.2} shade {lit:.3}", g.part, got.len() / 3, cov.0, cov.1);
        }
        Some(GroupResult { indices: got, error: err, limit: max_error, cov, lit })
    };
    let mut results: Vec<Option<GroupResult>> = groups.iter().map(|g| run(g, p.max_error, false, &mut moved)).collect();
    // The cover check on the whole model: a group whose result no longer covers what it covered
    // (the back of a surface shows where the group's front did) is redone with half its error
    // limit and no triangle cap, down to `min_error`.
    if p.cover_tol < 1.0 {
        let all: Vec<u32> = groups.iter().flat_map(|g| g.indices.iter().copied()).collect();
        let frames = Frames::new(&positions, &all, p.max_error / 16.0);
        let lists: Vec<&[u32]> = groups.iter().map(|g| &g.indices[..]).collect();
        let source = frames.facing(&positions, &lists);
        let inside = inside(&source, p.max_error);
        loop {
            let got: Vec<&[u32]> = results.iter().map(|r| r.as_ref().map_or(&[][..], |r| &r.indices[..])).collect();
            let open = see_through(&source, &inside, &frames.facing(&moved, &got), groups.len());
            let mut again = false;
            for (k, g) in groups.iter().enumerate() {
                let Some(limit) = results[k].as_ref().map(|r| r.limit) else { continue };
                let (bad, shown) = open[k];
                if g.keep || limit <= p.min_error || bad < COVER_MIN_TEXELS || (bad as f32) < p.cover_tol * shown as f32 {
                    continue;
                }
                if dbg {
                    eprintln!("  group {:?}: {bad} of {shown} texels it covered show a back face at limit {limit}", g.part);
                }
                for &v in &g.indices {
                    moved[v as usize] = positions[v as usize];
                }
                results[k] = run(g, (limit * 0.5).max(p.min_error), true, &mut moved);
                again = true;
            }
            if !again {
                break;
            }
        }
    }
    for r in results.into_iter().flatten() {
        rep.shade = rep.shade.max(r.lit);
        rep.error = rep.error.max(r.error);
        rep.error_limit = rep.error_limit.min(r.limit);
        rep.fill = rep.fill.max(r.cov.0);
        rep.loss = rep.loss.max(r.cov.1);
        out.extend(r.indices);
    }
    let mut per: Vec<Vec<u32>> = vec![Vec::new(); meshes.len()];
    for t in out.chunks_exact(3) {
        let mi = owner[t[0] as usize] as usize;
        if !t.iter().all(|&i| owner[i as usize] as usize == mi) && dbg {
            eprintln!("mixed triangle {:?}", t.iter().map(|&i| owner[i as usize]).collect::<Vec<_>>());
        }
        if t.iter().all(|&i| owner[i as usize] as usize == mi) {
            per[mi].extend(t.iter().map(|&i| i - starts[mi]));
        }
    }
    let per_pos: Vec<Vec<[f32; 3]>> = meshes.iter().enumerate().map(|(mi, m)| moved[starts[mi] as usize..starts[mi] as usize + m.positions.len()].to_vec()).collect();
    (per, per_pos, rep)
}


/// Fewer texels than this showing a back face are not a hole (a texel at a moved outline).
pub(crate) const COVER_MIN_TEXELS: u32 = 12;

/// One group's simplified triangles and what its passes measured.
struct GroupResult {
    indices: Vec<u32>,
    error: f32,
    limit: f32,
    cov: (f32, f32),
    lit: f32,
}

/// What [`simplify`] reports besides the triangles.
pub(crate) struct Simplified {
    pub(crate) error: f32,
    pub(crate) error_limit: f32,
    pub(crate) fill: f32,
    pub(crate) loss: f32,
    pub(crate) shade: f32,
}

/// A simplification group: one connected part that is a visible share of the model, or the rest
/// of the model together.
pub(crate) struct Group {
    pub(crate) part: Option<u32>,
    pub(crate) indices: Vec<u32>,
    /// Glow shapes (`LevelParams::keep_glow`): no triangle cap, the smallest error limit.
    pub(crate) keep: bool,
}

/// Splits the triangles into groups: each connected part (triangles joined through shared or
/// coincident positions) whose own silhouette is at least [`PART_SHARE`] of the model's from
/// some direction gets a group of its own (a wheel, a gate leaf, a wall board: a small share of
/// the model's outline but all of its own, and the one whose error limit the silhouette check
/// should lower), and the rest (nails, rings, hinges, which vanish at any limit) forms one group,
/// first. Without the check, or with one part, everything is one group. Collapses never join
/// parts (an edge joins vertices of one part), so the groups simplify independently.
pub(crate) fn groups(parts: &Parts, positions: &[[f32; 3]], indices: &[u32], max_error: f32, check: bool, dbg: bool) -> Vec<Group> {
    let all = || vec![Group { part: None, indices: indices.to_vec(), keep: false }];
    if !check {
        return all();
    }
    let part_of = connected_parts(parts, positions, indices);
    let mut per_part: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for t in indices.chunks_exact(3) {
        per_part.entry(part_of[t[0] as usize]).or_default().extend_from_slice(t);
    }
    if per_part.len() <= 1 {
        return all();
    }
    let texel = max_error / 16.0;
    let whole = Frames::new(positions, indices, texel);
    let count = |m: &Vec<u16>| m.iter().map(|&v| usize::from(v)).sum::<usize>();
    let whole_counts: Vec<usize> = whole.masks(positions, indices).iter().map(count).collect();
    let mut rest = Vec::new();
    let mut out = Vec::new();
    for (part, idx) in per_part {
        let (lo, hi) = extent_of(positions, &idx);
        let diag = ((hi[0] - lo[0]).powi(2) + (hi[1] - lo[1]).powi(2) + (hi[2] - lo[2]).powi(2)).sqrt();
        // Blocks are the same size in every frame, so the counts compare across them.
        let significant = diag >= 4.0 * texel * BLOCK as f32 && {
            let f = Frames::new(positions, &idx, texel);
            f.masks(positions, &idx).iter().zip(&whole_counts).any(|(pm, &wc)| count(pm) as f32 >= PART_SHARE * wc as f32)
        };
        if dbg && significant {
            eprintln!("    part {part}: {} triangles, extent {:.0}..{:.0} {:.0}..{:.0} {:.0}..{:.0}", idx.len() / 3, lo[0], hi[0], lo[1], hi[1], lo[2], hi[2]);
        }
        if significant {
            out.push(Group { part: Some(part), indices: idx, keep: false });
        } else {
            rest.extend(idx);
        }
    }
    out.insert(0, Group { part: None, indices: rest, keep: false });
    out
}

/// For each vertex of a mesh, the first vertex with identical position and attributes.
pub(crate) fn weld_duplicates(m: &Mesh) -> Vec<u32> {
    let mut seen: HashMap<Vec<u32>, u32> = HashMap::new();
    (0..m.positions.len())
        .map(|v| {
            let mut k: Vec<u32> = m.positions[v].iter().map(|f| f.to_bits()).collect();
            k.extend(m.normals.get(v).into_iter().flatten().map(|f| f.to_bits()));
            k.extend(m.uvs.get(v).into_iter().flatten().map(|f| f.to_bits()));
            k.extend(m.tangents.get(v).into_iter().flatten().map(|f| f.to_bits()));
            k.extend(m.colors.get(v).map(|c| u32::from_le_bytes(*c)));
            *seen.entry(k).or_insert(v as u32)
        })
        .collect()
}
