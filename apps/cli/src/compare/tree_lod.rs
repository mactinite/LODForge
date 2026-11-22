//! Tree LOD comparison: the `.btt` reference reader shared by `tree-lod --golden` and
//! `e2e-compare`, and `tree-lod`'s comparison with a golden xLODGen output.

use std::path::Path;

use anyhow::Result;

use lodforge_treelod::TreeLod;

use super::find_ci;

/// One reference of a `.btt` file: its tree type and form id, and its position and scale as the
/// file stores them (`f32` bits; the rotation is left out, xEdit draws it at random).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BttRef {
    pub ty: i32,
    pub form_id: u32,
    pub pos: [u32; 3],
    pub scale: u32,
}

/// The references of a `.btt` file, in file order. A file cut short gives the references before
/// the cut.
pub(crate) fn read_btt(bytes: &[u8]) -> Vec<BttRef> {
    let u = |o: usize| bytes.get(o..o + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()));
    let mut out = Vec::new();
    let mut o = 4;
    'types: for _ in 0..u(0).unwrap_or(0) {
        let (Some(index), Some(count)) = (u(o), u(o + 4)) else { break };
        o += 8;
        for _ in 0..count {
            let (Some(x), Some(y), Some(z), Some(scale), Some(id)) = (u(o), u(o + 4), u(o + 8), u(o + 16), u(o + 20)) else { break 'types };
            out.push(BttRef { ty: index as i32, form_id: id, pos: [x, y, z], scale });
            o += 32;
        }
    }
    out
}

/// BTT references per type, sorted, with rotation dropped: (type, form id, x, y, z, scale) bits.
fn btt_refs(bytes: &[u8]) -> Vec<(i32, u32, [u32; 4])> {
    let mut out: Vec<(i32, u32, [u32; 4])> = read_btt(bytes).into_iter().map(|r| (r.ty, r.form_id, [r.pos[0], r.pos[1], r.pos[2], r.scale])).collect();
    out.sort_unstable();
    out
}

pub(crate) fn compare_golden(golden: &Path, t: &TreeLod, atlas: Option<&[u8]>) -> Result<()> {
    if let (Some(ours), Some(g)) = (atlas, find_ci(golden, &t.atlas_path())) {
        let gb = std::fs::read(g)?;
        let (gi, oi) = (lodforge_dds::parse(&gb)?, lodforge_dds::parse(ours)?);
        let (gd, od) = (lodforge_dds::decode(&gb, &gi, 0)?, lodforge_dds::decode(ours, &oi, 0)?);
        if (gd.width, gd.height) == (od.width, od.height) {
            use lodforge_terrain::image::{Image, compare};
            let m = compare(&Image::from_rgba8(gd.width, gd.height, &gd.rgba), &Image::from_rgba8(od.width, od.height, &od.rgba));
            println!("  golden atlas: {:?} {}x{}, PSNR {:.2} dB, MAE {:.2}", gi.format, gd.width, gd.height, m.psnr, m.mae);
        } else {
            println!("  golden atlas: {}x{} vs ours {}x{}", gd.width, gd.height, od.width, od.height);
        }
    }
    let ours_list = t.list_bytes();
    match find_ci(golden, &t.list_path()).map(std::fs::read).transpose()? {
        Some(g) if g == ours_list => println!("  golden LST: identical ({} types)", t.types.len()),
        Some(g) => {
            println!("  golden LST: differs ({} vs {} bytes)", ours_list.len(), g.len());
            for (i, (a, b)) in ours_list[4..].chunks(32).zip(g.get(4..).unwrap_or(&[]).chunks(32)).enumerate() {
                if a != b && a.len() == 32 && b.len() == 32 {
                    let f = |c: &[u8]| -> Vec<f32> { c[4..28].chunks(4).map(|x| f32::from_le_bytes(x.try_into().unwrap())).collect() };
                    println!("    entry {i}: ours idx {} {:?} golden idx {} {:?}", i32::from_le_bytes(a[..4].try_into().unwrap()), f(a), i32::from_le_bytes(b[..4].try_into().unwrap()), f(b));
                }
            }
        }
        None => println!("  golden LST: missing"),
    }
    let (mut same, mut differ, mut missing) = (0, 0, 0);
    let mut ours_paths = std::collections::HashSet::new();
    for b in &t.blocks {
        let rel = t.block_path(b, None);
        ours_paths.insert(rel.to_lowercase());
        let Some(g) = find_ci(golden, &rel) else {
            missing += 1;
            continue;
        };
        let (ours, theirs) = (btt_refs(&TreeLod::block_bytes(b)), btt_refs(&std::fs::read(g)?));
        if ours == theirs {
            same += 1;
        } else {
            if differ < 3 {
                let only_ours = ours.iter().filter(|r| !theirs.contains(r)).count();
                let only_theirs = theirs.iter().filter(|r| !ours.contains(r)).count();
                println!("    {rel}: {} vs {} refs, {only_ours} only ours, {only_theirs} only golden", ours.len(), theirs.len());
                let show = |r: &(i32, u32, [u32; 4])| format!("type {} ref {:08X} pos {:?} scale {}", r.0, r.1, [f32::from_bits(r.2[0]), f32::from_bits(r.2[1]), f32::from_bits(r.2[2])], f32::from_bits(r.2[3]));
                for r in ours.iter().filter(|r| !theirs.contains(r)).take(4) {
                    let g = theirs.iter().find(|g| g.1 == r.1);
                    println!("      ours   {}\n      golden {}", show(r), g.map(show).unwrap_or_default());
                }
                for r in theirs.iter().filter(|r| !ours.contains(r)).take(4) {
                    println!("      only golden {}", show(r));
                }
            }
            differ += 1;
        }
    }
    let trees_dir = find_ci(golden, &format!("meshes\\terrain\\{}\\trees", t.world));
    let extra = trees_dir
        .and_then(|d| std::fs::read_dir(d).ok())
        .map(|it| it.flatten().filter(|e| e.file_name().to_string_lossy().to_lowercase().ends_with(".btt") && !ours_paths.contains(&format!("meshes\\terrain\\{w}\\trees\\{}", e.file_name().to_string_lossy().to_lowercase(), w = t.world.to_lowercase()))).count())
        .unwrap_or(0);
    println!("  golden BTT (rotation ignored): {same} identical, {differ} differ, {missing} missing in golden, {extra} only in golden");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn btt_references_are_read_up_to_a_cut() {
        // Two types: one reference of type 3, two of type 7.
        let rec = |x: f32, id: u32| -> Vec<u8> { [x.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits(), 9.5f32.to_bits(), 1.5f32.to_bits(), id, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect() };
        let mut b: Vec<u8> = Vec::new();
        b.extend(2u32.to_le_bytes());
        b.extend(3u32.to_le_bytes());
        b.extend(1u32.to_le_bytes());
        b.extend(rec(1.0, 0x10));
        b.extend(7u32.to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.extend(rec(5.0, 0x30));
        b.extend(rec(4.0, 0x20));
        let refs = read_btt(&b);
        assert_eq!(refs.iter().map(|r| (r.ty, r.form_id)).collect::<Vec<_>>(), [(3, 0x10), (7, 0x30), (7, 0x20)]);
        assert_eq!(refs[0], BttRef { ty: 3, form_id: 0x10, pos: [1.0f32.to_bits(), 2.0f32.to_bits(), 3.0f32.to_bits()], scale: 1.5f32.to_bits() });
        // Sorted for the comparison: by type, then form id.
        assert_eq!(btt_refs(&b).iter().map(|r| r.1).collect::<Vec<_>>(), [0x10, 0x20, 0x30]);
        // Cut inside the last record (its form id), and inside a header: what came before.
        assert_eq!(read_btt(&b[..b.len() - 9]).len(), 2);
        assert_eq!(read_btt(&b[..4 + 8 + 32 + 4]).len(), 1);
        assert!(read_btt(&[]).is_empty() && read_btt(&0u32.to_le_bytes()).is_empty());
    }
}
