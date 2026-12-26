//! Records about weakly held allocations, by address.

use std::collections::HashMap;

/// What [`WeakTable`] asks of a record.
pub trait WeakRecord {
    /// Whether the allocation still has an owner.
    fn is_alive(&self) -> bool;
}

/// Records by the address of the allocation each is about. A record's own
/// weak reference keeps the address from being used again while it is here.
///
/// The records of the dead go little by little: each insertion looks at
/// [`Self::SWEEP`] of the others. A world registers hundreds of thousands
/// of allocations, and going through them all at once, however seldom,
/// is a stutter. The dead are never more than half as many as the live and
/// those inserted since.
///
/// For the same reason it is all in parts: one that is full moves to a
/// larger place alone.
pub struct WeakTable<R> {
    index: [HashMap<usize, usize, foldhash::fast::FixedState>; 64],
    records: Blocks<(usize, R)>,
    /// The next record to look at.
    hand: usize,
}

/// A `Vec` in blocks that never move.
struct Blocks<T>(Vec<Vec<T>>);

impl<T> Blocks<T> {
    const LEN: usize = 1024;

    fn len(&self) -> usize {
        self.0.last().map_or(0, |last| (self.0.len() - 1) * Self::LEN + last.len())
    }

    fn get(&self, i: usize) -> Option<&T> {
        self.0.get(i / Self::LEN)?.get(i % Self::LEN)
    }

    fn at(&mut self, i: usize) -> &mut T {
        &mut self.0[i / Self::LEN][i % Self::LEN]
    }

    fn push(&mut self, value: T) {
        match self.0.last_mut() {
            Some(last) if last.len() < Self::LEN => last.push(value),
            // The first grows like any other: most tables are small.
            None => self.0.push(vec![value]),
            Some(_) => {
                let mut block = Vec::with_capacity(Self::LEN);
                block.push(value);
                self.0.push(block);
            }
        }
    }

    fn swap_remove(&mut self, i: usize) -> T {
        let last = self.0.last_mut().expect("a record");
        let value = last.pop().expect("no block is empty");
        if last.is_empty() {
            self.0.pop();
        }
        if i == self.len() {
            value
        } else {
            std::mem::replace(self.at(i), value)
        }
    }

    fn iter(&self) -> impl Iterator<Item = &T> {
        self.0.iter().flatten()
    }
}

/// Which part of the index an address is in.
fn part(address: usize) -> usize {
    ((address as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 58) as usize
}

impl<R> Default for WeakTable<R> {
    fn default() -> Self {
        WeakTable { index: std::array::from_fn(|_| HashMap::default()), records: Blocks(Vec::new()), hand: 0 }
    }
}

impl<R> WeakTable<R> {
    const SWEEP: usize = 2;

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.0.is_empty()
    }

    fn place(&self, address: usize) -> Option<usize> {
        self.index[part(address)].get(&address).copied()
    }

    pub fn get(&self, address: usize) -> Option<&R> {
        self.place(address).and_then(|i| self.records.get(i)).map(|(_, r)| r)
    }

    pub fn get_mut(&mut self, address: usize) -> Option<&mut R> {
        self.place(address).map(|i| &mut self.records.at(i).1)
    }

    pub fn iter(&self) -> impl Iterator<Item = &R> {
        self.records.iter().map(|(_, r)| r)
    }

    pub fn remove(&mut self, address: usize) -> Option<R> {
        self.place(address).map(|i| self.remove_at(i))
    }

    fn remove_at(&mut self, i: usize) -> R {
        let (address, record) = self.records.swap_remove(i);
        self.index[part(address)].remove(&address);
        if let Some(&(moved, _)) = self.records.get(i) {
            self.index[part(moved)].insert(moved, i);
        }
        record
    }
}

impl<R: WeakRecord> WeakTable<R> {
    /// Adds the record of `address`, replacing the one there was.
    pub fn insert(&mut self, address: usize, record: R) {
        for _ in 0..Self::SWEEP {
            if self.hand >= self.records.len() {
                self.hand = 0;
            }
            match self.records.get(self.hand) {
                Some((_, r)) if !r.is_alive() => drop(self.remove_at(self.hand)),
                _ => self.hand += 1,
            }
        }
        match self.place(address) {
            Some(i) => self.records.at(i).1 = record,
            None => {
                self.index[part(address)].insert(address, self.records.len());
                self.records.push((address, record));
            }
        }
    }

    /// Forgets every dead one.
    pub fn prune(&mut self) {
        let records = std::mem::replace(&mut self.records, Blocks(Vec::new()));
        self.index.iter_mut().for_each(HashMap::clear);
        for (address, record) in records.0.into_iter().flatten().filter(|(_, r)| r.is_alive()) {
            self.index[part(address)].insert(address, self.records.len());
            self.records.push((address, record));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::{Rc, Weak};

    impl WeakRecord for Weak<usize> {
        fn is_alive(&self) -> bool {
            self.strong_count() != 0
        }
    }

    fn at(owner: &Rc<usize>) -> usize {
        Rc::as_ptr(owner) as usize
    }

    #[test]
    fn records_are_found_and_the_dead_forgotten() {
        let mut table = WeakTable::default();
        let mut live: Vec<Rc<usize>> = Vec::new();
        let mut seed = 1u32;
        for n in 0..20_000 {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let owner = Rc::new(n);
            table.insert(at(&owner), Rc::downgrade(&owner));
            // Three of four live a while.
            if seed >> 16 & 3 != 0 {
                live.push(owner);
            }
            if live.len() > 3_000 {
                let i = (seed >> 8) as usize % live.len();
                let gone = live.swap_remove(i);
                if seed >> 20 & 1 == 0 {
                    assert!(table.remove(at(&gone)).is_some());
                    assert!(table.get(at(&gone)).is_none());
                }
            }
            assert!(table.len() <= 2 * live.len() + 8, "{} of {}", table.len(), live.len());
        }
        for owner in &live {
            assert!(Weak::ptr_eq(table.get(at(owner)).unwrap(), &Rc::downgrade(owner)));
        }
        table.prune();
        assert_eq!(table.len(), live.len());
        assert!(live.iter().all(|o| table.get_mut(at(o)).is_some()));
        // Registering again replaces.
        table.insert(at(&live[0]), Rc::downgrade(&live[0]));
        assert_eq!(table.iter().count(), live.len());
        // Those that die at once leave next to nothing.
        drop(live);
        for n in 0..40_000 {
            let owner = Rc::new(n);
            table.insert(at(&owner), Rc::downgrade(&owner));
        }
        assert!(table.len() <= 2);
    }
}
