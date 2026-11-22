// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! Instance files for the LODForge Runtime SKSE plugin: trees drawn as impostors
//! (`.trees.bin`), repeated statics drawn instanced instead of merged into `.bto`
//! (`.statics.bin`) and far grass (`.lfg`). The byte layout is specified in
//! `docs/runtime/instance-formats.md`; this crate is its reference writer and reader.

pub mod container;
pub mod dynlod;
pub mod format_header;
pub mod grass;
pub mod hash;
pub mod meshpack;
pub mod statics;
pub mod trees;

pub use container::{Common, WriteOptions};

/// Folder of the files, relative to `Data`.
pub const DATA_DIR: &str = r"SKSE\Plugins\LODForgeRuntime";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("truncated file")]
    Truncated,
    #[error("invalid file: {0}")]
    Invalid(&'static str),
    #[error("unsupported version {0}.{1}")]
    Version(u16, u16),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests;

/// Test evidence that a refactor leaves the written files alone: FNV-1a 64 of a file some test
/// wrote, checked against the digests of the same test at commit e809f80 (review wave 1).
/// `site` names the place in the tests; a site inside a loop has one digest per pass.
#[cfg(test)]
pub(crate) fn pin_bytes(site: u32, bytes: &[u8]) {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01B3);
    }
    let known: &[(u32, u64)] = &[
        (100, 0x8434EF1A8F6D6466),
        (3, 0xCE6C4DB524B757FE),
        (9, 0xC2E9CB01B70DBF3A),
        (8, 0xE5014F786B509802),
        (8, 0xF3E3A17914A9557C),
        (6, 0x0B1ADB049DCC9601),
        (5, 0x73AEA7178C433345),
        (5, 0x311B4695DB647C78),
        (2, 0xB1A0706052160116),
        (4, 0x01951D566D62B9E8),
        (7, 0x274432F8DEDE445D),
        (1, 0xB1A0706052160116),
        (1, 0xF4C3EC65FB8DEC97),
    ];
    assert!(known.contains(&(site, h)), "site {site}: the file differs from the pinned bytes ({h:#018X})");
}
