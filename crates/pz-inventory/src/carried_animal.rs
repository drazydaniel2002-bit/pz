//! The animal an `AnimalInventoryItem` holds. This crate knows nothing of
//! animals: it keeps the saved bytes, or the live animal behind a trait
//! once somebody asked for it.

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

/// An animal that can write itself.
pub trait LiveAnimal: Any {
    /// `IsoAnimal.save` without the object header; `None` when it cannot
    /// be written now.
    fn bytes(&self) -> Option<Vec<u8>>;
    fn as_any(&self) -> &dyn Any;
}

#[derive(Default)]
pub struct CarriedAnimal {
    /// As last read or written; empty without an animal.
    saved: RefCell<Vec<u8>>,
    live: RefCell<Option<Rc<dyn LiveAnimal>>>,
}

impl CarriedAnimal {
    pub fn saved(bytes: Vec<u8>) -> Self {
        CarriedAnimal { saved: RefCell::new(bytes), live: RefCell::default() }
    }

    /// What the item's save writes for it.
    pub fn bytes(&self) -> Vec<u8> {
        if let Some(bytes) = self.live.borrow().as_ref().and_then(|a| a.bytes()) {
            *self.saved.borrow_mut() = bytes;
        }
        self.saved.borrow().clone()
    }

    pub fn is_empty(&self) -> bool {
        self.live.borrow().is_none() && self.saved.borrow().is_empty()
    }

    pub fn live(&self) -> Option<Rc<dyn LiveAnimal>> {
        self.live.borrow().clone()
    }

    pub fn set_live(&self, animal: Option<Rc<dyn LiveAnimal>>) {
        if animal.is_none() {
            self.saved.borrow_mut().clear();
        }
        *self.live.borrow_mut() = animal;
    }
}

impl Clone for CarriedAnimal {
    /// A copy of the item holds a copy of the animal.
    fn clone(&self) -> Self {
        CarriedAnimal::saved(self.bytes())
    }
}

impl PartialEq for CarriedAnimal {
    fn eq(&self, other: &Self) -> bool {
        self.bytes() == other.bytes()
    }
}

impl std::fmt::Debug for CarriedAnimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CarriedAnimal({} bytes)", self.saved.borrow().len())
    }
}
