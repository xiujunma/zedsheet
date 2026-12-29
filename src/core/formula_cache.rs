//! Dirty-flagged formula value cache (review M1).
//!
//! Results are keyed by sheet name plus cell. A shared per-thread clock
//! records cell versions, per-sheet structural epochs, a names epoch, and
//! a volatile epoch. A cached result stays valid while every precedent it
//! recorded still has the same version — an edit to an unrelated cell does
//! not invalidate it. Volatile formulas (`NOW`, `TODAY`, `RANDARRAY`) and
//! formulas that read too many cells to track individually watch the
//! volatile epoch instead, so any edit refreshes them.
//!
//! The clock is thread-local rather than stored on `DataProxy` so a
//! cross-sheet `clone()` (how `find_sheet` resolves `Sheet2!A1`) and the
//! renderer's copy of a sheet observe the same invalidations. Cache
//! *entries* stay on each `DataProxy`. Undo snapshots therefore keep the
//! entries they were cloned with; after undo the clock has moved on, those
//! entries miss, and values recompute against the restored cells.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

/// Default ceiling for `SEQUENCE` / `RANDARRAY` / `MAKEARRAY` (review M2).
pub const DEFAULT_MAX_ARRAY_CELLS: usize = 20_000;
/// Hosts may raise the cap, but not past the previous hard limit.
pub const ABSOLUTE_MAX_ARRAY_CELLS: usize = 1_000_000;
/// Above this many precedent cells, track the formula coarsely.
const COARSE_CELL_LIMIT: usize = 4_096;

thread_local! {
    static CLOCK: RefCell<Clock> = RefCell::new(Clock::default());
    static DEP_STACK: RefCell<Vec<DepFrame>> = const { RefCell::new(Vec::new()) };
    static ARRAY_CAP: Cell<usize> = const { Cell::new(DEFAULT_MAX_ARRAY_CELLS) };
    static HOST_CAP: Cell<usize> = const { Cell::new(DEFAULT_MAX_ARRAY_CELLS) };
}

#[derive(Default)]
struct Clock {
    cells: HashMap<(String, usize, usize), u32>,
    sheets: HashMap<String, u32>,
    names: u32,
    volatile: u32,
}

fn sheet_key(sheet: &str) -> String {
    sheet.to_uppercase()
}

/// Cap used by `DataProxy::new` until a mount or `set_max_array_cells` changes it.
pub fn host_max_array_cells() -> usize {
    HOST_CAP.with(Cell::get)
}

pub fn set_host_max_array_cells(n: usize) {
    HOST_CAP.with(|c| c.set(clamp_array_cap(n)));
}

pub fn clamp_array_cap(n: usize) -> usize {
    n.clamp(1, ABSOLUTE_MAX_ARRAY_CELLS)
}

/// Install `cap` as the array-function limit for the current evaluation.
/// Returns the previous cap so the caller can restore it.
pub fn push_array_cap(cap: usize) -> usize {
    ARRAY_CAP.with(|c| c.replace(cap))
}

pub fn pop_array_cap(prev: usize) {
    ARRAY_CAP.with(|c| c.set(prev));
}

pub fn array_cell_cap() -> usize {
    ARRAY_CAP.with(Cell::get)
}

/// `true` when an `rows × cols` array fits in the active cap.
pub fn array_dims_ok(rows: usize, cols: usize) -> bool {
    let cap = array_cell_cap();
    rows > 0 && cols > 0 && rows <= cap && cols <= cap && rows.saturating_mul(cols) <= cap
}

/// Bump the version of one cell and the volatile epoch.
pub fn bump_cell(sheet: &str, row: usize, col: usize) {
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        let key = (sheet_key(sheet), row, col);
        let next = c.cells.get(&key).copied().unwrap_or(0).saturating_add(1);
        c.cells.insert(key, next);
        c.volatile = c.volatile.saturating_add(1);
    });
}

/// Bump one cell's version without touching the volatile epoch.
/// Spill rebuilds use this so formulas that *read* a spilled cell miss,
/// while a volatile spill does not immediately look stale.
pub fn bump_cell_value(sheet: &str, row: usize, col: usize) {
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        let key = (sheet_key(sheet), row, col);
        let next = c.cells.get(&key).copied().unwrap_or(0).saturating_add(1);
        c.cells.insert(key, next);
    });
}

/// Structural or visibility change: every formula that read this sheet misses.
pub fn bump_sheet(sheet: &str) {
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        let key = sheet_key(sheet);
        let next = c.sheets.get(&key).copied().unwrap_or(0).saturating_add(1);
        c.sheets.insert(key, next);
        c.volatile = c.volatile.saturating_add(1);
    });
}

/// Named-range definition change. Every cached formula records this epoch.
pub fn bump_names() {
    CLOCK.with(|c| {
        let mut c = c.borrow_mut();
        c.names = c.names.saturating_add(1);
        c.volatile = c.volatile.saturating_add(1);
    });
}

pub fn cell_version(sheet: &str, row: usize, col: usize) -> u32 {
    CLOCK.with(|c| {
        c.borrow()
            .cells
            .get(&(sheet_key(sheet), row, col))
            .copied()
            .unwrap_or(0)
    })
}

fn sheet_epoch(sheet: &str) -> u32 {
    CLOCK.with(|c| c.borrow().sheets.get(&sheet_key(sheet)).copied().unwrap_or(0))
}

fn names_epoch() -> u32 {
    CLOCK.with(|c| c.borrow().names)
}

fn volatile_epoch() -> u32 {
    CLOCK.with(|c| c.borrow().volatile)
}

/// Precedents collected while one formula evaluates.
#[derive(Clone, Debug)]
pub struct DepFrame {
    cells: HashSet<(String, usize, usize)>,
    sheets: HashSet<String>,
    volatile: bool,
    coarse: bool,
}

impl DepFrame {
    pub fn new(own_sheet: &str) -> Self {
        let mut sheets = HashSet::new();
        sheets.insert(sheet_key(own_sheet));
        Self {
            cells: HashSet::new(),
            sheets,
            volatile: false,
            coarse: false,
        }
    }

    pub fn note_cell(&mut self, sheet: &str, row: usize, col: usize) {
        if self.coarse {
            self.sheets.insert(sheet_key(sheet));
            return;
        }
        self.cells.insert((sheet_key(sheet), row, col));
        self.sheets.insert(sheet_key(sheet));
        if self.cells.len() > COARSE_CELL_LIMIT {
            self.coarse = true;
            self.cells.clear();
        }
    }

    pub fn note_volatile(&mut self) {
        self.volatile = true;
    }

    pub fn merge_frozen(&mut self, frozen: &FrozenDeps) {
        if frozen.volatile_epoch.is_some() {
            self.volatile = true;
        }
        for (sheet, _) in &frozen.sheets {
            self.sheets.insert(sheet.clone());
        }
        if self.coarse {
            return;
        }
        for (sheet, row, col, _) in &frozen.cells {
            self.note_cell(sheet, *row, *col);
        }
    }

    pub fn freeze(&self) -> FrozenDeps {
        FrozenDeps {
            cells: self
                .cells
                .iter()
                .map(|(sheet, row, col)| {
                    (
                        sheet.clone(),
                        *row,
                        *col,
                        cell_version(sheet, *row, *col),
                    )
                })
                .collect(),
            sheets: self
                .sheets
                .iter()
                .map(|sheet| (sheet.clone(), sheet_epoch(sheet)))
                .collect(),
            names_epoch: names_epoch(),
            volatile_epoch: if self.volatile || self.coarse {
                Some(volatile_epoch())
            } else {
                None
            },
        }
    }
}

/// Precedent versions captured when a formula result was stored.
#[derive(Clone, Debug, Default)]
pub struct FrozenDeps {
    pub cells: Vec<(String, usize, usize, u32)>,
    pub sheets: Vec<(String, u32)>,
    pub names_epoch: u32,
    pub volatile_epoch: Option<u32>,
}

impl FrozenDeps {
    pub fn is_fresh(&self) -> bool {
        if self.names_epoch != names_epoch() {
            return false;
        }
        if let Some(epoch) = self.volatile_epoch {
            if epoch != volatile_epoch() {
                return false;
            }
        }
        for (sheet, epoch) in &self.sheets {
            if sheet_epoch(sheet) != *epoch {
                return false;
            }
        }
        for (sheet, row, col, ver) in &self.cells {
            if cell_version(sheet, *row, *col) != *ver {
                return false;
            }
        }
        true
    }

    pub fn mentions_cell(&self, sheet: &str, row: usize, col: usize) -> bool {
        let sheet = sheet_key(sheet);
        self.cells
            .iter()
            .any(|(s, r, c, _)| s == &sheet && *r == row && *c == col)
    }
}

pub fn push_frame(own_sheet: &str) {
    DEP_STACK.with(|s| s.borrow_mut().push(DepFrame::new(own_sheet)));
}

pub fn pop_frame() -> DepFrame {
    DEP_STACK.with(|s| {
        s.borrow_mut()
            .pop()
            .unwrap_or_else(|| DepFrame::new(""))
    })
}

/// Record a cell read on the formula currently being evaluated, if any.
pub fn note_read(sheet: &str, row: usize, col: usize) {
    DEP_STACK.with(|s| {
        if let Some(frame) = s.borrow_mut().last_mut() {
            frame.note_cell(sheet, row, col);
        }
    });
}

pub fn note_volatile() {
    DEP_STACK.with(|s| {
        if let Some(frame) = s.borrow_mut().last_mut() {
            frame.note_volatile();
        }
    });
}

pub fn merge_into_parent(frozen: &FrozenDeps) {
    DEP_STACK.with(|s| {
        if let Some(frame) = s.borrow_mut().last_mut() {
            frame.merge_frozen(frozen);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame_reading(sheet: &str, cells: &[(usize, usize)]) -> FrozenDeps {
        let mut frame = DepFrame::new(sheet);
        for &(row, col) in cells {
            frame.note_cell(sheet, row, col);
        }
        frame.freeze()
    }

    #[test]
    fn unrelated_cell_edit_keeps_deps_fresh() {
        let sheet = "cache-fresh";
        bump_cell(sheet, 0, 0);
        let deps = frame_reading(sheet, &[(0, 0)]);
        assert!(deps.is_fresh());
        bump_cell(sheet, 3, 3);
        assert!(
            deps.is_fresh(),
            "an edit outside the precedent set must not invalidate"
        );
        bump_cell(sheet, 0, 0);
        assert!(!deps.is_fresh());
    }

    #[test]
    fn volatile_deps_miss_on_any_edit() {
        let sheet = "cache-volatile";
        let mut frame = DepFrame::new(sheet);
        frame.note_volatile();
        let volatile = frame.freeze();
        let stable = frame_reading(sheet, &[(0, 0)]);
        assert!(volatile.is_fresh());
        assert!(stable.is_fresh());
        bump_cell("cache-other", 1, 1);
        assert!(!volatile.is_fresh());
        assert!(stable.is_fresh());
    }

    #[test]
    fn sheet_epoch_invalidates_readers_of_that_sheet() {
        let sheet = "cache-struct";
        let deps = frame_reading(sheet, &[(0, 0)]);
        assert!(deps.is_fresh());
        bump_sheet(sheet);
        assert!(!deps.is_fresh());
    }

    #[test]
    fn names_epoch_invalidates_every_cached_formula() {
        let deps = frame_reading("cache-names", &[]);
        assert!(deps.is_fresh());
        bump_names();
        assert!(!deps.is_fresh());
    }

    #[test]
    fn array_cap_rejects_oversize_and_zero() {
        let prev = push_array_cap(100);
        assert!(array_dims_ok(10, 10));
        assert!(!array_dims_ok(101, 1));
        assert!(!array_dims_ok(0, 1));
        assert!(!array_dims_ok(50, 3));
        pop_array_cap(prev);
    }

    #[test]
    fn clamp_array_cap_stays_inside_bounds() {
        assert_eq!(clamp_array_cap(0), 1);
        assert_eq!(clamp_array_cap(20_000), 20_000);
        assert_eq!(clamp_array_cap(usize::MAX), ABSOLUTE_MAX_ARRAY_CELLS);
    }
}
