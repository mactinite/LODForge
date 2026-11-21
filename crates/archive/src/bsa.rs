//! Bethesda archive (BSA) reader for Skyrim LE (v104, zlib) and SE (v105, LZ4 frame).
//!
//! Layout: 36-byte header; folder records (v104: hash u64, count u32, offset u32; v105: hash u64,
//! count u32, pad u32, offset u64); per folder an optional bzstring name followed by file records
//! (hash u64, size u32, offset u32); then the file-name block (zstrings in file order).
//! File size bit 0x4000_0000 inverts the archive's default compression. With archive flag 0x100
//! each file's data starts with a bstring of its full path. Compressed data starts with the
//! uncompressed size (u32).

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use memmap2::Mmap;

use crate::{normalize, Error, Result};

const FLAG_DIR_NAMES: u32 = 0x1;
const FLAG_FILE_NAMES: u32 = 0x2;
const FLAG_COMPRESSED: u32 = 0x4;
const FLAG_EMBED_NAMES: u32 = 0x100;
const SIZE_TOGGLE_COMPRESSION: u32 = 0x4000_0000;
const SIZE_MASK: u32 = 0x3FFF_FFFF;
const HEADER_LEN: usize = 36;
const FILE_RECORD_LEN: usize = 16;
/// Most bytes reserved up front for a decompressed file: the size comes from the archive, and a
/// damaged one must not make the reader ask for gigabytes. Larger files grow as they are read.
const MAX_PREALLOCATION: usize = 64 << 20;

#[derive(Debug, Clone)]
pub struct BsaFile {
    /// Normalized path (lowercase, backslashes), e.g. `meshes\terrain\tamriel\objects\x.bto`.
    pub path: String,
    pub offset: u64,
    pub size: u32,
    pub compressed: bool,
}

pub struct Bsa {
    pub path: PathBuf,
    pub version: u32,
    pub flags: u32,
    pub files: Vec<BsaFile>,
    map: Mmap,
}

impl std::fmt::Debug for Bsa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Bsa({}, v{}, {} files)", self.path.display(), self.version, self.files.len())
    }
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

impl Bsa {
    pub fn open(path: &Path) -> Result<Bsa> {
        let file = File::open(path).map_err(|e| Error::Io { path: path.to_owned(), source: e })?;
        // SAFETY: archives are read-only inputs for the duration of a build.
        let map = unsafe { Mmap::map(&file) }.map_err(|e| Error::Io { path: path.to_owned(), source: e })?;
        let bad = |what: &'static str| Error::Malformed { path: path.to_owned(), what };
        let b: &[u8] = &map;
        if b.len() < HEADER_LEN || &b[0..4] != b"BSA\0" {
            return Err(bad("not a BSA"));
        }
        let version = u32_at(b, 4);
        if version != 104 && version != 105 {
            return Err(bad("unsupported BSA version"));
        }
        let header_size = u32_at(b, 8) as usize;
        let flags = u32_at(b, 12);
        let folder_count = u32_at(b, 16) as usize;
        let file_count = u32_at(b, 20) as usize;
        let folder_rec = if version == 105 { 24 } else { 16 };
        if flags & FLAG_FILE_NAMES == 0 {
            return Err(bad("archive has no file names"));
        }

        // The counts come from the file: every table must lie inside it before anything is
        // reserved or indexed.
        let folders_end = folder_count.checked_mul(folder_rec).and_then(|n| n.checked_add(header_size)).filter(|&end| end <= b.len()).ok_or_else(|| bad("truncated folder records"))?;
        if file_count.checked_mul(FILE_RECORD_LEN).is_none_or(|n| n > b.len()) {
            return Err(bad("truncated file records"));
        }
        let mut pos = folders_end;
        let mut folders = Vec::with_capacity(folder_count);
        let mut records: Vec<(usize, u32, u32)> = Vec::with_capacity(file_count); // (folder, size, offset)
        for fi in 0..folder_count {
            let count = u32_at(b, header_size + fi * folder_rec + 8) as usize;
            let name = if flags & FLAG_DIR_NAMES != 0 {
                let len = *b.get(pos).ok_or_else(|| bad("truncated folder name"))? as usize;
                let raw = b.get(pos + 1..pos + 1 + len).ok_or_else(|| bad("truncated folder name"))?;
                pos += 1 + len;
                let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                normalize(&String::from_utf8_lossy(&raw[..end]))
            } else {
                String::new()
            };
            folders.push(name);
            let records_end = count.checked_mul(FILE_RECORD_LEN).and_then(|n| n.checked_add(pos)).filter(|&end| end <= b.len()).ok_or_else(|| bad("truncated file records"))?;
            for k in 0..count {
                let r = pos + k * FILE_RECORD_LEN;
                records.push((fi, u32_at(b, r + 8), u32_at(b, r + 12)));
            }
            pos = records_end;
        }
        if records.len() != file_count {
            return Err(bad("file count mismatch"));
        }

        let default_compressed = flags & FLAG_COMPRESSED != 0;
        let mut files = Vec::with_capacity(file_count);
        for (folder, size, offset) in records {
            let end = b.get(pos..).and_then(|rest| rest.iter().position(|&c| c == 0)).ok_or_else(|| bad("truncated file names"))?;
            let name = String::from_utf8_lossy(&b[pos..pos + end]).to_ascii_lowercase();
            pos += end + 1;
            let dir = &folders[folder];
            let path = if dir.is_empty() || dir == "." { name } else { format!("{dir}\\{name}") };
            files.push(BsaFile {
                path,
                offset: u64::from(offset),
                size: size & SIZE_MASK,
                compressed: default_compressed != (size & SIZE_TOGGLE_COMPRESSION != 0),
            });
        }
        Ok(Bsa { path: path.to_owned(), version, flags, files, map })
    }

    /// Extracts one file's contents.
    pub fn read(&self, index: usize) -> Result<Vec<u8>> {
        let f = &self.files[index];
        let bad = |what: &'static str| Error::Malformed { path: self.path.clone(), what };
        let start = f.offset as usize;
        let mut data = start.checked_add(f.size as usize).and_then(|end| self.map.get(start..end)).ok_or_else(|| bad("file data out of range"))?;
        if self.flags & FLAG_EMBED_NAMES != 0 {
            let len = *data.first().ok_or_else(|| bad("missing embedded name"))? as usize;
            data = data.get(1 + len..).ok_or_else(|| bad("embedded name out of range"))?;
        }
        if !f.compressed {
            return Ok(data.to_vec());
        }
        if data.len() < 4 {
            return Err(bad("compressed file shorter than 4 bytes"));
        }
        let original = u32_at(data, 0) as usize;
        let mut out = Vec::with_capacity(original.min(MAX_PREALLOCATION));
        let res = if self.version == 105 {
            lz4_flex::frame::FrameDecoder::new(&data[4..]).read_to_end(&mut out)
        } else {
            flate2::read::ZlibDecoder::new(&data[4..]).read_to_end(&mut out)
        };
        res.map_err(|e| Error::Io { path: self.path.clone(), source: e })?;
        if out.len() != original {
            return Err(bad("decompressed size mismatch"));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A v105 archive with folder and file names, uncompressed: one folder with two files.
    fn archive() -> Vec<u8> {
        let folder = b"meshes\\test\0";
        let names: [&[u8]; 2] = [b"a.nif\0", b"b.nif\0"];
        let data: [&[u8]; 2] = [b"first", b"second!"];
        let names_len: usize = names.iter().map(|n| n.len()).sum();
        let data_start = HEADER_LEN + 24 + 1 + folder.len() + 2 * FILE_RECORD_LEN + names_len;
        let mut v = b"BSA\0".to_vec();
        for n in [105u32, HEADER_LEN as u32, FLAG_DIR_NAMES | FLAG_FILE_NAMES, 1, 2, folder.len() as u32, names_len as u32, 0] {
            v.extend(n.to_le_bytes());
        }
        // Folder record: hash, count, padding, offset.
        v.extend(0u64.to_le_bytes());
        v.extend(2u32.to_le_bytes());
        v.extend(0u32.to_le_bytes());
        v.extend(0u64.to_le_bytes());
        v.push(folder.len() as u8);
        v.extend(folder);
        let mut at = data_start;
        for d in data {
            v.extend(0u64.to_le_bytes());
            v.extend((d.len() as u32).to_le_bytes());
            v.extend((at as u32).to_le_bytes());
            at += d.len();
        }
        for n in names {
            v.extend(n);
        }
        for d in data {
            v.extend(d);
        }
        v
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lodforge-bsa-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_a_whole_archive() {
        let dir = scratch("whole");
        let path = dir.join("t.bsa");
        std::fs::write(&path, archive()).unwrap();
        let bsa = Bsa::open(&path).unwrap();
        assert_eq!(bsa.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["meshes\\test\\a.nif", "meshes\\test\\b.nif"]);
        assert_eq!(bsa.read(0).unwrap(), b"first");
        assert_eq!(bsa.read(1).unwrap(), b"second!");
        drop(bsa);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A damaged archive is an error, never a panic: cut short at every length, and with every
    /// header count and size field set to a huge value.
    #[test]
    fn damaged_archives_are_errors_not_panics() {
        let dir = scratch("damaged");
        let whole = archive();
        let mut cases: Vec<Vec<u8>> = (1..whole.len()).map(|n| whole[..n].to_vec()).collect();
        for field in [8usize, 16, 20, 44] {
            for value in [u32::MAX, 0x7FFF_FFFF, 1 << 20] {
                let mut v = whole.clone();
                v[field..field + 4].copy_from_slice(&value.to_le_bytes());
                cases.push(v);
            }
        }
        let mut opened = 0;
        for (k, bytes) in cases.iter().enumerate() {
            let path = dir.join(format!("{k}.bsa"));
            std::fs::write(&path, bytes).unwrap();
            if let Ok(bsa) = Bsa::open(&path) {
                opened += 1;
                for i in 0..bsa.files.len() {
                    let _ = bsa.read(i);
                }
            }
        }
        // Only cuts inside the file data leave a readable index.
        assert!(opened < cases.len());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A compressed file whose stored size claims 4 GB does not reserve it.
    #[test]
    fn a_huge_claimed_size_is_not_reserved() {
        let dir = scratch("size");
        let mut v = archive();
        v[12..16].copy_from_slice(&(FLAG_DIR_NAMES | FLAG_FILE_NAMES | FLAG_COMPRESSED).to_le_bytes());
        // The first file's data now starts with its "uncompressed size": make it u32::MAX.
        let start = v.len() - b"firstsecond!".len();
        v[start..start + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        let path = dir.join("t.bsa");
        std::fs::write(&path, v).unwrap();
        let bsa = Bsa::open(&path).unwrap();
        assert!(bsa.read(0).is_err());
        drop(bsa);
        let _ = std::fs::remove_dir_all(dir);
    }
}
