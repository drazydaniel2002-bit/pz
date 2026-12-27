//! Lua identity for actual complete world-object allocations.
//!
//! The caches own only weak metadata. A userdata owns exactly one real
//! `IsoObjectRef`; it never resolves an object through a square, id or index.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use pz_entity::runtime_load::RuntimeHostError;
use pz_entity::{ComponentRef, EntityOwner, RuntimeError};
use pz_inventory::shared::ContainerRef;
use pz_kahlua::gc::{WeakRecord, WeakTable};
use pz_kahlua::{LuaError, LuaObject, LuaResult, Thread, Value};
use pz_world::objects::{ObjectKind, ObjectName};
use pz_world::{IsoObject, IsoObjectRef};

pub const ISO_OBJECT: &str = "zombie.iso.IsoObject";
pub const WORLD_INVENTORY_OBJECT: &str = "zombie.iso.objects.IsoWorldInventoryObject";
const GAME_ENTITY: &str = "zombie.entity.GameEntity";
const ISO_BARBECUE: &str = "zombie.iso.objects.IsoBarbecue";
const ISO_FIREPLACE: &str = "zombie.iso.objects.IsoFireplace";

pub(crate) fn resolve_sprite_name(
    name: &pz_world::objects::SpriteName,
    sprites: &pz_world::IsoSpriteManager,
) -> LuaResult<Option<String>> {
    crate::bind_world::try_with_world_read(|world| {
        Ok(name.resolve(Some(&world.sprite_names), sprites).map(str::to_owned))
    }).map_err(host_error)
}

pub struct LuaWorldObject {
    pub(crate) object: IsoObjectRef,
    class: &'static str,
    /// The square (x, y, z) this object was last read from. A map object
    /// has no `IsoObject.square` link in the world, so `getSquare` uses
    /// this while the object is still on that square.
    read_from: Cell<Option<[i32; 3]>>,
}

impl LuaObject for LuaWorldObject {
    fn class_name(&self) -> &str {
        self.class
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn super_classes(&self) -> &[&'static str] {
        match self.class {
            ISO_OBJECT => &[GAME_ENTITY],
            "zombie.iso.IsoPushableObject" => {
                &["zombie.iso.IsoMovingObject", ISO_OBJECT, GAME_ENTITY]
            }
            "zombie.iso.objects.IsoWheelieBin" => &[
                "zombie.iso.IsoPushableObject",
                "zombie.iso.IsoMovingObject",
                ISO_OBJECT,
                GAME_ENTITY,
            ],
            "zombie.iso.objects.IsoRadio" | "zombie.iso.objects.IsoTelevision" => {
                &["zombie.iso.objects.IsoWaveSignal", ISO_OBJECT, GAME_ENTITY]
            }
            _ => &[ISO_OBJECT, GAME_ENTITY],
        }
    }
}

struct ClassStamp {
    object: Weak<RefCell<IsoObject>>,
    class: &'static str,
    fault: Option<NativeClassFault>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeClassFault {
    pub address: usize,
    pub expected: &'static str,
    pub observed: &'static str,
}
impl std::fmt::Display for NativeClassFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "native world class at {:x}: {} changed to {}",
            self.address, self.expected, self.observed
        )
    }
}
impl NativeClassFault {
    fn error(self) -> LuaError {
        LuaError::Runtime {
            class: "pz.host.InvalidState",
            message: self.to_string(),
        }
    }
}

thread_local! {
    static CLASSES: RefCell<WeakTable<ClassStamp>> = RefCell::default();
    static USERDATA: RefCell<WeakTable<WorldUserdata>> = RefCell::default();
    static CLASS_FAULTS: RefCell<Vec<NativeClassFault>> = const { RefCell::new(Vec::new()) };
}

struct WorldUserdata(Weak<LuaWorldObject>);

impl WeakRecord for WorldUserdata {
    fn is_alive(&self) -> bool {
        self.0.strong_count() != 0
    }
}

impl WeakRecord for ClassStamp {
    fn is_alive(&self) -> bool {
        self.object.strong_count() != 0
    }
}

/// Weak metadata is pruned only before capacity growth, not on every world
/// allocation or cache hit. Surviving live entries reserve geometrically.
pub(crate) fn prune_for_insert<K: Eq + std::hash::Hash, V>(cache: &mut HashMap<K, V>, alive: impl Fn(&V) -> bool) {
    if cache.len() != cache.capacity() {
        return;
    }
    let capacity = cache.capacity();
    cache.retain(|_, value| alive(value));
    if cache.len() > capacity / 2 {
        cache.reserve(capacity.max(1));
    }
}

pub fn take_native_class_faults() -> Vec<NativeClassFault> {
    CLASS_FAULTS
        .try_with(|faults| {
            faults
                .try_borrow_mut()
                .ok()
                .map(|mut faults| std::mem::take(&mut *faults))
        })
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn record_class_fault(fault: NativeClassFault) {
    let _ = CLASS_FAULTS.try_with(|faults| {
        if let Ok(mut faults) = faults.try_borrow_mut() {
            faults.push(fault);
        }
    });
}

pub(crate) fn borrowed(operation: &str) -> LuaError {
    LuaError::Runtime {
        class: "pz.host.Borrowed",
        message: operation.to_owned(),
    }
}
pub(crate) fn unsupported(operation: impl Into<String>) -> LuaError {
    LuaError::Runtime {
        class: "pz.host.Unsupported",
        message: operation.into(),
    }
}
pub(crate) fn host_error(error: RuntimeHostError) -> LuaError {
    match error {
        RuntimeHostError::Borrowed(operation) => borrowed(operation),
        RuntimeHostError::Unsupported { operation, .. } => unsupported(operation),
        RuntimeHostError::InvalidHostState(operation) => LuaError::Runtime {
            class: "pz.host.InvalidState",
            message: operation.to_owned(),
        },
        RuntimeHostError::Storage(error) => runtime_error(error),
        RuntimeHostError::NativeException(error) => {
            unsupported(format!("world item native exception translation: {error}"))
        }
    }
}
pub(crate) fn runtime_error(error: RuntimeError) -> LuaError {
    match error {
        RuntimeError::BorrowedComponent { .. } | RuntimeError::BorrowedTransient(_) => {
            borrowed(&error.to_string())
        }
        _ => unsupported(error.to_string()),
    }
}

/// Allocation-time metadata, before cycles and independently of GC registry
/// availability. Native class identity cannot change when a body is borrowed.
pub(crate) fn remember_class(object: &IsoObjectRef, class: &'static str) -> LuaResult<()> {
    CLASSES
        .try_with(|classes| {
            let mut classes = classes
                .try_borrow_mut()
                .map_err(|_| borrowed("world native-class metadata"))?;
            let key = Rc::as_ptr(object) as usize;
            if let Some(stamp) = classes.get_mut(key) {
                if let Some(fault) = stamp.fault {
                    return Err(fault.error());
                }
                if stamp.class != class {
                    let fault = NativeClassFault {
                        address: key,
                        expected: stamp.class,
                        observed: class,
                    };
                    stamp.fault = Some(fault);
                    record_class_fault(fault);
                    return Err(fault.error());
                }
            } else {
                classes.insert(
                    key,
                    ClassStamp {
                        object: Rc::downgrade(object),
                        class,
                        fault: None,
                    },
                );
            }
            Ok(())
        })
        .unwrap_or_else(|_| Err(unsupported("world native-class metadata unavailable")))
}

fn class_of(object: &IsoObjectRef) -> LuaResult<&'static str> {
    CLASSES
        .try_with(|classes| {
            let classes = classes
                .try_borrow()
                .map_err(|_| borrowed("world native-class metadata"))?;
            let stamp = classes
                .get(Rc::as_ptr(object) as usize)
                .filter(|stamp| stamp.is_alive())
                .ok_or_else(|| unsupported("world allocation has no native-class stamp"))?;
            match stamp.fault {
                Some(fault) => Err(fault.error()),
                None => Ok(stamp.class),
            }
        })
        .unwrap_or_else(|_| Err(unsupported("world native-class metadata unavailable")))
}

pub(crate) fn ensure_class(object: &IsoObjectRef, class: &'static str) -> LuaResult<()> {
    remember_class(object, class)
}

pub(crate) fn object_from_value(value: &Value) -> Option<&LuaWorldObject> {
    match value {
        Value::Object(object) => (&**object as &dyn Any).downcast_ref::<LuaWorldObject>(),
        _ => None,
    }
}

/// Remember that `value` was read from the objects of the square `xyz`.
pub(crate) fn remember_square(value: &Value, xyz: [i32; 3]) {
    if let Some(object) = object_from_value(value) {
        object.read_from.set(Some(xyz));
    }
}

/// `IsoObject.getSquare()`: the object's square link, else the square it
/// was read from while that square still holds it; `nil` otherwise.
pub(crate) fn object_square(object: &LuaWorldObject) -> LuaResult<Value> {
    let linked = object
        .object
        .try_borrow()
        .map_err(|_| borrowed("IsoObject body"))?
        .square_slot()
        .map(|sq| {
            let sq = sq.borrow();
            [sq.x, sq.y, sq.z]
        });
    if let Some([x, y, z]) = linked {
        return Ok(crate::bind_world::square_value(x, y, z));
    }
    let Some([x, y, z]) = object.read_from.get() else {
        return Ok(Value::Nil);
    };
    let holds = crate::bind_world::try_with_world_read(|w| {
        let Some(square) = w.cell.as_ref().and_then(|cell| cell.get_grid_square(x, y, z)) else {
            return Ok(false);
        };
        let square = square
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("IsoGridSquare"))?;
        Ok(square.objects.iter().any(|slot| Rc::ptr_eq(&slot.ref_handle(), &object.object)))
    })
    .map_err(host_error)?;
    Ok(if holds { crate::bind_world::square_value(x, y, z) } else { Value::Nil })
}

/// The pathfinding identity of the world object behind `value`: the square
/// it is read from (see [`object_square`]) and its id. `None` when the
/// object is off the map.
pub(crate) fn object_ref(value: &Value) -> LuaResult<Option<pz_pathfind::mover::ObjectRef>> {
    let Some(object) = object_from_value(value) else {
        return Ok(None);
    };
    let square = object_square(object)?;
    let Some((x, y, z)) = crate::bind_world::square_coords(&square) else {
        return Ok(None);
    };
    let id = object.object.try_borrow().map_err(|_| borrowed("IsoObject body"))?.id;
    Ok(Some(pz_pathfind::mover::ObjectRef { x, y, z, id }))
}

pub(crate) fn item_argument(value: &Value) -> LuaResult<pz_inventory::shared::ItemRef> {
    if let Value::Object(value) = value {
        if let Some(item) =
            (&**value as &dyn Any).downcast_ref::<crate::bind_items::LuaInventoryItem>()
        {
            return Ok(item.item.clone());
        }
    }
    Err(LuaError::runtime("expected InventoryItem receiver"))
}

/// `IsoObject.isGenericCraftingSurface()` for the object behind `world`.
pub(crate) fn is_generic_crafting_surface(world: &LuaWorldObject) -> LuaResult<bool> {
    class_of(&world.object)?;
    let sprites = crate::bind_sprites::manager()?;
    let sprites = sprites
        .try_borrow()
        .map_err(|_| borrowed("world object sprite manager"))?;
    let object = world
        .object
        .try_borrow()
        .map_err(|_| borrowed("world object crafting surface"))?;
    object.is_generic_crafting_surface(&sprites).map_err(host_error)
}

pub(crate) fn register_classes(thread: &mut Thread) {
    let object = crate::expose::expose_class(thread, ISO_OBJECT, Some(GAME_ENTITY));
    object.method("isGenericCraftingSurface", |c| {
        let surface = match object_from_value(&c.arg(0)) {
            Some(world) => is_generic_crafting_surface(world)?,
            None => return Err(LuaError::runtime("expected IsoObject receiver")),
        };
        Ok(c.push(surface))
    });
    // getContainerCount(): 1 for the main container if there is one, plus
    // the number of secondary containers.
    // What a stove, a bath or a shelf takes is decided by its container's
    // own rules; only the troughs say something else.
    for name in ["isItemAllowedInContainer", "isRemoveItemAllowedFromContainer"] {
        object.method(name, |c| Ok(c.push(true)));
    }
    object.method("getContainerCount", |c| {
        let object = crate::expose::this::<LuaWorldObject>(c)?;
        let object = object.as_any().downcast_ref::<LuaWorldObject>().unwrap();
        let count = object
            .object
            .try_borrow()
            .map_err(|_| borrowed("IsoObject body"))?
            .container_count();
        Ok(c.push(Value::from(count as f64)))
    });
    // isFurnitureOccupied(character): another character sits on it.
    object.method("isFurnitureOccupied", |c| {
        let this = receiver_object(c)?;
        let me = c.arg(1);
        let taken = (0..4).filter_map(crate::bind_players::player).any(|p| {
            if matches!(&me, Value::Object(o) if o.as_any().downcast_ref::<crate::bind_character_sim::CharacterObject>().is_some_and(|m| Rc::ptr_eq(&m.0, &p))) {
                return false;
            }
            let Ok(p) = p.try_borrow() else { return false };
            let seat = p.sit_on_furniture_object.as_ref().filter(|_| p.sitting_on_furniture);
            seat.and_then(object_from_value).is_some_and(|o| Rc::ptr_eq(&o.object, &this))
        });
        Ok(c.push(taken))
    });
    // getSquare(): the `square` field, null off the map.
    object.method("getSquare", |c| {
        let object = receiver_object(c)?;
        let xyz = object
            .try_borrow()
            .map_err(|_| borrowed("IsoObject body"))?
            .square_slot()
            .map(|sq| {
                let sq = sq.borrow();
                (sq.x, sq.y, sq.z)
            });
        Ok(c.push(xyz.map_or(Value::Nil, |(x, y, z)| crate::bind_world::square_value(x, y, z))))
    });
    register_door(thread);
    // getModData(): table, made on first use.
    object.method("getModData", |c| {
        let object = receiver_object(c)?;
        let table = object
            .try_borrow_mut()
            .map_err(|_| borrowed("IsoObject body"))?
            .install_runtime_mod_data()
            .map_err(|e| LuaError::runtime(e.0))?;
        Ok(c.push(Value::Table(table)))
    });
    // hasModData(): true when the object has a non-empty mod data table.
    object.method("hasModData", |c| {
        let object = receiver_object(c)?;
        let has = object
            .try_borrow()
            .map_err(|_| borrowed("IsoObject body"))?
            .has_mod_data()
            .map_err(|e| LuaError::runtime(e.0))?;
        Ok(c.push(Value::Bool(has)))
    });
    object.method("getSprite", |c| {
        let object = receiver_object(c)?;
        let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
        let value = crate::bind_sprites::object_sprite_value(&body.sprite, false)?;
        Ok(c.push(value))
    });
    everyday::register(&object);
    sprite_edit::register(&object);
    thumpable::register(thread);
    construction::register(thread);
    hearth::register(thread);
    map_entity::register(thread);
    compost::register(thread);
    hutch::register(thread);
    trough::register(thread);
    appliances::register(thread);
    butcher_tracks::register(thread);
    making::register(thread);
    object.method("getOverlaySprite", |c| {
        let object = receiver_object(c)?;
        let overlay = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?.overlay_sprite.clone();
        let Some(overlay) = overlay else { return Ok(c.push(Value::Nil)); };
        let manager = crate::bind_sprites::manager()?;
        let mut manager = manager.try_borrow_mut().map_err(|_| borrowed("IsoSpriteManager"))?;
        let name = resolve_sprite_name(&overlay.name, &manager)?;
        let idx = name.filter(|name| !name.is_empty()).map(|name| {
            manager.named_map.get(&name).copied().unwrap_or_else(|| manager.add_sprite_named(&name))
        });
        Ok(c.push(crate::bind_sprites::sprite_value(idx, false)))
    });
    object.method("setSpecialTooltip", |c| {
        let flag = crate::expose::bool_arg(c, 1);
        receiver_object(c)?.try_borrow_mut().map_err(|_| borrowed("IsoObject"))?.special_tooltip = flag;
        Ok(0)
    });
    object.method("haveSpecialTooltip", |c| {
        let flag = receiver_object(c)?.try_borrow().map_err(|_| borrowed("IsoObject"))?.special_tooltip;
        Ok(c.push(flag))
    });
    object.method("setName", |c| {
        let object = receiver_object(c)?;
        let name = crate::expose::str_arg(c, 1).map(|s| ObjectName::Str(s.to_string()));
        object.try_borrow_mut().map_err(|_| borrowed("IsoObject body"))?.name = name;
        Ok(0)
    });
    // Saved objects may store the original name by its WorldDictionary id.
    object.method("getName", |c| {
        let object = receiver_object(c)?;
        let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
        let name = match &body.name {
            None => return Ok(c.push(Value::Nil)),
            Some(ObjectName::Grass) => "Grass",
            Some(ObjectName::Str(name)) => name.as_str(),
            Some(ObjectName::Dict(id)) => {
                let value = crate::bind_world::try_with_world_read(|world| {
                    Ok(world.object_names.get(id).map_or(Value::Nil, |name| Value::str(name)))
                }).map_err(host_error)?;
                return Ok(c.push(value));
            }
        };
        Ok(c.push(Value::str(name)))
    });
    // isFireInteractionObject(): IsoFireplace or IsoBarbecue.
    object.method("isFireInteractionObject", |c| {
        let object = receiver_object(c)?;
        let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
        let fire = matches!(body.kind, ObjectKind::Fireplace(_) | ObjectKind::Barbecue(_));
        Ok(c.push(Value::Bool(fire)))
    });
    object.method("isPropaneBBQ", |c| {
        let object = receiver_object(c)?;
        Ok(c.push(Value::Bool(is_propane_bbq(&object)?)))
    });
    // isLit(): false; IsoBarbecue and IsoFireplace return `lit`.
    object.method("isLit", |c| {
        let object = receiver_object(c)?;
        let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
        let lit = match &body.kind {
            ObjectKind::Barbecue(b) => b.lit,
            ObjectKind::Fireplace(f) => f.lit,
            _ => false,
        };
        Ok(c.push(Value::Bool(lit)))
    });
    // hasPropaneTank(): isPropaneBBQ() and IsoBarbecue's `hasPropaneTank`.
    object.method("hasPropaneTank", |c| {
        let object = receiver_object(c)?;
        let has = is_propane_bbq(&object)?
            && matches!(
                &object.try_borrow().map_err(|_| borrowed("IsoObject body"))?.kind,
                ObjectKind::Barbecue(b) if b.has_propane_tank
            );
        Ok(c.push(Value::Bool(has)))
    });
    // hasFuel() (IsoBarbecue, IsoFireplace): getFuelAmount() > 0.
    for class in [ISO_BARBECUE, ISO_FIREPLACE] {
        let fire = crate::expose::expose_class(thread, class, Some(ISO_OBJECT));
        fire.method("hasFuel", |c| {
            let object = receiver_object(c)?;
            let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
            let fuel = match &body.kind {
                ObjectKind::Barbecue(b) => b.fuel_amount_minutes,
                ObjectKind::Fireplace(f) => f.fuel_amount_minutes,
                _ => 0,
            };
            Ok(c.push(Value::Bool(fuel > 0)))
        });
    }
    object.method("getContainer", |c| {
        let (main, _) = containers(c)?;
        Ok(c.push(opt_container(main.as_ref())))
    });
    object.method("getItemContainer", |c| {
        let (main, _) = containers(c)?;
        Ok(c.push(opt_container(main.as_ref())))
    });
    // getContainerByIndex(i): container at 0, then secondaryContainers;
    // null out of range.
    object.method("getContainerByIndex", |c| {
        let index = crate::expose::int_arg(c, 1);
        let (main, secondary) = containers(c)?;
        let all: Vec<_> = main.iter().chain(secondary.iter()).collect();
        let found = usize::try_from(index).ok().and_then(|i| all.get(i).copied());
        Ok(c.push(opt_container(found)))
    });
    // getContainerByType(type): the first getContainerByIndex(i) whose
    // getType().equals(type).
    object.method("getContainerByType", |c| {
        let kind = crate::expose::str_arg(c, 1);
        let found = by_type(c, &[kind])?;
        Ok(c.push(opt_container(found.as_ref())))
    });
    object.method("getContainerByEitherType", |c| {
        let kinds = [crate::expose::str_arg(c, 1), crate::expose::str_arg(c, 2)];
        let found = by_type(c, &kinds)?;
        Ok(c.push(opt_container(found.as_ref())))
    });
    // getContainerIndex(c): 0 for the main container (also when both are
    // absent). For a secondary container, its index, plus 1 when a main
    // container exists. -1 when the object does not have it.
    object.method("getContainerIndex", |c| {
        let arg = c.arg(1);
        let wanted = if arg.is_nil() {
            None
        } else {
            Some(crate::bind_item_container::container_arg(c, 1)?)
        };
        let (main, secondary) = containers(c)?;
        let same = |a: Option<&ContainerRef>, b: Option<&ContainerRef>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            _ => false,
        };
        let index = if same(wanted.as_ref(), main.as_ref()) {
            0
        } else {
            secondary
                .iter()
                .position(|s| same(wanted.as_ref(), Some(s)))
                .map_or(-1, |i| i as i32 + main.is_some() as i32)
        };
        Ok(c.push(Value::from(f64::from(index))))
    });
    register_special_tooltip(&object);
    outline::register(&object);
    crate::expose::expose_class(thread, WORLD_INVENTORY_OBJECT, Some(ISO_OBJECT));
    position::register(thread);
    master_object::register(thread);
}

/// The receiver's live containers (`container`, `secondaryContainers`).
/// On first use they are made from the loaded values. The object is their
/// parent and its square is their source grid, as the `ItemContainer`
/// constructor for a map object sets them.
fn containers(
    c: &mut pz_kahlua::NativeCall<'_>,
) -> LuaResult<(Option<ContainerRef>, Vec<ContainerRef>)> {
    let this = c.arg(0);
    let object = receiver_object(c)?;
    object_containers(&this, &object)
}

/// `object.getContainer()`.
pub(crate) fn main_container(object: &IsoObjectRef) -> LuaResult<Option<ContainerRef>> {
    Ok(object_containers(&object_value(object)?, object)?.0)
}

fn object_containers(this: &Value, object: &IsoObjectRef) -> LuaResult<(Option<ContainerRef>, Vec<ContainerRef>)> {
    let square = {
        let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
        match body.square_slot() {
            Some(square) => {
                let square = square.try_borrow().map_err(|_| borrowed("IsoGridSquare"))?;
                crate::bind_world::square_value(square.x, square.y, square.z)
            }
            None => Value::Nil,
        }
    };
    let mut body = object.try_borrow_mut().map_err(|_| borrowed("IsoObject body"))?;
    let installed = body.install_runtime_containers(|container| {
        crate::bind_item_container::set_parent(container, this.clone());
        container.borrow_mut().source_grid = (!square.is_nil())
            .then(|| Rc::new(crate::bind_item_container::LuaRef(square.clone())) as Rc<dyn Any>);
    });
    Ok((installed.main.clone(), installed.secondary.clone()))
}

const ISO_DOOR: &str = "zombie.iso.objects.IsoDoor";

/// `IsoDoor`'s state getters: `IsOpen()` (`isOpen()`, the `open` field),
/// `getNorth()`, `isLocked()`, `isLockedByKey()`.
fn register_door(thread: &mut Thread) {
    let door = crate::expose::expose_class(thread, ISO_DOOR, Some(ISO_OBJECT));
    fn field(c: &pz_kahlua::NativeCall<'_>, f: fn(&pz_world::objects::IsoDoor) -> bool) -> LuaResult<bool> {
        let object = receiver_object(c)?;
        let body = object.try_borrow().map_err(|_| borrowed("IsoDoor body"))?;
        match &body.kind {
            pz_world::objects::ObjectKind::Door(d) => Ok(f(d)),
            _ => Err(unsupported("IsoDoor method on another object kind")),
        }
    }
    door.method("IsOpen", |c| Ok(c.push(field(c, |d| d.open)?)));
    door.method("isOpen", |c| Ok(c.push(field(c, |d| d.open)?)));
    door.method("getNorth", |c| Ok(c.push(field(c, |d| d.north)?)));
    door.method("isLocked", |c| Ok(c.push(field(c, |d| d.locked)?)));
    door.method("isLockedByKey", |c| Ok(c.push(field(c, |d| d.locked_by_key)?)));
}

/// Gives `square` to the containers of an object read from that square's
/// list when they have no source grid. The `ItemContainer` constructor for
/// a map object always sets it, but objects loaded from the map have no
/// square link here, and `ItemPicker.fillContainer` needs the source grid.
pub(crate) fn adopt_square(this: &Value, object: &IsoObjectRef, square: &Value) -> LuaResult<()> {
    let mut body = object.try_borrow_mut().map_err(|_| borrowed("IsoObject body"))?;
    if body.runtime_containers.is_none()
        && body.container.is_none()
        && body.secondary_containers.is_empty()
    {
        return Ok(());
    }
    let installed = body.install_runtime_containers(|container| {
        crate::bind_item_container::set_parent(container, this.clone());
    });
    for container in installed.iter() {
        let mut container = container
            .try_borrow_mut()
            .map_err(|_| borrowed("ItemContainer"))?;
        if container.source_grid.is_none() {
            container.source_grid =
                Some(Rc::new(crate::bind_item_container::LuaRef(square.clone())) as Rc<dyn Any>);
        }
    }
    Ok(())
}

/// `isPropaneBBQ()`: an IsoBarbecue whose sprite has `propaneTank`.
fn is_propane_bbq(object: &IsoObjectRef) -> LuaResult<bool> {
    let body = object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
    if !matches!(body.kind, ObjectKind::Barbecue(_)) {
        return Ok(false);
    }
    if body.sprite.is_none() {
        return Ok(false);
    }
    let sprites = crate::bind_sprites::manager()?;
    let sprites = sprites.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
    let sprite = body.sprite.try_read(&sprites).map_err(host_error)?;
    Ok(sprite.as_deref().is_some_and(|s| sprites.has_prop(s, "propaneTank")))
}

fn receiver_object(c: &pz_kahlua::NativeCall<'_>) -> LuaResult<IsoObjectRef> {
    let receiver = crate::expose::this::<LuaWorldObject>(c)?;
    Ok(receiver
        .as_any()
        .downcast_ref::<LuaWorldObject>()
        .unwrap()
        .object
        .clone())
}

fn opt_container(container: Option<&ContainerRef>) -> Value {
    container.map_or(Value::Nil, crate::bind_item_container::container_value)
}

/// The first container whose type equals one of `kinds` (`String.equals`:
/// a null argument matches nothing).
fn by_type(
    c: &mut pz_kahlua::NativeCall<'_>,
    kinds: &[Option<Rc<str>>],
) -> LuaResult<Option<ContainerRef>> {
    let (main, secondary) = containers(c)?;
    Ok(main.into_iter().chain(secondary).find(|container| {
        let container = container.borrow();
        kinds.iter().flatten().any(|kind| **kind == *container.kind)
    }))
}

/// `IsoObject.haveSpecialTooltip()` / `setSpecialTooltip(b)`: the
/// `specialTooltip` flag that makes the shared tooltip fire
/// `DoSpecialTooltip` for the object under the mouse.
fn register_special_tooltip(object: &crate::expose::ClassBuilder) {
    fn body(c: &pz_kahlua::NativeCall<'_>) -> LuaResult<IsoObjectRef> {
        let o = crate::expose::this::<LuaWorldObject>(c)?;
        Ok(o.as_any().downcast_ref::<LuaWorldObject>().unwrap().object.clone())
    }
    object.method("haveSpecialTooltip", |c| {
        let o = body(c)?;
        let v = o.try_borrow().map_err(|_| borrowed("IsoObject body"))?.special_tooltip;
        Ok(c.push(Value::Bool(v)))
    });
    object.method("setSpecialTooltip", |c| {
        let v = crate::expose::bool_arg(c, 1);
        body(c)?.try_borrow_mut().map_err(|_| borrowed("IsoObject body"))?.special_tooltip = v;
        Ok(0)
    });
}

pub fn object_value(object: &IsoObjectRef) -> LuaResult<Value> {
    let class = class_of(object)?;
    let userdata = USERDATA
        .try_with(|cache| -> LuaResult<Rc<LuaWorldObject>> {
            let mut cache = cache
                .try_borrow_mut()
                .map_err(|_| borrowed("world userdata cache"))?;
            let key = Rc::as_ptr(object) as usize;
            if let Some(value) = cache.get(key).and_then(|v| v.0.upgrade()) {
                if Rc::ptr_eq(&value.object, object) {
                    return Ok(value);
                }
            }
            let value = Rc::new(LuaWorldObject {
                object: Rc::clone(object),
                class,
                read_from: Cell::new(None),
            });
            cache.insert(key, WorldUserdata(Rc::downgrade(&value)));
            Ok(value)
        })
        .map_err(|_| unsupported("world userdata cache unavailable"))??;
    // Register typed userdata before erasure; cache hits retry registration.
    crate::component_gc::register_world_userdata(&userdata)
        .map_err(|error| unsupported(error.to_string()))?;
    // Registration can discover an inconsistent adopted body. It must not
    // return an old cached class as a successfully validated receiver.
    class_of(object)?;
    Ok(Value::Object(userdata))
}

/// Where an item that lies on the floor is.
pub(crate) fn world_item_square(item: &pz_inventory::shared::ItemRef) -> Option<(i32, i32, i32)> {
    let object = pz_inventory::world_item::get_world_item_ref(item).ok()??.try_handle::<IsoObject>()?;
    let object = object.try_borrow().ok()?;
    let square = object.square_slot()?.try_borrow().ok()?;
    Some((square.x, square.y, square.z))
}

pub(crate) fn get_world_item(item: &pz_inventory::shared::ItemRef) -> LuaResult<Value> {
    let owner = pz_inventory::world_item::get_world_item_ref(item).map_err(host_error)?;
    match owner {
        None => Ok(Value::Nil),
        Some(owner) => {
            let object = owner.try_handle::<IsoObject>().ok_or_else(|| {
                unsupported("InventoryItem.worldItem has an unsupported actual owner type")
            })?;
            if class_of(&object)? != WORLD_INVENTORY_OBJECT {
                return Err(unsupported(
                    "InventoryItem.worldItem is not an actual IsoWorldInventoryObject",
                ));
            }
            object_value(&object)
        }
    }
}

pub(crate) fn set_world_item(item: &pz_inventory::shared::ItemRef, value: &Value) -> LuaResult<()> {
    let object = match value {
        Value::Nil => None,
        Value::Native(_) => {
            return Err(unsupported(
                "native function concrete class in world-item argument diagnostic",
            ))
        }
        _ => {
            let object = object_from_value(value)
                .filter(|object| object.class == WORLD_INVENTORY_OBJECT)
                .ok_or_else(|| {
                    LuaError::runtime(format!(
                        "expected argument of type IsoWorldInventoryObject, got {}",
                        crate::expose::simple_name(&pz_kahlua::stdlib::java_class_name(value))
                    ))
                })?;
            class_of(&object.object)?;
            Some(EntityOwner::from_ref(&object.object))
        }
    };
    pz_inventory::world_item::set_world_item_ref(item, object.as_ref()).map_err(host_error)?;
    if let Some(object) = object.and_then(|owner| owner.try_handle::<IsoObject>()) {
        class_of(&object)?;
    }
    Ok(())
}

/// GameEntity dispatch uses the real allocation belonging to each userdata.
/// An encoded or unsupported component authority is never component absence.
pub(crate) fn fluid_component(value: &Value) -> LuaResult<Option<ComponentRef>> {
    if let Some(world) = object_from_value(value) {
        class_of(&world.object)?;
        let body = world
            .object
            .try_borrow()
            .map_err(|_| borrowed("world fluid component getter"))?;
        return body
            .components
            .get_ref(pz_entity::ComponentType::FluidContainer)
            .map_err(runtime_error);
    }
    if let Value::Object(value) = value {
        if let Some(item) =
            (&**value as &dyn Any).downcast_ref::<crate::bind_items::LuaInventoryItem>()
        {
            let body = item
                .item
                .try_borrow()
                .map_err(|_| borrowed("inventory fluid component getter"))?;
            return body.get_fluid_ref().map_err(runtime_error);
        }
    }
    Err(unsupported(
        "GameEntity getter requires an actual item or world-object userdata",
    ))
}

/// `GameEntity.hasComponent(type)` on the real allocation of each userdata.
/// An encoded component is still a component of the entity.
pub(crate) fn has_component(value: &Value, kind: pz_entity::ComponentType) -> LuaResult<bool> {
    let present = |presence| !matches!(presence, pz_entity::EntryPresence::Absent);
    if let Some(world) = object_from_value(value) {
        class_of(&world.object)?;
        let body = world
            .object
            .try_borrow()
            .map_err(|_| borrowed("world hasComponent"))?;
        return Ok(present(body.components.runtime().presence(kind)));
    }
    if let Value::Object(value) = value {
        if let Some(item) =
            (&**value as &dyn Any).downcast_ref::<crate::bind_items::LuaInventoryItem>()
        {
            let body = item
                .item
                .try_borrow()
                .map_err(|_| borrowed("inventory hasComponent"))?;
            return Ok(present(body.components.runtime().presence(kind)));
        }
    }
    Err(unsupported(
        "GameEntity getter requires an actual item or world-object userdata",
    ))
}

mod everyday;
mod position;

mod master_object;
#[cfg(test)]
mod tests;

mod sprite_edit;
mod outline;
mod thumpable;
mod construction;
mod hearth;
pub mod map_entity;
mod compost;
pub mod hutch;
mod making;
pub mod trough;
pub mod appliances;
pub mod butcher_tracks;
