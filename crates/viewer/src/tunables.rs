// SPDX-License-Identifier: GPL-3.0-only
// LODForge is free software under the GNU General Public License v3.0 only; see LICENSE.
// Third-party components and their notices: THIRD-PARTY-NOTICES.txt.
//! The viewer's own tunables in one place: window, camera feel, overlay colours and the default
//! plain lighting. Values the game or the runtime plugin defines (switch distances, runtime INI
//! defaults, record defaults) stay with the code that mirrors them.

/// Initial window size (logical pixels).
pub const WINDOW_SIZE: (f64, f64) = (1600.0, 960.0);
/// MSAA samples of the window (capped by what the adapter supports).
pub const WINDOW_MSAA: u32 = 4;
/// Sample counts every adapter renders to; anything else is rounded down to one of these.
pub const MSAA_COUNTS: [u32; 4] = [16, 8, 4, 1];

/// Free camera speed at start and its limits (game units per second).
pub const START_SPEED: f32 = 3000.0;
pub const SPEED_RANGE: (f32, f32) = (100.0, 100_000.0);
/// Speed factors with Shift / Ctrl held.
pub const FAST_FACTOR: f32 = 5.0;
pub const SLOW_FACTOR: f32 = 0.2;
/// Speed change per mouse wheel step.
pub const SPEED_WHEEL_STEP: f32 = 1.25;
/// Degrees turned per pixel of mouse movement.
pub const MOUSE_SENSITIVITY: f32 = 0.12;
/// Pitch stays inside +- this (degrees): straight up or down has no heading.
pub const PITCH_LIMIT: f32 = 89.0;
/// Near plane of the free camera (game units).
pub const NEAR_PLANE: f32 = 8.0;
/// Longest frame time the camera movement integrates (seconds).
pub const FRAME_DT_MAX: f32 = 0.25;

/// Overview zoom per mouse wheel step and the limits of its half height (game units).
pub const OVERVIEW_ZOOM_STEP: f32 = 1.15;
pub const OVERVIEW_HALF_HEIGHT_RANGE: (f32, f32) = (500.0, 5.0e6);
/// Fitting the overview to the world: scale and padding of the extent, padding of the depth range.
pub const OVERVIEW_FIT_SCALE: f32 = 1.05;
pub const OVERVIEW_FIT_PAD: f32 = 1000.0;
pub const OVERVIEW_Z_PAD: f32 = 5000.0;
/// Touchpad pixels that count as one wheel step.
pub const WHEEL_PIXELS_PER_STEP: f64 = 40.0;
/// Two left clicks within this many milliseconds are a double click.
pub const DOUBLE_CLICK_MS: u128 = 350;

/// "Fly to": how far behind and above the target the camera stops.
pub const FLY_TO_BACK: f32 = 2500.0;
pub const FLY_TO_UP: f32 = 1200.0;
/// Dropping the camera from the overview: how far south of and above the ground point.
pub const DROP_CAMERA_BACK: f32 = 3000.0;
pub const DROP_CAMERA_UP: f32 = 1500.0;

/// Loader events applied per frame.
pub const LOADER_EVENTS_PER_FRAME: usize = 256;
/// Issues listed in the issues panel.
pub const MAX_ISSUE_ROWS: usize = 2000;

/// Highlight of the selected shape (rgb, strength).
pub const SELECT_TINT: [f32; 4] = [1.0, 0.55, 0.1, 0.45];
/// Panel text colours (sRGB): missing files, errors, warnings.
pub const COLOR_MISSING: [u8; 3] = [255, 120, 120];
pub const COLOR_ERROR: [u8; 3] = [255, 110, 110];
pub const COLOR_WARNING: [u8; 3] = [255, 200, 90];
/// Overlay lines: the selection's vertex box, its stored multibound, and the alpha of block outlines.
pub const BOUNDS_COLOR: [u8; 4] = [255, 200, 40, 255];
pub const MULTIBOUND_COLOR: [u8; 4] = [80, 200, 255, 255];
pub const GRID_ALPHA: u8 = 220;

/// Plain viewer lighting (weather looks off): sun heading and elevation (degrees), ambient share,
/// and the clear colour behind the scene.
pub const SUN_AZIMUTH: f32 = 225.0;
pub const SUN_ELEVATION: f32 = 40.0;
pub const AMBIENT: f32 = 0.35;
pub const SKY_COLOR: [f32; 3] = [0.55, 0.68, 0.85];

/// Billboard size (width, height at scale 1) of a classic tree whose type the list lacks.
pub const UNKNOWN_TREE_SIZE: [f32; 2] = [256.0, 512.0];
/// Cell size of the checks' terrain height lookup (game units).
pub const HEIGHT_FIELD_CELL: f32 = 512.0;
