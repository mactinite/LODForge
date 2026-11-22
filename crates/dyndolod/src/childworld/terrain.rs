//! Ground heights of a worldspace (land and water), for the floating-copy rule.

use std::collections::HashMap;

use lodforge_esp::{LoadOrder, Worldspace};

/// Ground heights of a worldspace: its winning LAND records (`Worldspace::land_by_cell`),
/// decoded per cell on first use and bilinear inside the cell's 33 x 33 grid, and its water
/// (the cell's XCLW, else the WRLD default; a one-byte CELL DATA means no water), where that
/// is higher: a model at the water surface does not float.
pub struct LandHeights<'a> {
    lo: &'a LoadOrder,
    world: &'a Worldspace,
    lands: HashMap<(i32, i32), lodforge_esp::LandRef>,
    default_water: Option<f32>,
    cache: std::cell::RefCell<HashMap<(i32, i32), Option<std::rc::Rc<Vec<f32>>>>>,
}

impl<'a> LandHeights<'a> {
    pub fn new(lo: &'a LoadOrder, world: &'a Worldspace) -> LandHeights<'a> {
        // WRLD DATA 0x08: no LOD water.
        let default_water = world.default_heights.filter(|_| world.flags & crate::occlusion::WORLD_NO_LOD_WATER == 0).map(|d| d.1);
        LandHeights { lo, world, lands: world.land_by_cell(), default_water, cache: Default::default() }
    }

    fn cell(&self, c: (i32, i32)) -> Option<std::rc::Rc<Vec<f32>>> {
        if let Some(h) = self.cache.borrow().get(&c) {
            return h.clone();
        }
        let h = self.lands.get(&c).and_then(|l| {
            let pl = self.lo.plugins.get(usize::from(l.plugin))?;
            let r = pl.record_at(l.offset).ok()?;
            pl.decode_land(&r).ok()?.heights.map(std::rc::Rc::new)
        });
        self.cache.borrow_mut().insert(c, h.clone());
        h
    }

    /// Terrain height under (x, y); `None` where the cell has no LAND.
    pub fn height_at(&self, x: f32, y: f32) -> Option<f32> {
        const GRID: usize = lodforge_esp::terrain::GRID;
        let (cx, cy) = ((x / 4096.0).floor() as i32, (y / 4096.0).floor() as i32);
        let h = self.cell((cx, cy))?;
        let gx = (x - cx as f32 * 4096.0) / 128.0;
        let gy = (y - cy as f32 * 4096.0) / 128.0;
        let (ix, iy) = (gx.floor().clamp(0.0, (GRID - 2) as f32), gy.floor().clamp(0.0, (GRID - 2) as f32));
        let (fx, fy) = ((gx - ix).clamp(0.0, 1.0), (gy - iy).clamp(0.0, 1.0));
        let (col, row) = (ix as usize, iy as usize);
        let at = |c: usize, r: usize| h[r * GRID + c];
        let south = at(col, row) * (1.0 - fx) + at(col + 1, row) * fx;
        let north = at(col, row + 1) * (1.0 - fx) + at(col + 1, row + 1) * fx;
        Some(south * (1.0 - fy) + north * fy)
    }

    /// Water height of the cell under (x, y), as the terrain export takes it.
    pub fn water_at(&self, x: f32, y: f32) -> Option<f32> {
        let cell = ((x / 4096.0).floor() as i32, (y / 4096.0).floor() as i32);
        if self.world.cell_flags.get(&cell).is_some_and(|f| f & lodforge_esp::CELL_SHORT_DATA != 0) {
            return None;
        }
        match self.world.cell_water.get(&cell) {
            Some(&h) if h.abs() < crate::occlusion::WATER_HEIGHT_LIMIT => Some(h),
            _ => self.default_water,
        }
    }

    /// The ground under (x, y): the terrain, or the water where that is higher.
    pub fn ground_at(&self, x: f32, y: f32) -> Option<f32> {
        let land = self.height_at(x, y)?;
        Some(self.water_at(x, y).map_or(land, |w| land.max(w)))
    }
}
