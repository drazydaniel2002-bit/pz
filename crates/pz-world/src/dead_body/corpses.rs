//! `IsoGridSquare.staticMovingObjects`: a square's corpses.
//!
//! Corpses rot and rise every frame and a city has a hundred thousand
//! squares, so each list says in which chunk it is when it is given a
//! corpse: [`super::update::update_bodies`] visits those chunks only.
use crate::save::visual::DeadBodyRef;
use crate::IsoCell;
use rustc_hash::FxHashSet;
use std::cell::RefCell;

thread_local! {
    /// The chunks of the squares given a corpse, until a visit finds none.
    static CHUNKS: RefCell<FxHashSet<(i32, i32)>> = Default::default();
}

/// Read as a slice; corpses come through
/// [`crate::IsoGridSquare::push_corpse`].
#[derive(Debug, Default, PartialEq)]
pub struct Corpses(Vec<DeadBodyRef>);

impl Corpses {
    /// The corpses of the square at `(x, y)`.
    pub(crate) fn of(corpses: Vec<DeadBodyRef>, (x, y): (i32, i32)) -> Self {
        if !corpses.is_empty() {
            note(x, y);
        }
        Corpses(corpses)
    }

    pub(crate) fn push(&mut self, corpse: DeadBodyRef, (x, y): (i32, i32)) {
        note(x, y);
        self.0.push(corpse);
    }

    pub fn remove(&mut self, index: usize) -> DeadBodyRef {
        self.0.remove(index)
    }
}

impl std::ops::Deref for Corpses {
    type Target = [DeadBodyRef];
    fn deref(&self) -> &[DeadBodyRef] {
        &self.0
    }
}

impl<'a> IntoIterator for &'a Corpses {
    type Item = &'a DeadBodyRef;
    type IntoIter = std::slice::Iter<'a, DeadBodyRef>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

fn note(x: i32, y: i32) {
    let size = crate::chunk::CHUNK_WIDTH;
    CHUNKS.with_borrow_mut(|c| c.insert((x.div_euclid(size), y.div_euclid(size))));
}

/// The chunks of `cell` that may have corpses, in order.
pub(super) fn chunks_with_corpses(cell: &IsoCell) -> Vec<(i32, i32)> {
    let mut chunks: Vec<_> = CHUNKS.with_borrow(|c| c.iter().filter(|c| cell.chunks.contains_key(c)).copied().collect());
    chunks.sort_unstable();
    chunks
}

/// A visit found no corpse in the chunk.
pub(super) fn none_in(chunk: (i32, i32)) {
    CHUNKS.with_borrow_mut(|c| c.remove(&chunk));
}
