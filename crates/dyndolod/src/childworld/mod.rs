//! Child worldspace copies (`<plugin>&<id>_DynDOLOD_CHILD`): references of a child worldspace
//! (a walled city) copied into its parent so the parent's LOD shows them.
//!
//! Selection, as DynDOLOD 3 does it (golden: its debug log and `ChildworldCopies_<World>.txt`):
//! child worldspaces with a `Configs\DynDOLOD_SSE_childworld_<Child>.ini` section `[<Parent>]`
//! whose `ScanChild=1` (skipped when a `NoScanIfPluginExists` / `NoScanChildIfPluginExists`
//! plugin is loaded); every reference there except those whose base EditorID contains an
//! `IgnoreChildEDID<Preset>` entry, those initially disabled through their enable parents, those listed as the child side of a known pair in
//! `DynDOLOD_SSE_ChildworldMatches.txt`, duplicates inside the child and twins of a parent
//! reference (see [`ref_key`]). Whether a copy gets LOD at all is the export's rule resolution.
//!
//! Duplicates and twins (golden Ultra run, skyrim-cs-base 2026-10-22; derived from the debug log,
//! no reverse engineering): DynDOLOD keys every reference as
//! `<model>_<x/100>_<y/100>_<z/100>_<scale %>` (rounded). Inside one child worldspace a later
//! reference with the key and rotation of an earlier one is dropped ("Duplicate reference ignored
//! for LOD ... adds same model at same position, rotation and scale": Haelga's Bunkhouse
//! `FE063817` duplicates JKs Skyrim `13000EAA` in Riften). A child reference whose key equals a
//! parent reference's is a twin and not copied (Pawned Prawn `FE07E800` / Tamriel `FE07E80A`,
//! 9 units apart; JKs Skyrim `130147D2` / `13014D59`), but each parent reference takes at most
//! one child twin, and one taken by a known pair takes none (JK's Temple of the Divines
//! `FE0798F8` has the key of Tamriel `000F4FEE`, which `ChildworldMatches.txt` pairs with
//! Solitude's `000E73A4`, and is copied).


mod boxes;
mod config;
mod floating;
mod select;
mod terrain;

pub use boxes::*;
pub use config::*;
pub use floating::*;
pub use select::*;
pub use terrain::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    use lodforge_esp::Placement;

    #[test]
    fn ref_key_matches_the_debug_log() {
        let p = Placement { position: [171_620.0, -95_210.0, 11_080.0], scale: 1.0, has_scale: false, ..Default::default() };
        assert_eq!(ref_key(r"Meshes\Architecture\Riften\RTPawnedPrawn01.nif", &p), (r"architecture\riften\rtpawnedprawn01.nif".to_string(), [1716, -952, 111, 100]));
        let q = Placement { position: [23_550.0, -1_450.0, -2_650.0], scale: 0.3, has_scale: true, ..Default::default() };
        // Half way rounds to even, like Delphi's Round.
        assert_eq!(ref_key("architecture\\sovengarde\\sovngardestatue01.nif", &q).1, [236, -14, -26, 30]);
    }

    #[test]
    fn mod_world_ignore_lists_plugins_per_worldspace() {
        let m = ModWorldIgnore::parse("// ignore all references added by mod to worldspace\n// mod file name=worldspace name,worldspace name,...\nJKs Skyrim.esp=MarkarthWorld,SolitudeWorld,WindhelmWorld\nELFX - Exteriors.esp=WhiterunWorld, WindhelmWorld\n");
        let windhelm = m.plugins_for("WindhelmWorld");
        assert!(windhelm.contains("jks skyrim.esp") && windhelm.contains("elfx - exteriors.esp"));
        assert!(!m.plugins_for("RiftenWorld").contains("jks skyrim.esp"));
        // Defined by the listed plugin (its patch wins), or a master's reference it overrides.
        assert!(mod_world_ignored(&windhelm, "jks skyrim.esp", "jks candlehearth hall - jks skyrim patch.esp"));
        assert!(mod_world_ignored(&windhelm, "skyrim.esm", "jks skyrim.esp"));
        assert!(!mod_world_ignored(&windhelm, "skyrim.esm", "jk's candlehearth hall.esp"));
        assert!(!mod_world_ignored(&HashSet::new(), "jks skyrim.esp", "jks skyrim.esp"));
    }
}
