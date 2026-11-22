//! Comparison of LODForge output with reference output (golden xLODGen / TexGen / DynDOLOD
//! runs) and the investigation code built on it. Nothing here writes build output: the stage
//! modules call in for their `--golden` options, and `e2e-compare` is made of these parts.

use std::path::{Path, PathBuf};

use anyhow::Result;

pub mod bto;
pub mod e2e;
pub mod texgen;
pub mod tree_lod;

/// Case-insensitive path lookup under `root` (golden folders use the game's mixed case).
pub(crate) fn find_ci(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut cur = root.to_path_buf();
    for part in rel.split(['\\', '/']).filter(|s| !s.is_empty()) {
        let next = std::fs::read_dir(&cur).ok()?.filter_map(|e| e.ok()).find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part))?;
        cur = next.path();
    }
    Some(cur)
}

/// Writes an RGBA8 image as a PNG file.
pub(crate) fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    let f = std::fs::File::create(path)?;
    let mut e = png::Encoder::new(std::io::BufWriter::new(f), w, h);
    e.set_color(png::ColorType::Rgba);
    e.set_depth(png::BitDepth::Eight);
    e.write_header()?.write_image_data(rgba)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_found_whatever_their_case() {
        let root = std::env::temp_dir().join(format!("lodforge-find-ci-{}", std::process::id()));
        let dir = root.join("Meshes").join("Terrain").join("Tamriel");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Tamriel.LST"), b"x").unwrap();
        assert_eq!(find_ci(&root, r"meshes\terrain\tamriel\tamriel.lst"), Some(dir.join("Tamriel.LST")));
        assert_eq!(find_ci(&root, "meshes/terrain//TAMRIEL"), Some(dir.clone()));
        assert_eq!(find_ci(&root, r"meshes\terrain\nowhere"), None);
        assert_eq!(find_ci(&root, ""), Some(root.clone()));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
