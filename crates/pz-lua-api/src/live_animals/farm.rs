//! What there is on a farm: for every animal zone the feeding troughs,
//! hutches, food on the ground, water within reach, roofs, droppings and
//! corpses. The zone's squares are looked over every couple of seconds and
//! whenever something asks for it (`DesignationZoneAnimal:check()`).

use std::collections::HashMap;
use std::rc::{Rc, Weak};

use pz_inventory::item::{InventoryItem, ItemKind};
use pz_inventory::shared::ItemRef;
use pz_world::designation::{DesignationList, DesignationZoneRef};
use pz_world::objects::ObjectKind;
use pz_world::{IsoCell, IsoObject, IsoObjectRef, IsoSpriteManager};

type Pos = (i32, i32, i32);

/// The ground of one animal zone.
#[derive(Default)]
pub struct Yard {
    pub troughs: Vec<IsoObjectRef>,
    pub hutches: Vec<IsoObjectRef>,
    /// World items an animal could eat or drink from.
    pub food: Vec<IsoObjectRef>,
    pub near_water: Vec<Pos>,
    pub roofs: Vec<Pos>,
    pub corpses: Vec<Pos>,
    pub dung: i32,
    pub feathers: i32,
}

#[derive(Default)]
pub struct Farm {
    yards: HashMap<usize, (Weak<std::cell::RefCell<pz_world::designation::DesignationZone>>, Yard)>,
    pub looked_at: Option<std::time::Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub w: i32,
    pub h: i32,
}

impl Bounds {
    pub fn of(zone: &DesignationZoneRef) -> Option<Bounds> {
        let z = zone.try_borrow().ok()?;
        Some(Bounds { x: z.x, y: z.y, z: z.z, w: z.w, h: z.h })
    }
    pub fn contains(&self, (x, y, z): Pos) -> bool {
        z == self.z && x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    /// Whether the two zones overlap or share a side.
    fn touches(&self, o: &Bounds) -> bool {
        let gap = |a: i32, aw: i32, b: i32, bw: i32| (b - (a + aw)).max(a - (b + bw));
        let (gx, gy) = (gap(self.x, self.w, o.x, o.w), gap(self.y, self.h, o.y, o.h));
        self.z == o.z && gx <= 0 && gy <= 0 && (gx < 0 || gy < 0)
    }
}

/// The animal zones of the world.
pub fn zones() -> Vec<DesignationZoneRef> {
    crate::bind_designation::animal_zones().unwrap_or_default()
}

/// `getAllDZones(list, zone, null)`: `zone` and every zone that can be
/// reached from it through zones that touch.
pub fn connected(zone: &DesignationZoneRef) -> Vec<DesignationZoneRef> {
    let mut left: Vec<(DesignationZoneRef, Bounds)> = zones()
        .into_iter()
        .filter(|z| !Rc::ptr_eq(z, zone))
        .filter_map(|z| Bounds::of(&z).map(|b| (z, b)))
        .collect();
    let Some(first) = Bounds::of(zone) else { return Vec::new() };
    let mut out = vec![(zone.clone(), first)];
    let mut i = 0;
    while i < out.len() {
        let here = out[i].1;
        let (near, rest): (Vec<_>, Vec<_>) = left.into_iter().partition(|(_, b)| here.touches(b));
        out.extend(near);
        left = rest;
        i += 1;
    }
    out.into_iter().map(|(z, _)| z).collect()
}

/// The live animals that stand in one of `zones`.
pub fn animals_in(zones: &[DesignationZoneRef]) -> Vec<crate::bind_character_sim::LuaGameCharacterRef> {
    let bounds: Vec<Bounds> = zones.iter().filter_map(Bounds::of).collect();
    let mut list = super::current().map(|live| live.list()).unwrap_or_default();
    list.retain(|a| {
        a.try_borrow().is_ok_and(|a| {
            let at = (a.vars.x.floor() as i32, a.vars.y.floor() as i32, a.vars.z.floor() as i32);
            a.path.vehicle.is_none() && bounds.iter().any(|b| b.contains(at))
        })
    });
    list
}

fn feed_type(item: &InventoryItem) -> Option<String> {
    let sm = crate::bind_registry::shared_script_manager();
    let script = pz_characters::character::items::script_item(&sm, item)?;
    let feed = script.borrow().animal_feed_type.clone();
    feed.filter(|t| !t.is_empty())
}

/// `item:getAnimalFeedType()`.
pub fn animal_feed_type(item: &InventoryItem) -> Option<String> {
    feed_type(item)
}

/// `item.isPureWater(true)`.
pub fn holds_only_water(item: &InventoryItem) -> bool {
    let Ok(Some(component)) = item.components.get_ref(pz_entity::ComponentType::FluidContainer) else { return false };
    let Ok(body) = component.try_borrow() else { return false };
    body.fluid().is_some_and(only_water)
}

/// Whether there is something in it and all of it is water, clean or not.
pub fn only_water(fluid: &pz_entity::fluids::FluidContainer) -> bool {
    !fluid.fluids.is_empty()
        && fluid.fluids.iter().all(|f| {
            f.fluid.as_ref().is_some_and(|f| matches!(f.name().as_str(), "Water" | "TaintedWater" | "CarbonatedWater"))
        })
}

/// `DesignationZoneAnimal.isItemFood(item)`.
pub fn is_food(item: &InventoryItem) -> bool {
    matches!(item.kind, ItemKind::Food(_)) || feed_type(item).is_some() || holds_only_water(item)
}

/// `isItemDung(item)`.
pub fn is_dung(item: &InventoryItem) -> bool {
    item.get_type().starts_with("Dung_")
}

/// `isItemFeather(item)`.
pub fn is_feather(item: &InventoryItem) -> bool {
    item.get_type().ends_with("Feather")
}

/// The item an object on the floor holds.
pub fn floor_item(object: &IsoObject) -> Option<ItemRef> {
    match &object.kind {
        ObjectKind::WorldInventory(floor) => floor.borrow().item.item_ref(),
        _ => None,
    }
}

impl Farm {
    /// Looks the zone over.
    pub fn look_at(&mut self, zone: &DesignationZoneRef, cell: &IsoCell, sprites: &IsoSpriteManager) {
        let Some(b) = Bounds::of(zone) else { return };
        let yard = look_over(b, cell, sprites);
        self.yards.insert(Rc::as_ptr(zone) as usize, (Rc::downgrade(zone), yard));
        // What the zone itself keeps, for whoever reads its fields.
        if let Ok(mut z) = zone.try_borrow_mut() {
            let yard = &self.yards[&(Rc::as_ptr(zone) as usize)].1;
            z.nb_of_dung = yard.dung;
            z.nb_of_feather = yard.feathers;
            let owners = |list: &Option<pz_world::designation::DesignationListRef>, objects: &[IsoObjectRef]| {
                if let Some(Ok(mut list)) = list.as_ref().map(|l| l.try_borrow_mut()) {
                    if let DesignationList::Owners(o) = &mut *list {
                        *o = objects.iter().map(pz_entity::EntityOwner::from_ref).collect();
                    }
                }
            };
            owners(&z.troughs, &yard.troughs);
            owners(&z.hutchs, &yard.hutches);
        }
    }

    /// Nothing is known any more: it is all looked over when next asked for.
    pub fn forget(&mut self) {
        self.yards.clear();
    }

    /// Forgets the zones that are gone.
    pub fn prune(&mut self) {
        self.yards.retain(|_, (zone, _)| zone.strong_count() > 0);
    }

    pub fn yard(&self, zone: &DesignationZoneRef) -> Option<&Yard> {
        self.yards.get(&(Rc::as_ptr(zone) as usize)).map(|(_, y)| y)
    }

    pub fn yard_mut(&mut self, zone: &DesignationZoneRef) -> Option<&mut Yard> {
        self.yards.get_mut(&(Rc::as_ptr(zone) as usize)).map(|(_, y)| y)
    }

    /// An item is no longer on the ground.
    pub fn food_gone(&mut self, object: &IsoObjectRef) {
        for (_, yard) in self.yards.values_mut() {
            yard.food.retain(|f| !Rc::ptr_eq(f, object));
        }
    }
}

fn look_over(b: Bounds, cell: &IsoCell, sprites: &IsoSpriteManager) -> Yard {
    let mut yard = Yard::default();
    let water = sprites.tables.flag.water;
    let is_water = |x: i32, y: i32| {
        cell.get_grid_square(x, y, b.z).is_some_and(|s| s.try_borrow().is_ok_and(|s| s.has(water)))
    };
    for y in b.y..b.y + b.h {
        for x in b.x..b.x + b.w {
            let Some(square) = cell.get_grid_square(x, y, b.z) else { continue };
            let Ok(sq) = square.try_borrow() else { continue };
            if sq.have_roof {
                yard.roofs.push((x, y, b.z));
            }
            if !sq.has(water) && [(0, -1), (1, 0), (0, 1), (-1, 0)].iter().any(|(dx, dy)| is_water(x + dx, y + dy)) {
                yard.near_water.push((x, y, b.z));
            }
            for slot in &sq.objects {
                let object = slot.ref_handle();
                let Ok(o) = object.try_borrow() else { continue };
                match &o.kind {
                    ObjectKind::FeedingTrough(t) if !(t.linked_x > 0 && t.linked_y > 0) => {
                        yard.troughs.push(object.clone());
                    }
                    ObjectKind::Hutch(h) if h.master.is_some() => yard.hutches.push(object.clone()),
                    ObjectKind::WorldInventory(_) => {
                        let Some(item) = floor_item(&o) else { continue };
                        let Ok(item) = item.try_borrow() else { continue };
                        if is_food(&item) {
                            yard.food.push(object.clone());
                        }
                        yard.dung += is_dung(&item) as i32;
                        yard.feathers += is_feather(&item) as i32;
                    }
                    _ => (),
                }
            }
            yard.corpses.extend(sq.static_moving.iter().map(|_| (x, y, b.z)));
        }
    }
    yard
}

/// `getFullZoneSize()`.
pub fn full_size(zone: &DesignationZoneRef) -> i32 {
    connected(zone).iter().filter_map(Bounds::of).map(|b| b.w * b.h).sum()
}

impl Farm {
    /// Every item on the ground of every zone.
    pub fn food(&self) -> impl Iterator<Item = &IsoObjectRef> {
        self.yards.values().flat_map(|(_, y)| &y.food)
    }
}
