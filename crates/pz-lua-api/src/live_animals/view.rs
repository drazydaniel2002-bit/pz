//! The world as one animal sees it: [`AnimalWorld`] over the loaded cell
//! and the farm. What needs the Lua thread or the list of animals is left
//! to [`super::settle`].

use std::rc::Rc;

use pz_characters::pz_animals::env::{AnimalZoneJunction, EggHatch, FeedItem, FeedItemKind};
use pz_characters::pz_animals::population::zone;
use pz_characters::pz_animals::{
    character_ref, square_ref, square_ref_xyz, Animal, AnimalCharacter, AnimalWorld, NewAnimal, ObjectRef,
};
use pz_characters::CharacterList;
use pz_inventory::item::{EggData, InventoryItem, ItemKind};
use pz_inventory::shared::{ContainerRef, ItemRef};
use pz_world::objects::{HutchMaster, HutchRuntime, ObjectKind};
use pz_world::{IsoObjectRef, SquareRef};
use pz_world_states::{AnimalSurroundings, Env};

use super::farm::{self, floor_item, Yard};
use super::{LiveAnimals, Todo};
use crate::bind_characters::LuaItem;
use crate::bind_world_object::{hutch, trough};

type Pos = (i32, i32, i32);

/// How many live animals there may be before no more are born.
const TOO_MANY: usize = 600;

/// [`AnimalWorld`] for the animal `me`.
pub struct AnimalView<'a> {
    pub live: &'a LiveAnimals,
    pub around: AnimalSurroundings<'a>,
    pub me: i32,
    /// Where the animal is.
    pub at: Option<Pos>,
    /// The animal's logic while [`AnimalWorld::animal_mut`] lends it.
    lent: Option<(i32, Box<Animal>)>,
}

/// A character id out of its handle.
pub fn character_id(r: ObjectRef) -> Option<i32> {
    (r >> 62 == 1).then_some(r as u32 as i32)
}

fn vehicle(r: ObjectRef) -> Option<pz_vehicles::vehicle::VehicleRef> {
    pz_vehicles::manager::vehicle_by_id(r as u16 as i16)
}

fn centre((x, y, _): Pos) -> (f32, f32) {
    (x as f32 + 0.5, y as f32 + 0.5)
}

pub(crate) fn position(object: &IsoObjectRef) -> Option<Pos> {
    let o = object.try_borrow().ok()?;
    let sq = o.square_slot()?.try_borrow().ok()?;
    Some((sq.x, sq.y, sq.z))
}

/// The fluid container component of an item.
pub fn item_fluid(item: &InventoryItem) -> Option<pz_entity::runtime::ComponentRef> {
    item.components.get_ref(pz_entity::ComponentType::FluidContainer).ok().flatten()
}

pub(super) fn with_hutch<R>(object: &IsoObjectRef, f: impl FnOnce(&mut HutchMaster, &mut HutchRuntime) -> R) -> Option<R> {
    hutch::in_hutch(object, |h, r| h.master.as_mut().map(|m| f(m, r))).ok().flatten()
}

impl<'a> AnimalView<'a> {
    pub fn new(live: &'a LiveAnimals, around: AnimalSurroundings<'a>, me: i32, at: Option<Pos>) -> Self {
        AnimalView { live, around, me, at, lent: None }
    }

    fn square(&self, r: ObjectRef) -> Option<SquareRef> {
        let (x, y, z) = square_ref_xyz(r)?;
        self.around.cell.get_grid_square(x, y, z)
    }

    fn env(&self) -> Env<'_> {
        Env::new(self.around.cell, self.around.sprites, self.around.meta)
    }

    /// The farm's knowledge of a zone.
    fn yard<R: Default>(&self, zone: ObjectRef, f: impl FnOnce(&Yard) -> R) -> R {
        let Some(zone) = self.live.zone(zone) else { return R::default() };
        let mut farm = self.live.farm.borrow_mut();
        if farm.yard(&zone).is_none() {
            farm.look_at(&zone, self.around.cell, self.around.sprites);
        }
        farm.yard(&zone).map(f).unwrap_or_default()
    }

    fn animal_zone(&self, (msb, lsb): (i64, i64)) -> Option<pz_world::zones::ZoneId> {
        zone::zone_by_uuid(self.around.meta, msb, lsb)
    }

    fn trough_container(&self, object: &IsoObjectRef) -> Option<ContainerRef> {
        crate::bind_world_object::main_container(object).ok().flatten()
    }

    fn vehicle_id(&self) -> Option<i16> {
        self.live.vehicles.borrow().get(&self.me).copied()
    }

    /// The other live animals, wherever the update has them.
    fn animals_where(&self, wanted: impl Fn(&Animal, (f32, f32, f32)) -> bool) -> Vec<ObjectRef> {
        let mut out = Vec::new();
        let list = self.around.characters.as_deref().and_then(|c| c.downcast_ref::<CharacterList<LuaItem>>());
        let mut look = |c: &crate::bind_character_sim::LuaGameCharacter| {
            if let Some(f) = c.animal_fields() {
                if f.exists_in_world && wanted(&f.animal, (c.vars.x, c.vars.y, c.vars.z)) {
                    out.push(character_ref(c.id));
                }
            }
        };
        match list {
            Some(list) => list.iter().for_each(|c| look(c)),
            None => {
                for a in self.live.list() {
                    if let Ok(a) = a.try_borrow() {
                        look(&a);
                    }
                }
            }
        }
        out
    }

    fn give_back(&mut self) {
        let Some((id, animal)) = self.lent.take() else { return };
        let list = self.around.characters.as_deref_mut().and_then(|c| c.downcast_mut::<CharacterList<LuaItem>>());
        if let Some(f) = list
            .and_then(|l| l.iter_mut().rev().find(|c| c.id == id))
            .and_then(|c| c.animal_fields_mut())
        {
            f.animal = *animal;
        }
    }

    pub(crate) fn feed_kind(item: &InventoryItem) -> FeedItemKind {
        match &item.kind {
            ItemKind::Food(f) => {
                let sm = crate::bind_registry::shared_script_manager();
                let food_type = pz_characters::character::items::script_item(&sm, item)
                    .and_then(|s| s.borrow().food_type.clone());
                FeedItemKind::Food {
                    food_type,
                    rotten: item.is_rotten(),
                    hunger_change: item.get_hunger_change(),
                    hung_change: f.hung_change,
                    thirst_change: f.thirst_change,
                }
            }
            _ if crate::bind_items::class_of(item) == "zombie.inventory.types.DrainableComboItem" => {
                FeedItemKind::Drainable { current_uses: item.get_current_uses() }
            }
            _ => FeedItemKind::Other,
        }
    }
}

impl Drop for AnimalView<'_> {
    fn drop(&mut self) {
        self.give_back();
    }
}

impl AnimalWorld for AnimalView<'_> {
    fn is_raining(&self) -> bool {
        crate::bind_climate::shared_game_time().try_borrow().is_ok_and(|t| t.climate.get_rain_intensity() > 0.0)
    }
    fn puddles_size(&self) -> f32 {
        crate::bind_puddles::shared_puddles().try_borrow().map_or(0.0, |p| p.state.puddles_size.get())
    }

    // ---- the trails of the wild animals ----

    fn animal_zone_exists(&self, msb: i64, lsb: i64) -> bool {
        self.animal_zone((msb, lsb)).is_some()
    }
    fn animal_zone_action(&self, z: (i64, i64)) -> Option<String> {
        zone::action(self.around.meta.zone(self.animal_zone(z)?)).map(str::to_string)
    }
    fn animal_zone_closest_point_on_polyline(&self, z: (i64, i64), x: f32, y: f32) -> f32 {
        self.animal_zone(z).map_or(0.0, |id| {
            zone::closest_point_on_polyline(self.around.meta.zone(id), x, y, &mut (0.0, 0.0))
        })
    }
    fn animal_zone_polyline_length(&self, z: (i64, i64)) -> f32 {
        self.animal_zone(z).map_or(1.0, |id| zone::polyline_length(self.around.meta.zone(id)))
    }
    fn animal_zone_junctions_between(&self, z: (i64, i64), t1: f32, t2: f32) -> Vec<AnimalZoneJunction> {
        let Some(id) = self.animal_zone(z) else { return Vec::new() };
        let meta = self.around.meta;
        let ends = |zone: &pz_world::zones::Zone, index: i32| {
            let n = (zone.points.len() / 2) as i32;
            (index == 0, n > 0 && index == n - 1)
        };
        zone::junctions_between(meta, id, t1, t2)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|j| {
                let other = meta.zone(j.zone_other);
                let uuid = other.id?;
                let (first1, last1) = ends(meta.zone(id), j.point_index_self);
                let (first2, last2) = ends(other, j.point_index_other);
                Some(AnimalZoneJunction {
                    zone_other: (uuid.msb, uuid.lsb),
                    point_index_other: j.point_index_other,
                    first_point_on_zone1: first1,
                    last_point_on_zone1: last1,
                    first_point_on_zone2: first2,
                    last_point_on_zone2: last2,
                })
            })
            .collect()
    }
    fn animal_zone_distance_of_point_from_start(&self, z: (i64, i64), index: i32) -> f32 {
        self.animal_zone(z)
            .map_or(0.0, |id| zone::distance_of_point_from_start(self.around.meta.zone(id), index))
    }
    fn animal_zone_point_on_polyline(&self, z: (i64, i64), t: f32) -> (f32, f32) {
        self.animal_zone(z).map_or((0.0, 0.0), |id| zone::point_on_polyline(self.around.meta.zone(id), t).1)
    }
    fn animal_zone_direction_on_polyline(&self, z: (i64, i64), t: f32) -> (f32, f32) {
        self.animal_zone(z)
            .and_then(|id| zone::direction_on_polyline(self.around.meta.zone(id), t))
            .unwrap_or((1.0, 0.0))
    }

    // ---- the zones of the farm ----

    fn zone_at(&self, x: f32, y: f32, z: f32) -> Option<ObjectRef> {
        let at = (x.floor() as i32, y.floor() as i32, z.floor() as i32);
        let zone = crate::bind_designation::animal_zone_at(at).ok().flatten()?;
        Some(self.live.zone_handle(&zone))
    }
    fn connected_zones(&self, zone: Option<ObjectRef>) -> Vec<ObjectRef> {
        let Some(zone) = zone.and_then(|z| self.live.zone(z)) else { return Vec::new() };
        farm::connected(&zone).iter().map(|z| self.live.zone_handle(z)).collect()
    }
    fn zone_full_size(&self, zone: ObjectRef) -> i32 {
        let Some(zone) = self.live.zone(zone) else { return 0 };
        farm::full_size(&zone)
    }
    fn zone_dung_count(&self, zone: ObjectRef) -> i32 {
        self.yard(zone, |y| y.dung)
    }
    fn zone_feather_count(&self, zone: ObjectRef) -> i32 {
        self.yard(zone, |y| y.feathers)
    }
    fn zone_random_square(&mut self, zone: ObjectRef, rand: &mut dyn pz_world::GameRand) -> Option<ObjectRef> {
        let b = farm::Bounds::of(&self.live.zone(zone)?)?;
        let (x, y) = (b.x + rand.next(b.w), b.y + rand.next(b.h));
        self.around.cell.get_grid_square(x, y, b.z).map(|_| square_ref(x, y, b.z))
    }
    fn zone_troughs(&self, zone: ObjectRef) -> Vec<ObjectRef> {
        self.yard(zone, |y| y.troughs.iter().map(|t| self.live.object_handle(t)).collect())
    }
    fn zone_food_on_ground(&self, zone: ObjectRef) -> Vec<ObjectRef> {
        self.yard(zone, |y| y.food.iter().map(|t| self.live.object_handle(t)).collect())
    }
    fn zone_remove_food_on_ground(&mut self, _zone: ObjectRef, item: ObjectRef) {
        if let Some(object) = self.live.object(item) {
            self.live.farm.borrow_mut().food_gone(&object);
        }
    }
    fn zone_first_near_water_square(&self, zone: ObjectRef) -> Option<ObjectRef> {
        self.yard(zone, |y| y.near_water.first().map(|&(x, y, z)| square_ref(x, y, z)))
    }
    fn zone_animals(&self, zone: ObjectRef) -> Vec<ObjectRef> {
        self.animals_where(|a, _| a.d_zone == Some(zone))
    }
    fn zone_hutches(&self, zone: ObjectRef) -> Vec<(ObjectRef, String)> {
        self.connected_zones(Some(zone))
            .into_iter()
            .flat_map(|z| self.yard(z, |y| y.hutches.clone()))
            .map(|h| (self.live.object_handle(&h), hutch::kind(&h).unwrap_or_default()))
            .collect()
    }
    fn zone_roof_areas(&self, zone: ObjectRef) -> Vec<(f32, f32, f32)> {
        self.yard(zone, |y| y.roofs.iter().map(|&(x, y, z)| (x as f32, y as f32, z as f32)).collect())
    }
    fn zone_near_water_squares_connected(&self, zone: ObjectRef) -> Vec<ObjectRef> {
        self.connected_zones(Some(zone))
            .into_iter()
            .flat_map(|z| self.yard(z, |y| y.near_water.iter().map(|&(x, y, z)| square_ref(x, y, z)).collect::<Vec<_>>()))
            .collect()
    }
    fn zone_animals_connected(&self, zone: ObjectRef) -> Vec<ObjectRef> {
        let zones = self.connected_zones(Some(zone));
        self.animals_where(|a, _| a.d_zone.is_some_and(|z| zones.contains(&z)))
    }

    // ---- squares and items ----

    fn square_is_free(&self, square: ObjectRef) -> bool {
        self.square(square).is_some_and(|s| s.try_borrow().is_ok_and(|s| self.env().is_free(&s)))
    }
    fn create_item(&mut self, full_type: &str) -> Option<ObjectRef> {
        let item = crate::bind_items::try_create_item_host(full_type, 1.0).ok().flatten()?;
        let handle = self.live.item_handle(&item);
        self.live.made.borrow_mut().push(item);
        Some(handle)
    }
    fn scale_item_weight(&mut self, item: ObjectRef, factor: f32) {
        if let Some(item) = self.live.item(item) {
            let mut item = item.borrow_mut();
            item.weight *= factor;
            item.actual_weight = item.weight;
            item.custom_weight = true;
        }
    }
    fn add_world_item(&mut self, square: ObjectRef, item: ObjectRef, x: f32, y: f32, z: f32) {
        if let (Some(square), Some(item)) = (square_ref_xyz(square), self.live.item(item)) {
            self.live.later(Todo::Drop { square, item, x, y, z });
        }
    }
    fn set_egg_hatch(&mut self, item: ObjectRef, hatch: EggHatch) {
        let Some(item) = self.live.item(item) else { return };
        let mut item = item.borrow_mut();
        let ItemKind::Food(food) = &mut item.kind else { return };
        food.fertilized = true;
        food.base_hunger = hatch.base_hunger;
        food.hung_change = hatch.hung_change;
        food.egg = Some(EggData {
            time_to_hatch: hatch.time_to_hatch,
            fertilized_time: 0,
            animal_hatch: hatch.animal_hatch.unwrap_or_default(),
            animal_hatch_breed: hatch.animal_hatch_breed.unwrap_or_default(),
            genome: hatch.genome.iter().map(|(_, g)| super::settle::saved_gene(g)).collect(),
            mother_id: hatch.mother_id,
        });
    }
    fn world_item(&self, object: ObjectRef) -> Option<(ObjectRef, bool)> {
        let object = self.live.object(object)?;
        let o = object.try_borrow().ok()?;
        let item = floor_item(&o)?;
        let there = o.square_slot().is_some() && !self.live.is_eaten(&item);
        Some((self.live.item_handle(&item), there))
    }
    fn feed_item(&self, item: ObjectRef) -> Option<FeedItem> {
        let item = self.live.item(item).filter(|i| !self.live.is_eaten(i))?;
        let i = item.try_borrow().ok()?;
        let milk = item_fluid(&i).is_some_and(|c| {
            c.try_borrow().is_ok_and(|c| {
                c.fluid().is_some_and(|f| {
                    !f.fluids.is_empty()
                        && f.fluids.iter().all(|f| f.fluid.as_ref().is_some_and(|f| f.name().ends_with("Milk")))
                })
            })
        });
        let trough = i.container_slot().and_then(|c| {
            let parent = crate::bind_item_container::parent_of(&*c.try_borrow().ok()?);
            let object = crate::bind_world_object::object_from_value(&parent)?.object.clone();
            let is_trough = matches!(object.try_borrow().ok()?.kind, ObjectKind::FeedingTrough(_));
            is_trough.then(|| self.live.object_handle(&object))
        });
        Some(FeedItem {
            full_type: i.get_full_type(),
            animal_feed_type: farm::animal_feed_type(&i),
            kind: Self::feed_kind(&i),
            pure_milk: milk,
            in_trough: trough,
        })
    }
    fn food_set_changes(&mut self, item: ObjectRef, hung_change: f32, thirst_change: f32) {
        if let Some(item) = self.live.item(item) {
            if let ItemKind::Food(f) = &mut item.borrow_mut().kind {
                f.hung_change = hung_change;
                f.thirst_change = thirst_change;
            }
        }
    }
    fn drainable_use(&mut self, item: ObjectRef) {
        if let Some(item) = self.live.item(item) {
            let mut item = item.borrow_mut();
            let left = item.get_current_uses() - 1;
            item.set_current_uses(left.max(0));
        }
    }
    fn remove_fluid(&mut self, item: ObjectRef, amount: f32) -> bool {
        let Some(fluid) = self.live.item(item).and_then(|i| item_fluid(&i.borrow())) else { return true };
        crate::bind_fluid_container::moves::change(&fluid, |f, _| {
            f.take(amount);
            f.fluids.is_empty()
        })
        .unwrap_or(true)
    }
    fn fluid_empty(&self, item: ObjectRef) -> bool {
        let Some(fluid) = self.live.item(item).and_then(|i| item_fluid(&i.borrow())) else { return true };
        let empty = fluid.try_borrow().map_or(true, |c| c.fluid().is_none_or(|f| f.fluids.is_empty()));
        empty
    }
    fn consume_item(&mut self, item: ObjectRef, on_ground: bool, _drainable: bool) {
        let Some(item) = self.live.item(item) else { return };
        if self.live.is_eaten(&item) {
            return;
        }
        let object = on_ground.then(|| self.object_of(&item)).flatten();
        if let Some(object) = &object {
            self.live.farm.borrow_mut().food_gone(object);
        }
        self.live.eaten.borrow_mut().push(item.clone());
        self.live.later(Todo::Eaten { item, on_ground: object });
    }
    fn container_add_item(&mut self, _container: ObjectRef, item: ObjectRef) {
        // An animal somebody carries drops it at their feet.
        if let (Some(square), Some(item)) = (self.at, self.live.item(item)) {
            self.live.later(Todo::Drop { square, item, x: 0.5, y: 0.5, z: 0.0 });
        }
    }

    // ---- troughs ----

    fn trough_eaten_from(&mut self, trough: ObjectRef) {
        if let Some(trough) = self.live.object(trough) {
            self.live.later(Todo::TroughChanged { trough, water: false });
        }
    }
    fn trough_items(&self, trough: ObjectRef) -> Vec<ObjectRef> {
        let Some(container) = self.live.object(trough).and_then(|t| self.trough_container(&t)) else {
            return Vec::new();
        };
        let items: Vec<ItemRef> = container.try_borrow().map(|c| c.items.to_vec()).unwrap_or_default();
        items.iter().filter(|i| !self.live.is_eaten(i)).map(|i| self.live.item_handle(i)).collect()
    }
    fn trough_water(&self, trough: ObjectRef) -> f32 {
        let fluid = self.live.object(trough).and_then(|t| trough::fluid(&t).ok().flatten());
        fluid.and_then(|f| crate::bind_fluid_container::amount(&f).ok()).unwrap_or(0.0)
    }
    fn trough_remove_water(&mut self, trough: ObjectRef, amount: f32) {
        let Some(object) = self.live.object(trough) else { return };
        if let Ok(Some(fluid)) = trough::fluid(&object) {
            let _ = crate::bind_fluid_container::moves::change(&fluid, |f, _| f.take(amount));
            self.live.later(Todo::TroughChanged { trough: object, water: true });
        }
    }
    fn trough_square(&self, trough: ObjectRef) -> Option<ObjectRef> {
        let (x, y, z) = position(&self.live.object(trough)?)?;
        Some(square_ref(x, y, z))
    }
    fn trough_position(&self, trough: ObjectRef) -> Option<(f32, f32, f32, bool)> {
        let object = self.live.object(trough)?;
        let (x, y, z) = position(&object)?;
        let north = matches!(&object.try_borrow().ok()?.kind, ObjectKind::FeedingTrough(t) if t.north);
        Some((x as f32, y as f32, z as f32, north))
    }
    fn trough_has_container(&self, trough: ObjectRef) -> bool {
        self.live.object(trough).is_some_and(|t| t.try_borrow().is_ok_and(|t| t.has_main_container()))
    }
    fn facing_position(&self, obj: ObjectRef, from_x: f32, from_y: f32) -> Option<(f32, f32)> {
        let object = self.live.object(obj)?;
        let at = position(&object)?;
        let linked = {
            let o = object.try_borrow().ok()?;
            match &o.kind {
                ObjectKind::WorldInventory(f) => {
                    let f = f.borrow();
                    return Some((at.0 as f32 + f.xoff, at.1 as f32 + f.yoff));
                }
                ObjectKind::FeedingTrough(_) => true,
                _ => false,
            }
        };
        let mut best = centre(at);
        if linked {
            // The part of the trough that is nearest.
            let far = |(x, y): (f32, f32)| (x - from_x).powi(2) + (y - from_y).powi(2);
            for (dx, dy) in (-2..=2).flat_map(|dx| (-2..=2).map(move |dy| (dx, dy))) {
                let Some(sq) = self.around.cell.get_grid_square(at.0 + dx, at.1 + dy, at.2) else { continue };
                let Ok(sq) = sq.try_borrow() else { continue };
                let part = sq.objects.iter().any(|o| {
                    o.try_borrow().is_ok_and(|o| {
                        matches!(&o.kind, ObjectKind::FeedingTrough(t) if (t.linked_x, t.linked_y) == (at.0, at.1))
                    })
                });
                let here = centre((sq.x, sq.y, sq.z));
                if part && far(here) < far(best) {
                    best = here;
                }
            }
        }
        Some(best)
    }
    fn floor_facing_position(&self, square: ObjectRef, _x: f32, _y: f32) -> Option<(f32, f32)> {
        self.square(square)?;
        square_ref_xyz(square).map(centre)
    }

    // ---- what the ground is like ----

    fn remove_grass(&mut self, square: ObjectRef) {
        if let Some(pos) = square_ref_xyz(square) {
            self.live.later(Todo::GrassGone(pos));
        }
    }
    fn square_has_water_object(&self, square: ObjectRef) -> bool {
        let water = self.around.sprites.tables.flag.water;
        self.square(square).is_some_and(|s| s.try_borrow().is_ok_and(|s| s.has(water)))
    }
    fn square_has_puddle_floor(&self, square: ObjectRef) -> bool {
        if self.puddles_size() <= 0.0 {
            return false;
        }
        let f = &self.around.sprites.tables.flag;
        self.square(square)
            .is_some_and(|s| s.try_borrow().is_ok_and(|s| s.has(f.exterior) && s.has(f.solidfloor) && !s.has(f.water)))
    }
    fn square_has_grass_floor(&self, square: ObjectRef) -> bool {
        let Some(sq) = self.square(square) else { return false };
        let Ok(sq) = sq.try_borrow() else { return false };
        let named = |prefixes: &[&str]| {
            sq.objects.iter().any(|o| {
                let Ok(o) = o.try_borrow() else { return false };
                let sprite = o.sprite.tile_projection();
                sprite.and_then(|s| self.around.sprites.sprites.get(s)).and_then(|s| s.name.as_deref()).is_some_and(
                    |name| prefixes.iter().any(|p| name.starts_with(p)),
                )
            })
        };
        named(&["blends_natural_01"]) && named(&["e_newgrass_", "blends_grassoverlays_"])
    }
    fn add_blood_splat(&mut self, square: ObjectRef, x: f32, y: f32, z: f32, kind: i32) {
        if square_ref_xyz(square).is_none() {
            return;
        }
        let age = crate::bind_climate::shared_game_time().try_borrow().map_or(0.0, |t| t.world_age_hours());
        let (wx, wy) = ((x.floor() as i32).div_euclid(8), (y.floor() as i32).div_euclid(8));
        let sprites = &*self.around.sprites;
        if let Some(chunk) = self.around.cell.chunks.get_mut(&(wx, wy)) {
            chunk.add_blood_splat(x, y, z, kind, age, |sq| sq.treat_as_solid_floor(sprites));
        }
    }
    fn under_open_sky(&self) -> bool {
        let Some((x, y, z)) = self.at else { return false };
        self.around.cell.get_grid_square(x, y, z).is_some_and(|s| s.try_borrow().is_ok_and(|s| !s.have_roof))
    }
    fn world_item_square(&self, item: ObjectRef) -> Option<ObjectRef> {
        let (x, y, z) = position(&self.live.object(item)?)?;
        Some(square_ref(x, y, z))
    }
    fn world_item_use_fluid(&mut self, object: ObjectRef, amount: f32) -> bool {
        let Some((item, _)) = self.world_item(object) else { return false };
        !self.remove_fluid(item, amount)
    }
    fn world_item_is_pure_water(&self, object: ObjectRef) -> bool {
        let Some(item) = self.world_item(object).and_then(|(i, _)| self.live.item(i)) else { return false };
        let water = item.try_borrow().is_ok_and(|i| farm::holds_only_water(&i));
        water
    }

    // ---- hutches ----

    fn hutch_dirt(&self, h: ObjectRef) -> f32 {
        self.live.object(h).and_then(|h| with_hutch(&h, |m, _| m.hutch_dirt)).unwrap_or(0.0)
    }
    fn set_hutch_dirt(&mut self, h: ObjectRef, dirt: f32) {
        if let Some(h) = self.live.object(h) {
            with_hutch(&h, |m, _| m.hutch_dirt = dirt.clamp(0.0, 100.0));
        }
    }
    fn hutch_door_closed(&self, h: ObjectRef) -> bool {
        self.live.object(h).and_then(|h| with_hutch(&h, |m, _| !m.open)).unwrap_or(false)
    }
    fn hutch_has_room_for_eggs(&self, h: ObjectRef) -> bool {
        self.live
            .object(h)
            .and_then(|h| with_hutch(&h, |m, _| m.nest_boxes.iter().any(|b| b.eggs.len() < super::settle::EGGS_PER_NEST)))
            .unwrap_or(false)
    }
    fn hutch_add_meta_egg(&mut self, h: ObjectRef) -> bool {
        self.lay_in_nest(h)
    }
    fn hutch_add_animal_in_nest_box(&mut self, h: ObjectRef) -> bool {
        self.lay_in_nest(h)
    }
    fn hutch_kill_animal(&mut self, h: ObjectRef) {
        if let Some(hutch) = self.live.object(h) {
            self.live.later(Todo::DiesInHutch { hutch, animal: self.me });
        }
    }
    fn hutch_enter_square(&self, h: ObjectRef) -> Option<(ObjectRef, i32, i32, i32)> {
        let (x, y, z) = position(&self.live.object(h)?)?;
        let (dx, dy) = self.hutch_enter_spot(h);
        Some((square_ref(x + dx, y + dy, z), x + dx, y + dy, z))
    }
    fn hutch_inside_count(&self, h: ObjectRef) -> i32 {
        self.live.object(h).and_then(|h| with_hutch(&h, |m, _| m.animals.len() as i32)).unwrap_or(0)
    }
    fn hutch_max_animals(&self, h: ObjectRef) -> i32 {
        self.live.object(h).map_or(0, |h| hutch::number(&h, "maxAnimals"))
    }
    fn hutch_toggle_door(&mut self, h: ObjectRef) {
        if let Some(h) = self.live.object(h) {
            self.live.later(Todo::ToggleHutch(h));
        }
    }
    fn hutch_square(&self, h: ObjectRef) -> Option<ObjectRef> {
        let (x, y, z) = position(&self.live.object(h)?)?;
        Some(square_ref(x, y, z))
    }
    fn hutch_enter_spot(&self, h: ObjectRef) -> (i32, i32) {
        self.live
            .object(h)
            .map_or((0, 0), |h| (hutch::number(&h, "enterSpotX"), hutch::number(&h, "enterSpotY")))
    }
    fn hutch_add_animal_inside(&mut self, h: ObjectRef) -> bool {
        let Some(hutch) = self.live.object(h) else { return false };
        let entering = self
            .live
            .todo
            .borrow()
            .iter()
            .filter(|t| matches!(t, Todo::EnterHutch { hutch: other, .. } if Rc::ptr_eq(other, &hutch)))
            .count() as i32;
        if self.hutch_door_closed(h) || self.hutch_inside_count(h) + entering >= self.hutch_max_animals(h) {
            return false;
        }
        self.live.later(Todo::EnterHutch { hutch, animal: self.me });
        true
    }

    // ---- vehicles ----

    fn vehicle_food_items(&self, v: ObjectRef) -> Option<Vec<ObjectRef>> {
        let container = crate::bind_item_container::part_container(&vehicle(v)?.part_by_id("TrailerAnimalFood")?)?;
        let items: Vec<ItemRef> = container.try_borrow().ok()?.items.to_vec();
        Some(items.iter().filter(|i| !self.live.is_eaten(i)).map(|i| self.live.item_handle(i)).collect())
    }
    fn vehicle_store_egg(&mut self, v: ObjectRef, egg: Option<ObjectRef>) -> bool {
        let (Some(v), Some(egg)) = (vehicle(v), egg.and_then(|e| self.live.item(e))) else { return false };
        for part in ["TrailerAnimalEggs", "TrailerAnimalFood"] {
            let Some(container) = v.part_by_id(part).and_then(|p| crate::bind_item_container::part_container(&p)) else {
                continue;
            };
            let weight = egg.borrow().actual_weight;
            let full = crate::bind_item_container::contents_weight(&container) + weight
                > container.borrow().capacity as f32;
            if !full {
                pz_inventory::shared::add_item(&container, &egg);
                return true;
            }
        }
        false
    }
    fn vehicle_square(&self, v: ObjectRef) -> Option<ObjectRef> {
        let v = vehicle(v)?;
        Some(square_ref(v.x().floor() as i32, v.y().floor() as i32, v.z().floor() as i32))
    }
    fn vehicle_speed_kmh(&self) -> Option<f32> {
        Some(vehicle(self.vehicle_id()? as u16 as ObjectRef)?.current_speed_kmh())
    }

    // ---- what it can be tied to ----

    fn attach_object_at(&self, square: ObjectRef) -> Option<ObjectRef> {
        let sq = self.square(square)?;
        let sq = sq.try_borrow().ok()?;
        let env = self.env();
        let mut first = None;
        for slot in &sq.objects {
            let object = slot.ref_handle();
            let Ok(o) = object.try_borrow() else { continue };
            if matches!(o.kind, ObjectKind::Tree(_)) {
                return Some(self.live.object_handle(&object));
            }
            if first.is_none() && env.obj_has_prop(&o, "CanAttachAnimal") {
                first = Some(self.live.object_handle(&object));
            }
        }
        first
    }
    fn reattach_to_hook(&mut self, square: ObjectRef) -> bool {
        let Some(sq) = self.square(square) else { return false };
        let Ok(sq) = sq.try_borrow() else { return false };
        let hook = sq
            .objects
            .iter()
            .any(|o| o.try_borrow().is_ok_and(|o| self.env().obj_has_prop(&o, "ButcherHook") || matches!(o.kind, ObjectKind::ButcherHook)));
        if hook {
            self.live.later(Todo::BackOnHook { square: (sq.x, sq.y, sq.z), animal: self.me });
        }
        hook
    }
    fn detach_from_player(&mut self) {
        self.live.later(Todo::OffTheLeash { animal: self.me, player: None });
    }

    // ---- the other animals ----

    fn distance_to(&self, other: ObjectRef) -> Option<f32> {
        let (x, y, _) = self.at?;
        let id = character_id(other)?;
        let list = self.around.characters.as_deref()?.downcast_ref::<CharacterList<LuaItem>>()?;
        let (ox, oy, _) = list.iter().rev().find(|c| c.id == id)?.path.current_square?;
        Some((((x - ox).pow(2) + (y - oy).pow(2)) as f32).sqrt())
    }
    fn animal_mut(&mut self, animal: ObjectRef) -> Option<(&mut Animal, &mut dyn AnimalCharacter)> {
        self.give_back();
        let id = character_id(animal)?;
        let list = self.around.characters.as_deref_mut()?.downcast_mut::<CharacterList<LuaItem>>()?;
        let c = list.iter_mut().rev().find(|c| c.id == id)?;
        let f = c.animal_fields_mut()?;
        let logic = std::mem::replace(&mut f.animal, Animal::new(None));
        let (_, logic) = self.lent.insert((id, Box::new(logic)));
        Some((&mut **logic, &mut **c))
    }
    fn add_new_animal(&mut self, animal: NewAnimal, into: Option<ObjectRef>) -> ObjectRef {
        let id = self.live.next_id();
        let vehicle = into.map(|v| v as u16 as i16);
        self.live.later(Todo::Arrives { id, animal: Box::new(animal), vehicle, replaces: None });
        character_ref(id)
    }
    fn replace_grown_animal(&mut self, grown: NewAnimal) -> Option<ObjectRef> {
        let id = self.live.next_id();
        let vehicle = self.vehicle_id();
        self.live.later(Todo::Arrives { id, animal: Box::new(grown), vehicle, replaces: Some(self.me) });
        Some(character_ref(id))
    }
    fn new_animal_blocked(&mut self) -> bool {
        let in_water = self.at.is_some_and(|(x, y, z)| self.square_has_water_object(square_ref(x, y, z)));
        in_water || self.live.len() >= TOO_MANY
    }
}

impl AnimalView<'_> {
    fn lay_in_nest(&mut self, h: ObjectRef) -> bool {
        if !self.hutch_has_room_for_eggs(h) {
            return false;
        }
        let Some(hutch) = self.live.object(h) else { return false };
        self.live.later(Todo::LayInNest { hutch, animal: self.me });
        true
    }

    /// The object on the floor that holds an item, on the animal's square or
    /// the ones around it, else anywhere in its zone.
    fn object_of(&self, item: &ItemRef) -> Option<IsoObjectRef> {
        let holds = |o: &IsoObjectRef| {
            o.try_borrow().is_ok_and(|o| floor_item(&o).is_some_and(|i| Rc::ptr_eq(&i, item)))
        };
        if let Some((x, y, z)) = self.at {
            for (dx, dy) in (-2..=2).flat_map(|dx| (-2..=2).map(move |dy| (dx, dy))) {
                let Some(sq) = self.around.cell.get_grid_square(x + dx, y + dy, z) else { continue };
                let Ok(sq) = sq.try_borrow() else { continue };
                if let Some(o) = sq.objects.iter().map(|o| o.ref_handle()).find(|o| holds(o)) {
                    return Some(o);
                }
            }
        }
        let farm = self.live.farm.borrow();
        let found = farm.food().find(|o| holds(o)).cloned();
        found
    }
}
