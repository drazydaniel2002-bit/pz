//! One canonical runtime allocation for an entire world object.
//!
//! Slots move with their square/chunk. `Clone` is an independent archive
//! copy; retaining a runtime receiver is always an explicit handle operation.
use crate::objects::IsoObject;
use std::cell::{Cell, Ref, RefCell, RefMut};
use std::rc::Rc;

pub type IsoObjectRef = Rc<RefCell<IsoObject>>;

pub type ObjectObserver = fn(&IsoObjectRef, &'static str);

thread_local! {
    static OBJECT_OBSERVER: Cell<Option<ObjectObserver>> = const { Cell::new(None) };
}

/// Metadata only: observers register physical allocations without invoking
/// Lua, collection, component lifecycle, or modifying component membership.
pub fn install_object_observer(observer: Option<ObjectObserver>) -> Option<ObjectObserver> {
    OBJECT_OBSERVER.with(|slot| slot.replace(observer))
}

pub fn observe_object(object: &IsoObjectRef, native_class: &'static str) {
    let observer = OBJECT_OBSERVER.with(Cell::get);
    if let Some(observer) = observer {
        observer(object, native_class);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectBindingError {
    AlreadyBound,
    BorrowedComponent(pz_entity::ComponentType),
    ExistingOwner(pz_entity::ComponentType),
}

/// Retains the actual failed receiver and completed owner-binding prefix.
/// A caller must retire it after its enclosing world/sprite/entity guards.
#[derive(Debug)]
#[must_use]
pub struct ObjectBindingFailure {
    pub error: ObjectBindingError,
    pub object: IsoObjectRef,
}

#[derive(Debug)]
pub struct ObjectSlot {
    object: IsoObjectRef,
    /// See [`Self::stands_alone`].
    stands_alone: bool,
}

/// An item on the floor or a mannequin: the renderer draws these by
/// themselves, not into the chunk textures. A bound object never becomes
/// one, nor stops being one.
fn stands_alone(object: &IsoObject) -> bool {
    use crate::ObjectKind::{Mannequin, WorldInventory};
    matches!(object.kind, WorldInventory(_) | Mannequin(_))
}

thread_local! {
    /// The objects given an outline highlight, until a visit finds it gone.
    static OUTLINED: RefCell<Vec<std::rc::Weak<RefCell<IsoObject>>>> = const { RefCell::new(Vec::new()) };
}

/// `object`'s outline may have changed. Whoever changes the outline of an
/// object bound to its allocation says so: [`outlined_squares`] looks at
/// those objects only.
pub fn outline_changed(object: &IsoObjectRef) {
    if object.try_borrow().is_ok_and(|o| !o.outline.is_shown_any()) {
        return;
    }
    OUTLINED.with_borrow_mut(|list| {
        if !list.iter().any(|o| std::ptr::eq(o.as_ptr(), Rc::as_ptr(object))) {
            list.push(Rc::downgrade(object));
        }
    });
}

/// The squares of the objects highlighted for `player`; `None` when some
/// highlighted object does not say which its square is.
pub fn outlined_squares(player: usize) -> Option<rustc_hash::FxHashSet<(i32, i32, i32)>> {
    OUTLINED.with_borrow_mut(|list| {
        let mut squares = rustc_hash::FxHashSet::default();
        let mut known = true;
        list.retain(|object| {
            let Some(object) = object.upgrade() else { return false };
            let Ok(o) = object.try_borrow() else {
                known = false;
                return true;
            };
            if o.outline.shown(player, true).is_some() {
                match o.square_slot().and_then(|sq| sq.try_borrow().ok()) {
                    Some(sq) => {
                        squares.insert((sq.x, sq.y, sq.z));
                    }
                    None => known = false,
                }
            }
            o.outline.is_shown_any()
        });
        known.then_some(squares)
    })
}
impl ObjectSlot {
    pub fn new(object: IsoObject) -> Self {
        Self::try_new(object).unwrap_or_else(|failure| {
            panic!(
                "object allocation requires unowned, unborrowed components: {:?}",
                failure.error
            )
        })
    }

    /// Bind data assembled by a constructor/archive to its actual allocation.
    /// This is not native add/remove/connect/manager lifecycle; those phases
    /// require the guard-free host coordinator at their real call sites.
    pub fn try_new(mut object: IsoObject) -> Result<Self, ObjectBindingFailure> {
        let native_class = object.kind.native_class_name();
        let (stands_alone, outlined) = (stands_alone(&object), object.outline.is_shown_any());
        if object.components.is_bound() {
            let object = Rc::new(RefCell::new(object));
            observe_object(&object, native_class);
            return Err(ObjectBindingFailure {
                error: ObjectBindingError::AlreadyBound,
                object,
            });
        }
        object.components.mark_bound();
        let object = Rc::new(RefCell::new(object));
        // Register every actual owner/component before introducing cycles.
        observe_object(&object, native_class);
        let components: Vec<_> = object
            .borrow()
            .components
            .entry_slots()
            .filter_map(|entry| match entry {
                pz_entity::RuntimeEntryView::Live { kind, component } => {
                    Some((kind, Rc::clone(component)))
                }
                pz_entity::RuntimeEntryView::Encoded(_) => None,
            })
            .collect();
        let owner = pz_entity::EntityOwner::from_ref(&object);
        for (kind, component) in &components {
            let mut body = match component.try_borrow_mut() {
                Ok(body) => body,
                Err(_) => {
                    return Err(ObjectBindingFailure {
                        error: ObjectBindingError::BorrowedComponent(*kind),
                        object,
                    })
                }
            };
            if body.owner_slot().is_some() {
                drop(body);
                return Err(ObjectBindingFailure {
                    error: ObjectBindingError::ExistingOwner(*kind),
                    object,
                });
            }
            let former = body.replace_owner(Some(&owner));
            debug_assert!(former.is_none());
        }
        if outlined {
            outline_changed(&object);
        }
        Ok(Self { object, stands_alone })
    }
    pub fn ref_handle(&self) -> IsoObjectRef {
        Rc::clone(&self.object)
    }
    /// Borrow the one actual owning field for physical graph tracing.
    pub fn owner_slot(&self) -> &IsoObjectRef {
        &self.object
    }
    pub fn retain(object: &IsoObjectRef) -> Self {
        Self {
            object: Rc::clone(object),
            // An object in use may be one.
            stands_alone: object.try_borrow().map_or(true, |o| stands_alone(&o)),
        }
    }
    /// Whether the object may be an item on the floor or a mannequin,
    /// without going to look at it.
    pub fn stands_alone(&self) -> bool {
        self.stands_alone
    }
    pub fn borrow(&self) -> Ref<'_, IsoObject> {
        self.object.borrow()
    }
    /// Fallibly borrow the same actual owner without cloning a handle.
    pub fn try_borrow(&self) -> Result<Ref<'_, IsoObject>, std::cell::BorrowError> {
        self.object.try_borrow()
    }
    pub fn borrow_mut(&self) -> RefMut<'_, IsoObject> {
        self.object.borrow_mut()
    }
    pub fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.object, &other.object)
    }
    pub fn ptr_eq_ref(&self, other: &IsoObjectRef) -> bool {
        Rc::ptr_eq(&self.object, other)
    }

    /// Explicit Rust archive reconstruction policy: copied floor item values
    /// are owned by their copied complete floor receiver. This is not the
    /// native constructor and never attaches the source object's backlink.
    pub(crate) fn from_archive_value(
        object: IsoObject,
    ) -> Result<Self, pz_entity::runtime_load::RuntimeHostError> {
        let slot = Self::try_new(object).map_err(|failure| {
            let mut retired = pz_entity::RetiredComponents::new();
            retired.push_owner(pz_entity::EntityOwner::from_ref(&failure.object));
            pz_inventory::component_host::retire_components(retired);
            pz_entity::runtime_load::RuntimeHostError::InvalidHostState(
                "archive whole owner binding failed",
            )
        })?;
        let object = slot.ref_handle();
        let item = {
            let body = object.try_borrow().map_err(|_| {
                pz_entity::runtime_load::RuntimeHostError::Borrowed("archive full object")
            })?;
            match &body.kind {
                crate::ObjectKind::WorldInventory(floor) => {
                    let payload = floor.payload_slot().ok_or(
                        pz_entity::runtime_load::RuntimeHostError::InvalidHostState(
                            "collected archive floor payload",
                        ),
                    )?;
                    let item = payload
                        .try_borrow()
                        .map_err(|_| {
                            pz_entity::runtime_load::RuntimeHostError::Borrowed(
                                "archive floor payload",
                            )
                        })?
                        .item
                        .item_slot()
                        .cloned();
                    item
                }
                _ => None,
            }
        };
        if let Some(item) = item {
            let mut retired = pz_entity::RetiredComponents::new();
            let result =
                crate::floor_object::runtime::publish_item_backlink(&object, &item, &mut retired);
            pz_inventory::component_host::retire_components(retired);
            result?;
        }
        Ok(slot)
    }
}
impl From<IsoObject> for ObjectSlot {
    fn from(object: IsoObject) -> Self {
        Self::new(object)
    }
}
impl Clone for ObjectSlot {
    fn clone(&self) -> Self {
        Self::from_archive_value(self.borrow().clone())
            .expect("archive copy requires unborrowed independent receiver graph")
    }
}
impl PartialEq for ObjectSlot {
    fn eq(&self, other: &Self) -> bool {
        *self.borrow() == *other.borrow()
    }
}

#[cfg(test)]
mod tests;

/// Pending host-owned receivers are not part of an archive snapshot or
/// equality. Their destruction is explicitly deferred to a host boundary.
///
/// The host boundary comes after every activated object and several times a
/// frame, and a city has a hundred thousand squares: each list says in
/// which chunk it is when it is given something, so that the boundary
/// visits those chunks only ([`chunks_with_retired`]).
#[derive(Debug)]
pub(crate) struct Retirements<T>(Vec<T>);
pub(crate) type ObjectRetirements = Retirements<ObjectSlot>;

#[derive(Default)]
struct Retired {
    /// Owners held by the lists of this thread's worlds.
    count: usize,
    /// The chunks of the lists given one, until the boundary has been there.
    chunks: rustc_hash::FxHashSet<(i32, i32)>,
    /// Those that were not in the cell yet, with how many it had: there can
    /// be hundreds on their way, and they are not asked about again until
    /// one arrives.
    away: rustc_hash::FxHashSet<(i32, i32)>,
    loaded: usize,
}

thread_local! {
    static RETIRED: std::cell::RefCell<Retired> = Default::default();
}

/// The chunks to look for retired owners in, of the `loaded` ones that are
/// `here`. Those with owners left go back with [`look_again`].
pub(crate) fn chunks_with_retired(loaded: usize, here: impl Fn(&(i32, i32)) -> bool) -> Vec<(i32, i32)> {
    RETIRED.with_borrow_mut(|r| {
        if r.count == 0 {
            r.chunks.clear();
            r.away.clear();
            return Vec::new();
        }
        if r.loaded != loaded {
            r.loaded = loaded;
            r.chunks.extend(r.away.drain());
        }
        if r.chunks.is_empty() {
            return Vec::new();
        }
        let (mut chunks, away): (Vec<_>, Vec<_>) = r.chunks.drain().partition(here);
        r.away.extend(away);
        chunks.sort_unstable();
        chunks
    })
}

/// `chunk` is in the cell from now on.
pub(crate) fn arrived(chunk: (i32, i32)) {
    RETIRED.with_borrow_mut(|r| {
        if r.away.remove(&chunk) {
            r.chunks.insert(chunk);
        }
    });
}

pub(crate) fn look_again(chunk: (i32, i32)) {
    RETIRED.with_borrow_mut(|r| r.chunks.insert(chunk));
}

#[cfg(test)]
pub(crate) fn anything_retired() -> bool {
    RETIRED.with_borrow(|r| r.count != 0)
}

fn retired(change: impl FnOnce(&mut Retired)) {
    // A world dropped while its thread ends needs no count.
    let _ = RETIRED.try_with(|r| change(&mut r.borrow_mut()));
}

impl<T> Retirements<T> {
    /// Keeps `owner`, of a square of the chunk `(wx, wy)`.
    pub fn push(&mut self, owner: T, (wx, wy): (i32, i32)) {
        self.0.push(owner);
        retired(|r| {
            r.count += 1;
            r.chunks.insert((wx, wy));
        });
    }
    pub fn append(&mut self, owners: &mut Vec<T>, (wx, wy): (i32, i32)) {
        let more = owners.len();
        self.0.append(owners);
        if more > 0 {
            retired(|r| {
                r.count += more;
                r.chunks.insert((wx, wy));
            });
        }
    }
    pub fn take(&mut self) -> Vec<T> {
        let owners = std::mem::take(&mut self.0);
        if !owners.is_empty() {
            retired(|r| r.count -= owners.len());
        }
        owners
    }
    pub fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}
impl<T> Default for Retirements<T> {
    fn default() -> Self {
        Retirements(Vec::new())
    }
}
impl<T> Drop for Retirements<T> {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            retired(|r| r.count -= self.0.len());
        }
    }
}
impl<T> Clone for Retirements<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}
impl<T> PartialEq for Retirements<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}
