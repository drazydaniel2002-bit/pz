//! Squares and other per-chunk data looked up by position.
//!
//! The original walks from a square to its neighbours by pointer; here every
//! step is a lookup, many millions a second in a city. The chunks loaded
//! around a player are a compact block, so a small table indexed by the low
//! bits of the chunk's coordinates finds one without hashing, and each chunk
//! level keeps its squares together in memory.

use std::collections::HashMap;

/// Chunks a side of the direct table: more than any chunk map is wide.
const NEAR: i32 = 64;

fn slot((wx, wy): (i32, i32)) -> usize {
    ((wx & (NEAR - 1)) + (wy & (NEAR - 1)) * NEAR) as usize
}

/// Values by chunk `(wx, wy)`, with the interface of a map.
#[derive(Clone, Debug)]
pub struct ChunkTable<C> {
    /// One past the entry of the chunk whose coordinates end in this slot's
    /// (0: none loaded).
    near: Vec<u32>,
    /// Entries of chunks whose slot another chunk has.
    far: HashMap<(i32, i32), u32>,
    entries: Vec<((i32, i32), C)>,
}

impl<C> Default for ChunkTable<C> {
    fn default() -> Self {
        ChunkTable { near: Vec::new(), far: HashMap::new(), entries: Vec::new() }
    }
}

impl<C: PartialEq> PartialEq for ChunkTable<C> {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

impl<C> ChunkTable<C> {
    fn find(&self, chunk: (i32, i32)) -> Option<usize> {
        let i = *self.near.get(slot(chunk))?;
        if i == 0 {
            return None;
        }
        let i = i as usize - 1;
        if self.entries[i].0 == chunk {
            return Some(i);
        }
        self.far.get(&chunk).map(|&i| i as usize)
    }

    pub fn get(&self, chunk: &(i32, i32)) -> Option<&C> {
        self.find(*chunk).map(|i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, chunk: &(i32, i32)) -> Option<&mut C> {
        self.find(*chunk).map(|i| &mut self.entries[i].1)
    }

    pub fn contains_key(&self, chunk: &(i32, i32)) -> bool {
        self.find(*chunk).is_some()
    }

    pub fn insert(&mut self, chunk: (i32, i32), value: C) -> Option<C> {
        if let Some(old) = self.get_mut(&chunk) {
            return Some(std::mem::replace(old, value));
        }
        if self.near.is_empty() {
            self.near = vec![0; (NEAR * NEAR) as usize];
        }
        let i = self.entries.len() as u32;
        self.entries.push((chunk, value));
        let near = &mut self.near[slot(chunk)];
        if *near == 0 {
            *near = i + 1;
        } else {
            self.far.insert(chunk, i);
        }
        None
    }

    /// The value of `chunk`, made by `new` when it has none.
    pub fn or_insert_with(&mut self, chunk: (i32, i32), new: impl FnOnce() -> C) -> &mut C {
        if !self.contains_key(&chunk) {
            self.insert(chunk, new());
        }
        let i = self.find(chunk).expect("just inserted");
        &mut self.entries[i].1
    }

    pub fn remove(&mut self, chunk: &(i32, i32)) -> Option<C> {
        let i = self.find(*chunk)?;
        // Out of the index first: its slot goes to another chunk that
        // wanted it.
        if self.far.remove(chunk).is_none() {
            let s = slot(*chunk);
            self.near[s] = 0;
            if let Some(&heir) = self.far.keys().find(|k| slot(**k) == s) {
                self.near[s] = self.far.remove(&heir).expect("just found") + 1;
            }
        }
        // Then the last entry takes its place.
        let last = self.entries.len() - 1;
        if i != last {
            let moved = self.entries[last].0;
            match self.far.get_mut(&moved) {
                Some(at) => *at = i as u32,
                None => self.near[slot(moved)] = i as u32 + 1,
            }
        }
        Some(self.entries.swap_remove(i).1)
    }

    pub fn clear(&mut self) {
        self.near.fill(0);
        self.far.clear();
        self.entries.clear();
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// In no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (&(i32, i32), &C)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&(i32, i32), &mut C)> {
        self.entries.iter_mut().map(|(k, v)| (&*k, v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &(i32, i32)> {
        self.entries.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = &C> {
        self.entries.iter().map(|(_, v)| v)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut C> {
        self.entries.iter_mut().map(|(_, v)| v)
    }
}

impl<C> std::ops::Index<&(i32, i32)> for ChunkTable<C> {
    type Output = C;
    fn index(&self, chunk: &(i32, i32)) -> &C {
        self.get(chunk).expect("a loaded chunk")
    }
}

/// No square at this index of a level.
const EMPTY: u8 = u8::MAX;

/// The squares of one chunk level, by index `x + y * 8`.
#[derive(Clone, Debug)]
pub struct GridLevel<T> {
    /// Where in `squares` each index is, or [`EMPTY`].
    at: [u8; 64],
    squares: Vec<T>,
    /// The index of each of `squares`.
    index: Vec<u8>,
    /// The owner's mark, e.g. which light its squares hold; back to 0 when
    /// a square is added or replaced.
    pub stamp: u64,
}

impl<T> Default for GridLevel<T> {
    fn default() -> Self {
        GridLevel { at: [EMPTY; 64], squares: Vec::new(), index: Vec::new(), stamp: 0 }
    }
}

impl<T> GridLevel<T> {
    pub fn get(&self, i: usize) -> Option<&T> {
        match self.at[i] {
            EMPTY => None,
            at => Some(&self.squares[at as usize]),
        }
    }

    pub fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        match self.at[i] {
            EMPTY => None,
            at => Some(&mut self.squares[at as usize]),
        }
    }

    fn insert(&mut self, i: usize, square: T) -> Option<T> {
        self.stamp = 0;
        if let Some(old) = self.get_mut(i) {
            return Some(std::mem::replace(old, square));
        }
        self.at[i] = self.squares.len() as u8;
        self.squares.push(square);
        self.index.push(i as u8);
        None
    }

    fn remove(&mut self, i: usize) -> Option<T> {
        let at = self.at[i];
        if at == EMPTY {
            return None;
        }
        self.at[i] = EMPTY;
        self.index.swap_remove(at as usize);
        if let Some(&moved) = self.index.get(at as usize) {
            self.at[moved as usize] = at;
        }
        Some(self.squares.swap_remove(at as usize))
    }

    /// The indices with a square, as bits.
    pub fn mask(&self) -> u64 {
        self.index.iter().fold(0, |m, &i| m | 1 << i)
    }

    /// The squares and their indices, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &T)> {
        self.index.iter().map(|&i| i as usize).zip(&self.squares)
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (usize, &mut T)> {
        self.index.iter().map(|&i| i as usize).zip(&mut self.squares)
    }

    pub fn is_empty(&self) -> bool {
        self.squares.is_empty()
    }

    /// Every index's square, in order.
    pub fn squares(&self) -> [Option<&T>; 64] {
        self.at.map(|at| match at {
            EMPTY => None,
            at => Some(&self.squares[at as usize]),
        })
    }
}

/// A chunk's levels, from `min` up.
#[derive(Clone, Debug)]
struct Column<T> {
    min: i32,
    levels: Vec<GridLevel<T>>,
}

impl<T> Column<T> {
    fn level(&self, z: i32) -> Option<&GridLevel<T>> {
        self.levels.get(usize::try_from(z - self.min).ok()?)
    }

    fn level_mut(&mut self, z: i32) -> Option<&mut GridLevel<T>> {
        self.levels.get_mut(usize::try_from(z - self.min).ok()?)
    }
}

/// Squares by position `(x, y, z)`, with the interface of a map.
#[derive(Clone, Debug)]
pub struct SquareGrid<T> {
    chunks: ChunkTable<Column<T>>,
    len: usize,
}

impl<T> Default for SquareGrid<T> {
    fn default() -> Self {
        SquareGrid { chunks: ChunkTable::default(), len: 0 }
    }
}

/// The chunk of square `(x, y)` and its index in a level.
fn place(x: i32, y: i32) -> ((i32, i32), usize) {
    ((x >> 3, y >> 3), ((x & 7) + (y & 7) * 8) as usize)
}

impl<T> SquareGrid<T> {
    pub fn get(&self, &(x, y, z): &(i32, i32, i32)) -> Option<&T> {
        let (chunk, i) = place(x, y);
        self.chunks.get(&chunk)?.level(z)?.get(i)
    }

    pub fn get_mut(&mut self, &(x, y, z): &(i32, i32, i32)) -> Option<&mut T> {
        let (chunk, i) = place(x, y);
        self.chunks.get_mut(&chunk)?.level_mut(z)?.get_mut(i)
    }

    pub fn contains_key(&self, pos: &(i32, i32, i32)) -> bool {
        self.get(pos).is_some()
    }

    pub fn insert(&mut self, (x, y, z): (i32, i32, i32), square: T) -> Option<T> {
        let (chunk, i) = place(x, y);
        let c = self.chunks.or_insert_with(chunk, || Column { min: z, levels: Vec::new() });
        if z < c.min {
            c.levels.splice(0..0, (z..c.min).map(|_| GridLevel::default()));
            c.min = z;
        }
        let l = (z - c.min) as usize;
        if l >= c.levels.len() {
            c.levels.resize_with(l + 1, GridLevel::default);
        }
        let old = c.levels[l].insert(i, square);
        self.len += usize::from(old.is_none());
        old
    }

    pub fn remove(&mut self, &(x, y, z): &(i32, i32, i32)) -> Option<T> {
        let (chunk, i) = place(x, y);
        let old = self.chunks.get_mut(&chunk)?.level_mut(z)?.remove(i);
        self.len -= usize::from(old.is_some());
        old
    }

    /// Drops every square of chunk `(wx, wy)`.
    pub fn remove_chunk(&mut self, wx: i32, wy: i32) {
        if let Some(c) = self.chunks.remove(&(wx, wy)) {
            self.len -= c.levels.iter().map(|l| l.squares.len()).sum::<usize>();
        }
    }

    /// Level `z` of chunk `(wx, wy)`; `None` when it has no squares there.
    pub fn level(&self, wx: i32, wy: i32, z: i32) -> Option<&GridLevel<T>> {
        self.chunks.get(&(wx, wy))?.level(z)
    }

    pub fn level_mut(&mut self, wx: i32, wy: i32, z: i32) -> Option<&mut GridLevel<T>> {
        self.chunks.get_mut(&(wx, wy))?.level_mut(z)
    }

    /// The positions of the squares of chunk `(wx, wy)`.
    pub fn chunk_keys(&self, wx: i32, wy: i32) -> impl Iterator<Item = (i32, i32, i32)> + '_ {
        self.chunks.get(&(wx, wy)).into_iter().flat_map(move |c| {
            (c.min..).zip(&c.levels).flat_map(move |(z, l)| {
                l.iter().map(move |(i, _)| (wx * 8 + (i as i32 & 7), wy * 8 + (i as i32 >> 3), z))
            })
        })
    }

    /// The chunk levels with squares, `(wx, wy, z)`, in no particular order.
    pub fn levels_mut(&mut self) -> impl Iterator<Item = ((i32, i32, i32), &mut GridLevel<T>)> {
        self.chunks.iter_mut().flat_map(|(&(wx, wy), c)| {
            let min = c.min;
            c.levels.iter_mut().enumerate().filter(|(_, l)| !l.is_empty()).map(move |(i, l)| ((wx, wy, min + i as i32), l))
        })
    }

    fn levels(&self) -> impl Iterator<Item = ((i32, i32, i32), &GridLevel<T>)> {
        self.chunks.iter().flat_map(|(&(wx, wy), c)| {
            c.levels.iter().enumerate().map(move |(i, l)| ((wx, wy, c.min + i as i32), l))
        })
    }

    /// The squares, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = ((i32, i32, i32), &T)> {
        self.levels().flat_map(|((wx, wy, z), l)| {
            l.iter().map(move |(i, sq)| ((wx * 8 + (i as i32 & 7), wy * 8 + (i as i32 >> 3), z), sq))
        })
    }

    pub fn keys(&self) -> impl Iterator<Item = (i32, i32, i32)> + '_ {
        self.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.iter().map(|(_, sq)| sq)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// A level that no square is at or above.
    pub fn top(&self) -> i32 {
        self.chunks.values().map(|c| c.min + c.levels.len() as i32).max().unwrap_or(0)
    }
}

impl<T> std::ops::Index<&(i32, i32, i32)> for SquareGrid<T> {
    type Output = T;
    fn index(&self, pos: &(i32, i32, i32)) -> &T {
        self.get(pos).expect("a loaded square")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The table and the grid answer as a map does, with chunks that want
    /// the same slot, negative coordinates and levels, whatever is added,
    /// replaced and removed.
    #[test]
    fn a_grid_is_a_map_of_squares() {
        let mut grid = SquareGrid::default();
        let mut map = BTreeMap::new();
        let mut seed = 7u32;
        let mut rand = |n: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            (seed >> 16) % n
        };
        for step in 0..20_000u32 {
            // Chunks 64 apart share a slot.
            let far = [0, 512, -512, 1024][rand(4) as usize];
            let pos = (rand(40) as i32 - 20 + far, rand(20) as i32 - 10, rand(6) as i32 - 2);
            match rand(10) {
                0 => {
                    let (wx, wy) = (pos.0 >> 3, pos.1 >> 3);
                    grid.remove_chunk(wx, wy);
                    map.retain(|&(x, y, _), _| (x >> 3, y >> 3) != (wx, wy));
                }
                1..=3 => assert_eq!(grid.remove(&pos), map.remove(&pos)),
                4..=8 => assert_eq!(grid.insert(pos, step), map.insert(pos, step)),
                _ => {
                    if let Some(v) = grid.get_mut(&pos) {
                        *v += 1;
                    }
                    if let Some(v) = map.get_mut(&pos) {
                        *v += 1;
                    }
                }
            }
            assert_eq!(grid.len(), map.len());
            assert_eq!(grid.get(&pos), map.get(&pos));
        }
        assert!(!map.is_empty());
        let (wx, wy) = map.keys().next().map(|&(x, y, _)| (x >> 3, y >> 3)).unwrap();
        let mut keys: Vec<_> = grid.chunk_keys(wx, wy).collect();
        keys.sort_unstable();
        assert!(keys.into_iter().eq(map.keys().copied().filter(|&(x, y, _)| (x >> 3, y >> 3) == (wx, wy))));
        assert_eq!(grid.iter().map(|(k, v)| (k, *v)).collect::<BTreeMap<_, _>>(), map);
        for (&(x, y, z), v) in &map {
            let l = grid.level(x >> 3, y >> 3, z).unwrap();
            let i = ((x & 7) + (y & 7) * 8) as usize;
            assert_eq!((l.squares()[i], l.mask() >> i & 1), (Some(v), 1));
        }
    }

    #[test]
    fn a_level_forgets_its_stamp_with_a_new_square() {
        let mut grid = SquareGrid::default();
        grid.insert((1, 1, 0), 'a');
        grid.level_mut(0, 0, 0).unwrap().stamp = 5;
        *grid.get_mut(&(1, 1, 0)).unwrap() = 'b';
        assert_eq!(grid.level(0, 0, 0).unwrap().stamp, 5);
        grid.insert((2, 1, 0), 'c');
        assert_eq!(grid.level(0, 0, 0).unwrap().stamp, 0);
    }
}
