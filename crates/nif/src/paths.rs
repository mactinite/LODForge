//! Asset paths as NIF files store them.

/// Where the Data-relative part of an asset path starts: the byte offset of the first whole
/// folder named `folder` (`"textures"`, `"meshes"`), at the start or right after a backslash.
/// `path` is lower case with backslashes. A folder that merely ends in the name is part of the
/// path: `xjkcowmeshes\...` and `mytextures\...` have no such folder, `data\textures\a.dds` starts
/// at 5.
pub fn data_folder_start(path: &str, folder: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(i) = path[from..].find(folder).map(|i| i + from) {
        let end = i + folder.len();
        if (i == 0 || path.as_bytes()[i - 1] == b'\\') && path.as_bytes().get(end) == Some(&b'\\') {
            return Some(i);
        }
        from = i + 1;
    }
    None
}

/// A texture-set entry as a Data-relative lower-case path with backslashes, from the
/// `textures\` folder on (a leading `data\` or `SkyrimHD\build\PC\data\` and the like is dropped;
/// a path without the folder gets the prefix). Empty for an empty slot.
pub fn texture_path(t: &str) -> String {
    let t = t.replace('/', "\\").to_ascii_lowercase();
    let t = t.trim_start_matches('\\');
    let t = match data_folder_start(t, "textures") {
        Some(p) => &t[p..],
        None => t,
    };
    if t.is_empty() || t.starts_with("textures\\") { t.to_string() } else { format!("textures\\{t}") }
}

