//! What is done before the players get there, so that a row of the map that
//! comes in has less left to do: its files are read by another thread, and
//! its brand new chunks are built in the frames with nothing else to load.
//!
//! The original does neither: its streamer thread starts when the row is
//! asked for.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use pz_jobs::files::Ahead;

use super::PlayerPos;
use crate::java::fastfloor;
use crate::map_files::{header_name, lotpack_name};
use crate::meta_grid::IsoMetaGrid;
use crate::save::chunk_file::chunk_path;

/// How many rows past the map's edge have their saved chunks read, and are
/// built if they are brand new.
const ROWS: i32 = 2;

/// How many chunks from the map's edge a cell's file is read.
const CELL_REACH: i32 = 12;

/// Where a player is and where to.
#[derive(Clone, Copy, PartialEq)]
struct Going {
    chunk: (i32, i32),
    /// Where the last step went: -1, 0 or 1 in each axis.
    to: (i32, i32),
}

/// See the module.
pub(super) struct LookAhead {
    files: Ahead,
    going: Vec<Option<Going>>,
    /// The cells and the chunks whose files were asked for.
    cells: HashSet<(i32, i32)>,
    chunks: HashSet<(i32, i32)>,
    /// Whether there may be something left to build for `going`.
    pub to_build: bool,
}

/// One of the eight directions of a step, `None` if there was none.
fn direction(p: &PlayerPos) -> Option<(i32, i32)> {
    let (dx, dy) = (p.x - p.last_x, p.y - p.last_y);
    let most = dx.abs().max(dy.abs());
    let sign = |d: f32| if d.abs() > most * 0.41 { d.signum() as i32 } else { 0 };
    (most > 0.0).then(|| (sign(dx), sign(dy)))
}

/// The file with a cell's chunks.
fn lotpack(meta: &IsoMetaGrid, cell: (i32, i32)) -> Option<&PathBuf> {
    let mf = *meta.info_headers.get(&header_name(cell.0, cell.1))?;
    meta.map_files.get(mf)?.info_file_names.get(&lotpack_name(cell.0, cell.1))
}

fn cell_of((wx, wy): (i32, i32)) -> (i32, i32) {
    (wx.div_euclid(32), wy.div_euclid(32))
}

impl LookAhead {
    pub fn new() -> io::Result<Self> {
        Ok(LookAhead {
            files: Ahead::new()?,
            going: Vec::new(),
            cells: HashSet::new(),
            chunks: HashSet::new(),
            to_build: false,
        })
    }

    /// Asks for the files the players come close to. `half` is how many
    /// chunks the map reaches from the one a player is in.
    pub fn follow(&mut self, players: &[Option<PlayerPos>], half: i32, meta: &IsoMetaGrid, save_dir: &Path) {
        self.going.resize(players.len(), None);
        let mut moved = false;
        for (was, p) in self.going.iter_mut().zip(players) {
            let now = p.as_ref().map(|p| Going {
                chunk: (fastfloor(p.x / 8.0), fastfloor(p.y / 8.0)),
                to: direction(p).or(was.map(|w| w.to)).unwrap_or((0, 0)),
            });
            moved |= now != *was;
            *was = now;
        }
        if !moved {
            return;
        }
        self.to_build = true;
        let (cells, chunks) = (&mut self.cells, &mut self.chunks);
        let going = &self.going;
        let within = |(x, y): (i32, i32), reach: i32| {
            going.iter().flatten().any(|g| (x - g.chunk.0).abs() <= reach && (y - g.chunk.1).abs() <= reach)
        };
        // Those left behind are read again if somebody comes back: the
        // system may have forgotten them.
        chunks.retain(|&c| within(c, half + ROWS));
        let reach = half + CELL_REACH;
        cells.retain(|&(x, y)| {
            going.iter().flatten().any(|g| {
                let (low, high) = (cell_of((g.chunk.0 - reach, g.chunk.1 - reach)), cell_of((g.chunk.0 + reach, g.chunk.1 + reach)));
                (low.0..=high.0).contains(&x) && (low.1..=high.1).contains(&y)
            })
        });
        for g in going.iter().flatten() {
            let (x, y) = g.chunk;
            let (low, high) = (cell_of((x - reach, y - reach)), cell_of((x + reach, y + reach)));
            for cell in (low.0..=high.0).flat_map(|x| (low.1..=high.1).map(move |y| (x, y))) {
                if cells.insert(cell) {
                    if let Some(path) = lotpack(meta, cell) {
                        self.files.read(path.clone());
                    }
                }
            }
            let far = half + ROWS;
            for (dx, dy) in (-far..=far).flat_map(|dx| (-far..=far).map(move |dy| (dx, dy))) {
                let chunk = (x + dx, y + dy);
                if dx.abs().max(dy.abs()) > half && meta.is_valid_chunk(chunk.0, chunk.1) && chunks.insert(chunk) {
                    self.files.read(chunk_path(save_dir, chunk.0, chunk.1));
                }
            }
        }
    }

    /// Whether the file at `path` is on its way.
    pub fn is_reading(&self, path: &Path) -> bool {
        self.files.is_reading(path)
    }

    /// Whether the cell of a chunk is on its way.
    fn is_reading_cell(&self, chunk: (i32, i32), meta: &IsoMetaGrid) -> bool {
        lotpack(meta, cell_of(chunk)).is_some_and(|p| self.files.is_reading(p))
    }

    /// The next chunk to build where the players go: the closest to the
    /// map's edge first, and to the middle of it. `have` says whether a
    /// chunk is somewhere already, or in the disk.
    pub fn next(
        &mut self,
        half: i32,
        meta: &IsoMetaGrid,
        save_dir: &Path,
        mut have: impl FnMut((i32, i32), &Path) -> bool,
    ) -> Option<(i32, i32)> {
        if !self.to_build {
            return None;
        }
        let mut reading = false;
        for row in half + 1..=half + ROWS {
            for g in self.going.iter().flatten() {
                let ((x, y), (sx, sy)) = (g.chunk, g.to);
                for i in 0..=2 * half {
                    // 0, 1, -1, 2, -2...
                    let along = if i % 2 == 0 { -(i / 2) } else { i / 2 + 1 };
                    let sides = [(sx != 0, (x + sx * row, y + along)), (sy != 0, (x + along, y + sy * row))];
                    for (goes, chunk) in sides {
                        if !goes || !meta.is_valid_chunk(chunk.0, chunk.1) {
                            continue;
                        }
                        let path = chunk_path(save_dir, chunk.0, chunk.1);
                        if self.files.is_reading(&path) || self.is_reading_cell(chunk, meta) {
                            reading = true;
                        } else if !have(chunk, &path) {
                            return Some(chunk);
                        }
                    }
                }
            }
        }
        self.to_build = reading;
        None
    }
}
