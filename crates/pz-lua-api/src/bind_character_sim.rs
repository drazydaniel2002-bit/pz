//! The character simulation exposed to Lua under the original names:
//! `IsoGameCharacter`'s stat, moodle, trait and perk members (on character
//! objects, whose classes are `IsoPlayer`, `IsoSurvivor`, `IsoZombie` or
//! `IsoAnimal` under `IsoGameCharacter`), `IsoGameCharacter$XP`,
//! `IsoGameCharacter$PerkInfo`, `Stats`, `CharacterStat`, `Moodles`,
//! `Moodle` and `Moodle$MoodleLevel`, over [`pz_characters::character`].
//!
//! Characters are created by the engine and handed to Lua with
//! [`character_value`]. Engine singletons come from the installed
//! [`SimContext`] ([`install_sim_context`], defaults otherwise). The Lua
//! events the simulation fires (`LevelPerk`, `AddXP`, `LogLevelPerk`) are
//! triggered through the event sink ([`install_event_sink`]) once the call
//! that raised them returns, in the order the original raises them; a
//! listener therefore sees the state at the end of the call (the original
//! calls it mid-update). Sounds, halo texts and UI wiggles are dropped.
//! TODO(sounds, HaloTextHelper, MoodlesUI).
//!
//! `getBodyDamage` and the body damage classes are in [`crate::bind_body`];
//! `Nutrition`, `Thermoregulator` and `Fitness` are in
//! [`crate::bind_nutrition`].
//!
//! The inventory (`getInventory`) is the character's shared container
//! ([`pz_characters::character::CharacterItems::inventory`]); the hand
//! items are held by item id, so a hand item that is not in the inventory
//! reads back as `nil` (the original holds any object).
//!
//!
//! The worn items are the character's `WornItems` of item ids
//! ([`pz_characters::character::CharacterItems::worn_items`]);
//! `getWornItems()` is one `WornItems` object over them (the class
//! `SurvivorDesc.getWornItems()` also returns), whose items read back as
//! the inventory's items. `setWornItem` follows the original (no hand or
//! `OnClothingUpdated` handling: the Lua actions do that); the
//! `getHairModel()` it reads uses the shared population's hair styles.
//! An item's own `isEquipped()`/`isWorn()` do not see the character yet
//! (the Lua item environment gives items no owner).
//!
//! Not exposed yet: `setWornItems`, `hasWornTag`, the attached items
//! (`getAttachedItems`, `getAttachedItem`, ...: characters hold no
//! `AttachedItems`), `setInventory`, `getCharacterTraits` (the character's `CharacterTraits`
//! is not shared with the Lua object of that class), `Stats.load/save`,
//! `CharacterStat.REGISTRY` and `ORDERED_STATS`, `XP.load/save`.
//! TODO(saves).

use crate::bind_characters::{
    adopt_survivor_desc_value, desc_arg, set_survivor_desc_instance, shared_characters,
    survivor_desc_value, trait_def_arg, LuaItem,
};
use crate::bind_java_util::{class_cast, JavaList, JavaMap};
use crate::bind_registry::{
    java_error, key_arg, key_value, shared_script_manager, MOODLE_TYPE_CLASS,
};
use crate::bind_skills::{perk_arg, perk_value};
use crate::expose::{bool_arg, expose_class, expose_enum, int_arg, num_arg, str_arg, with_this};
use pz_characters::character::item_owner::CharacterItemOwner;
use pz_characters::character::FloorCx;
use pz_characters::character::floor_drop::{CharacterActionError, CharacterActionResult};
use pz_inventory::floor_drop::{HostResult, RuntimeHostError};
use pz_characters::character::{CharacterStatRef, CharacterStats};
use pz_characters::character::{
    ChevronColor, DefaultSimContext, GameCharacter, MoodleLevel, Moodles, SimContext, SimEvent,
    Stats,
};
use pz_characters::{CharacterKind, Characters, Color, PerkRef};
use pz_inventory::floor_drop::FloorWorld;
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use pz_scripts::{ScriptError, ScriptManager};
use pz_ui::ColorObject;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

#[cfg(test)]
mod direction_tests;
#[cfg(test)]
mod grapple_tests;
mod climb;
pub(crate) mod control;
mod crafting_surface;
pub(crate) mod everyday;
mod deeds;
mod sleeping;
pub(crate) use sleeping::update_asleep_player;
pub use sleeping::wake_up_ui as sleeping_event_wake_up_ui;
mod key_ring;
pub mod outline;
pub(crate) mod known_poison;
pub(crate) use known_poison::with_recipe_knowledge;
mod reading;
mod safety;
pub(crate) mod read_flags;
#[cfg(test)]
mod get_players_tests;
#[cfg(test)]
mod running_tests;
#[cfg(test)]
mod sneaking_tests;
#[cfg(test)]
mod timed_action_phases_tests;
#[cfg(test)]
mod timed_actions_tests;
#[cfg(test)]
mod designation_zone_tests;
#[cfg(test)]
mod safety_tests;
#[cfg(test)]
mod definition_texture_tests;
#[cfg(test)]
mod traits_tests;
#[cfg(test)]
mod gender_tests;
#[cfg(test)]
mod outline_tests;
#[cfg(test)]
mod unwanted_tests;
#[cfg(test)]
mod floor_bridge_tests;
#[cfg(test)]
mod crafting_surface_tests;
#[cfg(test)]
mod class_identity_tests;
#[cfg(test)]
mod hand_item_tests;

pub const ISO_GAME_CHARACTER_CLASS: &str = "zombie.characters.IsoGameCharacter";
pub const ISO_PLAYER_CLASS: &str = "zombie.characters.IsoPlayer";
pub const ISO_SURVIVOR_CLASS: &str = "zombie.characters.IsoSurvivor";
pub const ISO_ZOMBIE_CLASS: &str = "zombie.characters.IsoZombie";
pub const ISO_ANIMAL_CLASS: &str = "zombie.characters.animals.IsoAnimal";
pub const XP_CLASS: &str = "zombie.characters.IsoGameCharacter$XP";
pub const PERK_INFO_CLASS: &str = "zombie.characters.IsoGameCharacter$PerkInfo";
pub const XP_MULTIPLIER_CLASS: &str = "zombie.characters.IsoGameCharacter$XPMultiplier";
pub const STATS_CLASS: &str = "zombie.characters.Stats";
pub const CHARACTER_STAT_CLASS: &str = "zombie.characters.CharacterStat";
pub const MOODLES_CLASS: &str = "zombie.characters.Moodles.Moodles";
pub const MOODLE_CLASS: &str = "zombie.characters.Moodles.Moodle";
pub const MOODLE_LEVEL_CLASS: &str = "zombie.characters.Moodles.Moodle$MoodleLevel";

/// A character as Lua sees it.
pub type LuaGameCharacter = GameCharacter<LuaItem>;
pub type LuaGameCharacterRef = Rc<RefCell<LuaGameCharacter>>;

type EventSink = Rc<dyn Fn(&mut Thread, &str, &[Value])>;

thread_local! {
    static CONTEXT: RefCell<Rc<dyn SimContext>> = RefCell::new(Rc::new(DefaultSimContext));
    static SINK: RefCell<Option<EventSink>> = const { RefCell::new(None) };
    static HANDLES: RefCell<HashMap<(Handle, usize, usize), Value>> = RefCell::new(HashMap::new());
    static COLORS: RefCell<HashMap<usize, (Rc<Color>, Value)>> = RefCell::new(HashMap::new());
    static FLOOR: RefCell<Option<FloorWorldRef>> = const { RefCell::new(None) };
    static FLOOR_GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Drop the old environment's character handles and callback sink at an
/// explicit session reset. A fresh Lua registration installs its own sink.
pub(crate) fn reset_session_handles() {
    let retired_floor = reset_floor_world();
    HANDLES.with(|h| h.borrow_mut().clear());
    crate::zombies_at_hand::clear();
    COLORS.with(|c| c.borrow_mut().clear());
    SINK.with(|s| *s.borrow_mut() = None);
    CONTEXT.with(|c| *c.borrow_mut() = Rc::new(DefaultSimContext));
    drop(retired_floor);
}

/// The world the bound characters' items fall into.
pub type FloorWorldRef = Rc<RefCell<dyn FloorWorld>>;

/// Makes `floor` the world the bound characters' items drop into
/// (`setWornItem`'s `forceDropTooHeavy`, `dropHandItems`,
/// `dropHeavyItems`): the engine's wrapper that runs
/// `pz_world::square_mutation::FloorDropEnv::new_native(&mut env)`
/// for each call. Explicit data projections are separate from this native
/// service. The displaced service is returned after the registry guard
/// ends; callers release it outside their own outer host guards.
/// Without a service, native no-op branches remain no-ops; the first actual
/// floor operation is an explicit unsupported host capability.
pub fn install_floor_world(floor: Option<FloorWorldRef>) -> Option<FloorWorldRef> {
    let retired = FLOOR.with(|f| std::mem::replace(&mut *f.borrow_mut(), floor));
    FLOOR_GENERATION.with(|generation| generation.set(generation.get().wrapping_add(1)));
    retired
}

/// Host service registration lifetime, independent of the actual cell token.
/// Retained services must reject a replaced/reset registration even if the
/// previous cell and weak resource owners are still alive.
pub fn floor_world_generation() -> u64 {
    FLOOR_GENERATION.with(Cell::get)
}

/// Detach the current session's service without running its destructor under
/// the registry guard. A retained old service is still responsible for its
/// own real session/generation validation.
pub fn reset_floor_world() -> Option<FloorWorldRef> {
    install_floor_world(None)
}

#[cfg(test)]
fn floor_world() -> Option<FloorWorldRef> {
    FLOOR.with(|f| f.borrow().clone())
}

/// Capture one service identity for the whole action. Borrow its body only at
/// an actual native floor operation, after native no-op checks have run.
pub(crate) struct FloorAccess {
    service: Option<FloorWorldRef>,
}

impl FloorAccess {
    pub(crate) fn capture() -> HostResult<Self> {
        FLOOR
            .try_with(|slot| {
                Ok(Self {
                    service: slot
                        .try_borrow()
                        .map_err(|_| RuntimeHostError::Borrowed("Lua floor service registry"))?
                        .clone(),
                })
            })
            .map_err(|_| Self::unavailable())?
    }

    pub(crate) fn has_service(&self) -> bool {
        self.service.is_some()
    }

    fn unavailable() -> RuntimeHostError {
        RuntimeHostError::Unsupported {
            operation: "actual Lua floor service is not installed",
            kind: None,
        }
    }

    fn read<R>(&self, f: impl FnOnce(&dyn FloorWorld) -> HostResult<R>) -> HostResult<R> {
        let service = self.service.as_ref().ok_or_else(Self::unavailable)?;
        let service = service
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("Lua floor service query"))?;
        f(&*service)
    }

    fn write<R>(
        &mut self,
        f: impl FnOnce(&mut dyn FloorWorld) -> HostResult<R>,
    ) -> HostResult<R> {
        let service = self.service.as_ref().ok_or_else(Self::unavailable)?;
        let mut service = service
            .try_borrow_mut()
            .map_err(|_| RuntimeHostError::Borrowed("Lua floor service mutation"))?;
        f(&mut *service)
    }
}

impl FloorWorld for FloorAccess {
    fn solid_floor_ref_at(
        &self,
        x: i32,
        y: i32,
        z: i32,
    ) -> HostResult<Option<pz_inventory::floor_drop::FloorSquare>> {
        self.read(|service| service.solid_floor_ref_at(x, y, z))
    }
    fn apparent_z_on(
        &self,
        square: &pz_inventory::floor_drop::FloorSquare,
        x: f32,
        y: f32,
    ) -> HostResult<f32> {
        self.read(|service| service.apparent_z_on(square, x, y))
    }
    fn add_world_inventory_item_on(
        &mut self,
        square: &pz_inventory::floor_drop::FloorSquare,
        item: &pz_inventory::shared::ItemRef,
        x: f32,
        y: f32,
        height: f32,
    ) -> HostResult<()> {
        if crate::bind_iso_animal::carry::dropped(square.position(), item, x, y)? {
            return Ok(());
        }
        self.write(|service| service.add_world_inventory_item_on(square, item, x, y, height))
    }

    fn solid_floor_at(&self, x: i32, y: i32, z: i32) -> HostResult<Option<(i32, i32, i32)>> {
        self.read(|service| service.solid_floor_at(x, y, z))
    }

    fn apparent_z(&self, square: (i32, i32, i32), x: f32, y: f32) -> HostResult<f32> {
        self.read(|service| service.apparent_z(square, x, y))
    }

    fn rand_float(&mut self, min: f32, max: f32) -> HostResult<f32> {
        self.write(|service| service.rand_float(min, max))
    }

    fn add_world_inventory_item(
        &mut self,
        square: (i32, i32, i32),
        item: &pz_inventory::shared::ItemRef,
        x: f32,
        y: f32,
        height: f32,
    ) -> HostResult<()> {
        if crate::bind_iso_animal::carry::dropped(square, item, x, y)? {
            return Ok(());
        }
        self.write(|service| service.add_world_inventory_item(square, item, x, y, height))
    }
}

/// Makes `ctx` the singletons the bound characters read.
pub fn install_sim_context(ctx: Rc<dyn SimContext>) {
    CONTEXT.with(|c| *c.borrow_mut() = ctx);
}

/// The installed context (singletons only; events are dropped).
pub(crate) fn current_sim_context() -> Rc<dyn SimContext> {
    CONTEXT.with(|c| c.borrow().clone())
}

/// Where the simulation's Lua events go (`LuaEventManager.triggerEvent`).
pub fn install_event_sink(sink: EventSink) {
    SINK.with(|s| *s.borrow_mut() = Some(sink));
}

pub(crate) fn fire_container_update(thread: &mut Thread) {
    fire_event(thread, "OnContainerUpdate", &[])
}

pub(crate) fn fire_event(thread: &mut Thread, name: &str, args: &[Value]) {
    if let Some(sink) = SINK.with(|s| s.borrow().clone()) {
        sink(thread, name, args);
    }
}

thread_local! {
    static ZOMBOID_GLOBALS: RefCell<Option<pz_characters::character::ZomboidGlobals>> =
        const { RefCell::new(None) };
}

/// The loaded `ZomboidGlobals` statics (or `ZomboidGlobals::INITIAL` before
/// [`load_zomboid_globals`] runs).
pub fn zomboid_globals() -> pz_characters::character::ZomboidGlobals {
    ZOMBOID_GLOBALS.with(|g| g.borrow().clone().unwrap_or_default())
}

/// `ZomboidGlobals.equippedOrWornEncumbranceMultiplier` once loaded from Lua.
pub fn loaded_encumbrance_multiplier() -> Option<f64> {
    ZOMBOID_GLOBALS.with(|g| {
        g.borrow()
            .as_ref()
            .map(|zg| zg.equipped_or_worn_encumbrance_multiplier)
    })
}

/// Replace (or clear with `None`) the loaded `ZomboidGlobals` state.
pub fn set_zomboid_globals(g: Option<pz_characters::character::ZomboidGlobals>) {
    ZOMBOID_GLOBALS.with(|slot| *slot.borrow_mut() = g);
}

/// `ZomboidGlobals.Load()`: read the Lua global `ZomboidGlobals` table (loaded
/// from `media/lua/shared/defines.lua`) into the shared Rust `ZomboidGlobals`
/// statics. Missing keys keep their `ZomboidGlobals::INITIAL` values.
pub fn load_zomboid_globals(env: &pz_kahlua::TableRef) -> pz_characters::character::ZomboidGlobals {
    let mut g = pz_characters::character::ZomboidGlobals::INITIAL;
    if let Value::Table(t) = env.get_str("ZomboidGlobals") {
        let num = |k: &str, dst: &mut f64| {
            if let Some(v) = t.get_str(k).as_num() {
                *dst = v;
            }
        };
        num("RunningEnduranceReduce", &mut g.running_endurance_reduce);
        num("SprintingEnduranceReduce", &mut g.sprinting_endurance_reduce);
        num("ImobileEnduranceIncrease", &mut g.imobile_endurance_reduce);
        num("ThirstIncrease", &mut g.thirst_increase);
        num("ThirstSleepingIncrease", &mut g.thirst_sleeping_increase);
        num("ThirstLevelToAutoDrink", &mut g.thirst_level_to_auto_drink);
        num(
            "ThirstLevelReductionOnAutoDrink",
            &mut g.thirst_level_reduction_on_auto_drink,
        );
        num("HungerIncrease", &mut g.hunger_increase);
        num("HungerIncreaseWhenWellFed", &mut g.hunger_increase_when_well_fed);
        num("HungerIncreaseWhileAsleep", &mut g.hunger_increase_while_asleep);
        num("HungerIncreaseWhenExercise", &mut g.hunger_increase_when_exercise);
        num("FatigueIncrease", &mut g.fatigue_increase);
        num("StressDecrease", &mut g.stress_reduction);
        num("BoredomIncrease", &mut g.boredom_increase_rate);
        num("BoredomDecrease", &mut g.boredom_decrease_rate);
        num("UnhappinessIncrease", &mut g.unhappiness_increase);
        num(
            "StressFromSoundsMultiplier",
            &mut g.stress_from_sounds_multiplier,
        );
        num("StressFromBiteOrScratch", &mut g.stress_from_bite_or_scratch);
        num("StressFromHemophobic", &mut g.stress_from_hemophobic);
        num("StressFromDiscomfort", &mut g.stress_from_discomfort);
        num("AngerDecrease", &mut g.anger_decrease);
        num("SleepFatigueReduction", &mut g.sleep_fatigue_reduction);
        num("WetnessIncrease", &mut g.wetness_increase);
        num("WetnessDecrease", &mut g.wetness_decrease);
        num("CatchAColdIncreaseRate", &mut g.catch_a_cold_increase_rate);
        num("CatchAColdDecreaseRate", &mut g.catch_a_cold_decrease_rate);
        num("PoisonLevelDecrease", &mut g.poison_level_decrease);
        num("PoisonHealthReduction", &mut g.poison_health_reduction);
        num("FoodSicknessDecrease", &mut g.food_sickness_decrease);
        num("IdleIncrease", &mut g.idle_increase_rate);
        num("IdleDecrease", &mut g.idle_decrease_rate);
        num(
            "VehicleDiscomfortWhenOverEncumbered",
            &mut g.vehicle_discomfort_when_over_encumbered,
        );
        num(
            "EquippedOrWornEncumbranceMultiplier",
            &mut g.equipped_or_worn_encumbrance_multiplier,
        );
        num(
            "CorpseSicknessFilterDrainMultiplier",
            &mut g.corpse_sickness_filter_drain_multiplier,
        );
        ZOMBOID_GLOBALS.with(|slot| *slot.borrow_mut() = Some(g.clone()));
    }
    g
}

/// The installed context, collecting events for one call.
struct CallContext {
    base: Rc<dyn SimContext>,
    events: RefCell<Vec<SimEvent>>,
    /// `ClimateManager.getInstance()` (the shared `GameTime`'s).
    game_time: Rc<RefCell<pz_core::game_time::GameTime>>,
    /// Loaded `ZomboidGlobals`, if [`load_zomboid_globals`] has run.
    globals: Option<pz_characters::character::ZomboidGlobals>,
}

impl SimContext for CallContext {
    fn lore_hearing(&self) -> i32 { self.base.lore_hearing() }
    fn is_listener_in_range(&self, x: f32, y: f32, range: f32) -> bool { self.base.is_listener_in_range(x, y, range) }
    fn zomboid_globals(&self) -> &pz_characters::character::ZomboidGlobals {
        match &self.globals {
            Some(g) => g,
            None => self.base.zomboid_globals(),
        }
    }
    fn is_server(&self) -> bool {
        self.base.is_server()
    }
    fn is_client(&self) -> bool {
        self.base.is_client()
    }
    fn is_debug(&self) -> bool {
        self.base.is_debug()
    }
    fn game_mode(&self) -> &str {
        self.base.game_mode()
    }
    fn multiplier(&self) -> f32 {
        self.base.multiplier()
    }
    fn minutes_per_day(&self) -> f32 {
        self.base.minutes_per_day()
    }
    fn delta_minutes_per_day(&self) -> f32 {
        self.base.delta_minutes_per_day()
    }
    fn thirty_fps_multiplier(&self) -> f32 {
        self.base.thirty_fps_multiplier()
    }
    fn multiplier_bias(&self) -> f32 {
        self.base.multiplier_bias()
    }
    fn time_delta(&self) -> f32 {
        self.base.time_delta()
    }
    fn game_world_seconds_since_last_update(&self) -> f32 {
        self.base.game_world_seconds_since_last_update()
    }
    fn minutes(&self) -> i32 {
        self.base.minutes()
    }
    fn calendar_time_in_millis(&self) -> i64 {
        self.base.calendar_time_in_millis()
    }
    fn world_age_hours(&self) -> f64 {
        self.base.world_age_hours()
    }
    fn time_of_day(&self) -> f32 {
        self.game_time.borrow().time_of_day
    }
    fn last_time_of_day(&self) -> f32 {
        self.game_time.borrow().last_time_of_day
    }
    fn num_players(&self) -> i32 {
        crate::bind_players::num_players()
    }
    fn all_players_asleep(&self) -> bool {
        self.base.all_players_asleep()
    }
    fn stats_decrease_multiplier(&self) -> f64 {
        self.base.stats_decrease_multiplier()
    }
    fn endurance_regen_multiplier(&self) -> f64 {
        self.base.endurance_regen_multiplier()
    }
    fn decaying_corpse_health_impact(&self) -> i32 {
        self.base.decaying_corpse_health_impact()
    }
    fn nutrition_enabled(&self) -> bool {
        self.base.nutrition_enabled()
    }
    fn do_character_stats(&self) -> bool {
        self.base.do_character_stats()
    }
    fn month(&self) -> i32 {
        self.base.month()
    }
    fn time_since_apo(&self) -> i32 {
        self.base.time_since_apo()
    }
    fn animal_sandbox(&self) -> pz_characters::pz_animals::AnimalSandbox {
        self.base.animal_sandbox()
    }
    fn climate(&self) -> Option<std::cell::Ref<'_, pz_core::weather::ClimateManager>> {
        if let Some(c) = self.base.climate() {
            return Some(c);
        }
        self.game_time
            .try_borrow()
            .ok()
            .map(|g| std::cell::Ref::map(g, |g| &g.climate))
    }
    fn hydro_power_on(&self) -> bool {
        self.base.hydro_power_on()
    }
    fn rand_next_range(&self, min: i32, max: i32) -> i32 {
        self.base.rand_next_range(min, max)
    }
    fn xp_multiplier_global_toggle(&self) -> bool {
        self.base.xp_multiplier_global_toggle()
    }
    fn xp_multiplier_global(&self) -> f64 {
        self.base.xp_multiplier_global()
    }
    fn xp_multiplier_for(&self, perk_id: &str) -> f32 {
        self.base.xp_multiplier_for(perk_id)
    }
    fn server_sleep_allowed_and_needed(&self) -> bool {
        self.base.server_sleep_allowed_and_needed()
    }
    fn trigger_hook(&self, name: &str) -> bool {
        self.base.trigger_hook(name)
    }
    fn get_text(&self, key: &str) -> String {
        self.base.get_text(key)
    }
    fn event(&self, e: SimEvent) {
        self.events.borrow_mut().push(e);
    }
}

/// Runs `f` with the installed context, then fires the Lua events it
/// raised with `chr` as the character.
pub(crate) fn with_ctx<R>(
    c: &mut NativeCall<'_>,
    chr: &Value,
    f: impl FnOnce(&dyn SimContext) -> Result<R, ScriptError>,
) -> LuaResult<R> {
    with_ctx_result(c, chr, |_, ctx| f(ctx), java_error)
}

pub(crate) fn with_ctx_host<R>(
    c: &mut NativeCall<'_>,
    chr: &Value,
    f: impl FnOnce(&dyn SimContext) -> HostResult<R>,
) -> LuaResult<R> {
    with_ctx_result(c, chr, |_, ctx| f(ctx), crate::bind_world_object::host_error)
}

pub(crate) fn state_error(error: pz_characters::character::state::StateFailure) -> LuaError {
    use pz_characters::character::state::StateFailure;
    match error {
        StateFailure::Host(error) => {
            let diagnostic = crate::bind_world_object::host_error(error.clone());
            LuaError::with_cause(diagnostic, Rc::new(StateFailure::Host(error)))
        }
        StateFailure::Animal(error) => {
            // The old jerr/java_error projection is diagnostic only. It does
            // not prove a native exception class or manufacture a Throwable.
            let diagnostic = java_error(ScriptError::new(format!("java.lang.{}", error.0)));
            LuaError::with_cause(diagnostic, error)
        }
        StateFailure::Script(error) => {
            let diagnostic = java_error(error.as_ref().clone());
            LuaError::with_cause(diagnostic, error)
        }
    }
}

pub(crate) fn with_ctx_state<R>(
    c: &mut NativeCall<'_>,
    chr: &Value,
    f: impl FnOnce(&dyn SimContext) -> pz_characters::character::state::StateResult<R>,
) -> LuaResult<R> {
    with_ctx_result(c, chr, |_, ctx| f(ctx), state_error)
}

fn character_action_error(error: CharacterActionError) -> LuaError {
    match error {
        CharacterActionError::Script(error) => java_error(error),
        CharacterActionError::Host(error) => crate::bind_world_object::host_error(error),
    }
}

#[allow(dead_code)]
pub(crate) fn with_ctx_action<R>(
    c: &mut NativeCall<'_>,
    chr: &Value,
    f: impl FnOnce(&dyn SimContext) -> CharacterActionResult<R>,
) -> LuaResult<R> {
    with_ctx_result(c, chr, |_, ctx| f(ctx), character_action_error)
}

fn with_ctx_action_thread<R>(
    c: &mut NativeCall<'_>,
    chr: &Value,
    f: impl FnOnce(&Thread, &dyn SimContext) -> CharacterActionResult<R>,
) -> LuaResult<R> {
    with_ctx_result(c, chr, f, character_action_error)
}

fn with_ctx_result<R, E>(
    c: &mut NativeCall<'_>,
    chr: &Value,
    f: impl FnOnce(&Thread, &dyn SimContext) -> Result<R, E>,
    convert: impl FnOnce(E) -> LuaError,
) -> LuaResult<R> {
    let ctx = CallContext {
        base: CONTEXT.with(|c| c.borrow().clone()),
        events: RefCell::default(),
        game_time: crate::bind_climate::shared_game_time(),
        globals: ZOMBOID_GLOBALS.with(|g| g.borrow().clone()),
    };
    let r = f(c.thread, &ctx);
    let events = ctx.events.into_inner();
    let sink = SINK.with(|s| s.borrow().clone());
    for e in events {
        if let Value::Object(o) = chr {
            if let Some(actor) = o.as_any().downcast_ref::<CharacterObject>() {
                if crate::bind_eat::apply_audio_event(&actor.0, &e)?
                    || crate::bind_zombie::character_noise(c.thread, &actor.0, &e)? { continue; }
            }
        }
        let Some(sink) = &sink else { continue };
        let (name, args) = match e {
            SimEvent::LevelPerk {
                perk,
                level,
                increased,
            } => (
                "LevelPerk",
                vec![
                    chr.clone(),
                    perk_value(Some(&perk)),
                    Value::from(level),
                    Value::Bool(increased),
                ],
            ),
            SimEvent::LogLevelPerk { perk, level } => (
                "LogLevelPerk",
                vec![
                    chr.clone(),
                    perk_value(Some(&perk)),
                    Value::from(level),
                    Value::Bool(false),
                ],
            ),
            SimEvent::AddXp { perk, amount } => (
                "AddXP",
                vec![
                    chr.clone(),
                    perk_value(Some(&perk)),
                    Value::Num(f64::from(amount)),
                ],
            ),
            SimEvent::PlayerGetDamage { kind, amount } => (
                "OnPlayerGetDamage",
                vec![chr.clone(), Value::str(kind), Value::Num(f64::from(amount))],
            ),
            SimEvent::ContainerUpdate => ("OnContainerUpdate", vec![]),
            // `IsoZombie.onKilled` of a zombie a script killed: its
            // pockets, then the events with it.
            SimEvent::Killed { victim, .. } => {
                let zombie = chr_from_value(chr).filter(|z| z.try_borrow().is_ok_and(|z| z.is_zombie() && z.id == victim));
                let Some(zombie) = zombie else { continue };
                crate::zombie_inventory::do_zombie_inventory(c.thread, &mut zombie.borrow_mut()).map_err(java_error)?;
                sink(c.thread, "OnZombieDead", std::slice::from_ref(chr));
                ("OnCharacterDeath", vec![chr.clone()])
            }
            SimEvent::ItemFall(item) => {
                ("onItemFall", vec![crate::bind_items::item_value(&item)])
            }
            _ => continue,
        };
        sink(c.thread, name, &args);
    }
    r.map_err(convert)
}

/// Runs `f` with the installed context and the shared `ClimateManager`,
/// for reads outside a Lua call (the HUD); events are dropped.
pub(crate) fn with_sim_context<R>(f: impl FnOnce(&dyn SimContext) -> R) -> R {
    let ctx = CallContext {
        base: CONTEXT.with(|c| c.borrow().clone()),
        events: RefCell::default(),
        game_time: crate::bind_climate::shared_game_time(),
        globals: ZOMBOID_GLOBALS.with(|g| g.borrow().clone()),
    };
    f(&ctx)
}

// ---- objects ------------------------------------------------------------

/// A character (`IsoGameCharacter` and its subclasses). Its allocation-time
/// class is immutable; class dispatch must not acquire the mutable body.
pub struct CharacterObject(pub LuaGameCharacterRef, CharacterKind);

impl CharacterObject {
    /// Capture the actual class before this userdata is published. A cold
    /// conversion under a conflicting character guard is a host fault.
    pub fn try_new(chr: &LuaGameCharacterRef) -> HostResult<Self> {
        let kind = chr
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("character userdata class"))?
            .kind;
        Ok(Self(chr.clone(), kind))
    }
}

impl LuaObject for CharacterObject {
    fn class_name(&self) -> &str {
        match self.1 {
            CharacterKind::Player => ISO_PLAYER_CLASS,
            CharacterKind::Survivor => ISO_SURVIVOR_CLASS,
            CharacterKind::Zombie => ISO_ZOMBIE_CLASS,
            CharacterKind::Animal => ISO_ANIMAL_CLASS,
        }
    }
    fn super_classes(&self) -> &[&'static str] {
        const LIVING: &str = "zombie.characters.IsoLivingCharacter";
        const MOVING: &str = "zombie.iso.IsoMovingObject";
        const OBJECT: &str = "zombie.iso.IsoObject";
        match self.1 {
            CharacterKind::Player | CharacterKind::Survivor => {
                &[LIVING, ISO_GAME_CHARACTER_CLASS, MOVING, OBJECT]
            }
            CharacterKind::Zombie => &[ISO_GAME_CHARACTER_CLASS, MOVING, OBJECT],
            CharacterKind::Animal => &[
                ISO_PLAYER_CLASS,
                LIVING,
                ISO_GAME_CHARACTER_CLASS,
                MOVING,
                OBJECT,
            ],
        }
    }
    /// Every use Lua makes of a character goes through here.
    fn as_any(&self) -> &dyn Any {
        if self.1 == CharacterKind::Zombie {
            crate::zombies_at_hand::bring(&self.0);
        }
        self
    }
}

/// What a canonical Lua object stands for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Handle {
    Character,
    MusicThreatStatuses,
    Stat,
    Stats,
    Moodles,
    Moodle,
    Xp,
    PerkInfo,
    WornItems,
    AttachedItems,
    HumanVisual,
    Safety,
    Traits,
}

/// One Lua object per (kind, owner, member), so Lua `==` is identity.
fn canonical(id: (Handle, usize, usize), make: impl FnOnce() -> Value) -> Value {
    HANDLES.with(|h| h.borrow_mut().entry(id).or_insert_with(make).clone())
}

/// The canonical Lua object of `chr`. Existing identity and immutable class
/// metadata need no character or inventory body access. Cold publication
/// reports needed body conflicts before publishing the userdata or parent.
pub fn try_character_value(chr: &LuaGameCharacterRef) -> HostResult<Value> {
    let id = (Handle::Character, Rc::as_ptr(chr) as usize, 0);
    if let Some(value) = HANDLES.with(|handles| handles.borrow().get(&id).cloned()) {
        return Ok(value);
    }
    let (kind, inventory) = {
        let body = chr
            .try_borrow()
            .map_err(|_| RuntimeHostError::Borrowed("character userdata publication"))?;
        (body.kind, body.items.inventory.clone())
    };
    let value = Value::Object(Rc::new(CharacterObject(chr.clone(), kind)));
    let parent: Rc<dyn Any> = Rc::new(crate::bind_item_container::LuaParent {
        value: value.clone(),
        owner: Rc::new(CharacterItemOwner::new(chr)),
    });
    let old_parent = {
        let mut body = inventory
            .try_borrow_mut()
            .map_err(|_| RuntimeHostError::Borrowed("character userdata inventory parent"))?;
        body.parent.replace(parent)
    };
    let mut retired = pz_entity::RetiredComponents::default();
    if let Some(old_parent) = old_parent {
        retired.push_erased(old_parent);
    }
    pz_inventory::component_host::retire_components(retired);
    HANDLES.with(|handles| handles.borrow_mut().insert(id, value.clone()));
    // No map, character or inventory guard spans these attachment/metadata
    // operations. A nested conversion now sees the published same identity.
    crate::chat::characters::attach_chat_element(chr);
    pz_inventory::shared::observe_container(&inventory);
    Ok(value)
}

/// Lets go of the Lua objects of a character that is gone.
pub(crate) fn forget_character(chr: &LuaGameCharacterRef) {
    let owner = Rc::as_ptr(chr) as usize;
    let gone: Vec<Value> = HANDLES.with(|h| {
        let mut handles = h.borrow_mut();
        let ids: Vec<_> = handles.keys().filter(|id| id.1 == owner).copied().collect();
        ids.iter().filter_map(|id| handles.remove(id)).collect()
    });
    drop(gone);
}

/// Legacy infallible adapter; cold publication requires available character
/// and inventory bodies. Native fallible producers use `try_character_value`.
pub fn character_value(chr: &LuaGameCharacterRef) -> Value {
    try_character_value(chr).expect(
        "character_value requires unborrowed publication bodies or existing canonical userdata",
    )
}

/// `container.parent = chr` with the character answering for the items
/// directly in `container` (`isEquipped`, `isWorn`, the hands and their
/// place) through [`CharacterItemOwner`].
fn set_character_parent(
    container: &pz_inventory::ContainerRef,
    chr: &LuaGameCharacterRef,
    v: Value,
) {
    crate::bind_item_container::set_parent_with_owner(
        container,
        v,
        Rc::new(CharacterItemOwner::new(chr)),
    );
}

/// An `InventoryItem` argument as its id (`null` is `None`).
fn opt_item_id(c: &NativeCall<'_>, i: usize) -> LuaResult<Option<i32>> {
    if c.arg(i).is_nil() {
        return Ok(None);
    }
    Ok(Some(crate::bind_items::item_arg(c, i)?.borrow().id))
}

/// Fires `event(chr, item)` (`OnEquipPrimary`/`OnEquipSecondary`).
fn fire_equip(c: &mut NativeCall<'_>, event: &str, chr: &Value, item: Value) {
    if let Some(sink) = SINK.with(|s| s.borrow().clone()) {
        sink(c.thread, event, &[chr.clone(), item]);
    }
}

/// The vision effects: `getBlurFactor`, `isWearingGlasses`,
/// `isWearingVisualAid`, `updateVisionEffects`,
/// `updateVisionEffectTargets` and `IsoPlayer`'s night-vision goggles
/// flag (what the screen shader reads).
fn register_vision(thread: &mut Thread, sm: &Rc<ScriptManager>) {
    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    b.method("getBlurFactor", |c| {
        let v = chr_of(c)?.borrow().blur_factor();
        Ok(c.push(float_value(v)))
    });
    let s = sm.clone();
    b.method("isWearingGlasses", move |c| {
        let v = chr_of(c)?.borrow().is_wearing_glasses(&s);
        Ok(c.push(v))
    });
    let s = sm.clone();
    b.method("isWearingVisualAid", move |c| {
        let v = chr_of(c)?.borrow().is_wearing_visual_aid(&s);
        Ok(c.push(v))
    });
    let s = sm.clone();
    b.method("updateVisionEffects", move |c| {
        chr_of(c)?
            .borrow_mut()
            .update_vision_effects(&s)
            .map_err(java_error)?;
        Ok(0)
    });
    b.method("updateVisionEffectTargets", |c| {
        chr_of(c)?.borrow_mut().update_vision_effect_targets();
        Ok(0)
    });
    // getVehicle(): the `vehicle` field, by id through the vehicle manager.
    b.method("getVehicle", |c| {
        let id = chr_of(c)?.borrow().path.vehicle;
        let v = id.and_then(pz_vehicles::manager::vehicle_by_id);
        Ok(c.push(v.map_or(Value::Nil, |v| pz_vehicles::lua::vehicle_value(&v))))
    });
    let p = expose_class(thread, ISO_PLAYER_CLASS, Some(ISO_GAME_CHARACTER_CLASS));
    // getPlayers(): a new list with all four player slots, empty ones
    // included.
    p.static_fn("getPlayers", |c| {
        let slots = (0..crate::bind_players::MAX_PLAYERS)
            .map(|i| crate::bind_players::player(i).map_or(Value::Nil, |p| character_value(&p)))
            .collect();
        Ok(c.push(crate::bind_java_util::list_value(slots)))
    });
    // isUnwanted(id): getModData().rawget("itemUnwanted:" + id) is
    // Boolean.TRUE. A null id is a null key, so false.
    p.method("isUnwanted", |c| {
        let Some(id) = crate::expose::str_arg(c, 1) else {
            return Ok(c.push(false));
        };
        let table = chr_of(c)?.borrow_mut().get_mod_data();
        match table.rawget(&Value::str(&format!("itemUnwanted:{id}"))) {
            Value::Nil => Ok(c.push(false)),
            Value::Bool(b) => Ok(c.push(b)),
            other => Err(crate::bind_java_util::class_cast(&other, "java.lang.Boolean")),
        }
    });
    p.method("IsRunning", running_query);
    // getIndex() and getPlayerNum() (which calls it): `playerIndex`.
    p.method("getIndex", |c| {
        let v = chr_of(c)?.borrow().player.player_index;
        Ok(c.push(v))
    });
    p.method("getPlayerNum", |c| {
        let v = chr_of(c)?.borrow().player.player_index;
        Ok(c.push(v))
    });
    p.method("getJoypadBind", |c| {
        let v = chr_of(c)?.borrow().player.input.joypad_bind;
        Ok(c.push(v))
    });
    // isSeeDesignationZone() / setSeeDesignationZone(b): the
    // seeDesignationZone field.
    p.method("isSeeDesignationZone", |c| {
        let v = chr_of(c)?.borrow().player.see_designation_zone;
        Ok(c.push(v))
    });
    p.method("setSeeDesignationZone", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow_mut().player.see_designation_zone = v;
        Ok(0)
    });
    p.method("isLocalPlayer", |c| {
        let ctx = current_sim_context();
        let v = chr_of(c)?.borrow().is_local_player(ctx.as_ref());
        Ok(c.push(v))
    });
    p.method("isWearingNightVisionGoggles", |c| {
        let v = chr_of(c)?.borrow().is_wearing_night_vision_goggles();
        Ok(c.push(v))
    });
    p.method("setWearingNightVisionGoggles", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow_mut().set_wearing_night_vision_goggles(v);
        Ok(0)
    });
}

/// The character's inventory members: `getInventory`, the hand items,
/// `removeFromHands`, `isUnlimitedCarry` and `IsoPlayer.isGhostMode`
/// (what `ItemContainer` calls on its character parent).
fn register_inventory(thread: &mut Thread, sm: &Rc<ScriptManager>) {
    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    b.method("getInventory", |c| {
        let chr = chr_of(c)?;
        let inv = chr.borrow().items.inventory.clone();
        Ok(c.push(crate::bind_item_container::container_value(&inv)))
    });
    b.method("getPrimaryHandItem", |c| {
        let i = chr_of(c)?.borrow().items.primary_hand_item();
        Ok(c.push(i.as_ref().map_or(Value::Nil, crate::bind_items::item_value)))
    });
    b.method("getSecondaryHandItem", |c| {
        let i = chr_of(c)?.borrow().items.secondary_hand_item();
        Ok(c.push(i.as_ref().map_or(Value::Nil, crate::bind_items::item_value)))
    });
    let s = sm.clone();
    b.method("setPrimaryHandItem", move |c| {
        let chr = chr_of(c)?;
        let id = opt_item_id(c, 1)?;
        if chr.borrow_mut().set_primary_hand_item(&s, id) {
            let (v, item) = (character_value(&chr), c.arg(1));
            fire_equip(c, "OnEquipPrimary", &v, item);
        }
        Ok(0)
    });
    let s = sm.clone();
    b.method("setSecondaryHandItem", move |c| {
        let chr = chr_of(c)?;
        let id = opt_item_id(c, 1)?;
        if chr.borrow_mut().set_secondary_hand_item(&s, id) {
            let (v, item) = (character_value(&chr), c.arg(1));
            fire_equip(c, "OnEquipSecondary", &v, item);
        }
        Ok(0)
    });
    b.method("isPrimaryHandItem", |c| {
        let id = opt_item_id(c, 1)?;
        let v = id.is_some() && chr_of(c)?.borrow().items.primary_hand_item == id;
        Ok(c.push(v))
    });
    b.method("isSecondaryHandItem", |c| {
        let id = opt_item_id(c, 1)?;
        let v = id.is_some() && chr_of(c)?.borrow().items.secondary_hand_item == id;
        Ok(c.push(v))
    });
    // `isHandItem`: in either hand; `isItemInBothHands`: in both.
    for (name, both) in [("isHandItem", false), ("isItemInBothHands", true)] {
        b.method(name, move |c| {
            let id = opt_item_id(c, 1)?;
            let chr = chr_of(c)?;
            let chr = chr.borrow();
            let (primary, secondary) = (
                id.is_some() && chr.items.primary_hand_item == id,
                id.is_some() && chr.items.secondary_hand_item == id,
            );
            let v = if both { primary && secondary } else { primary || secondary };
            Ok(c.push(v))
        });
    }
    let s = sm.clone();
    b.method("removeFromHands", move |c| {
        let chr = chr_of(c)?;
        if let Some(id) = opt_item_id(c, 1)? {
            let (primary, secondary) = chr.borrow_mut().remove_from_hands(&s, id);
            let v = character_value(&chr);
            if primary {
                fire_equip(c, "OnEquipPrimary", &v, Value::Nil);
            }
            if secondary {
                fire_equip(c, "OnEquipSecondary", &v, Value::Nil);
            }
        }
        Ok(c.push(true))
    });
    b.method("isUnlimitedCarry", |c| {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        let v = chr_of(c)?.borrow().is_unlimited_carry(&*ctx);
        Ok(c.push(v))
    });
    // `IsoGameCharacter.getTorchStrength()` is 0; `IsoPlayer` (local, not an
    // animal) reads its active light item.
    b.method("getTorchStrength", |c| {
        chr_of(c)?;
        Ok(c.push(float_value(0.0)))
    });
    let p = expose_class(thread, ISO_PLAYER_CLASS, Some(ISO_GAME_CHARACTER_CLASS));
    p.method("getActiveLightItem", |c| {
        let i = chr_of(c)?.borrow().items.active_light_item();
        Ok(c.push(i.as_ref().map_or(Value::Nil, crate::bind_items::item_value)))
    });
    p.method("getTorchStrength", |c| {
        let i = chr_of(c)?.borrow().items.active_light_item();
        let v = i.map_or(0.0, |i| i.borrow().get_light_strength());
        Ok(c.push(float_value(v)))
    });
    // `IsoGameCharacter.isPlayerMoving()` is false; `IsoPlayer` reads its flag.
    b.method("isPlayerMoving", |c| {
        chr_of(c)?;
        Ok(c.push(false))
    });
    p.method("isPlayerMoving", |c| {
        let v = chr_of(c)?.borrow().player_moving;
        Ok(c.push(v))
    });
    p.method("isTorchCone", |c| {
        let i = chr_of(c)?.borrow().items.active_light_item();
        Ok(c.push(i.is_some_and(|i| i.borrow().is_torch_cone())))
    });
    expose_class(thread, ISO_PLAYER_CLASS, Some(ISO_GAME_CHARACTER_CLASS)).method(
        "isGhostMode",
        |c| {
            let ctx = CONTEXT.with(|c| c.borrow().clone());
            let v = chr_of(c)?.borrow().is_ghost_mode(&*ctx);
            Ok(c.push(v))
        },
    );
}

/// A character's worn items as a `WornItems` object's backing: item ids,
/// read back as the inventory's items (`nil` for an id that is not one).
pub(crate) struct CharacterWorn(pub LuaGameCharacterRef);

impl crate::bind_characters::WornBacking for CharacterWorn {
    type Item = i32;
    fn with<R>(&self, f: impl FnOnce(&mut pz_characters::WornItems<i32>) -> R) -> LuaResult<R> {
        let mut chr = self.0.borrow_mut();
        Ok(f(chr.items.worn_items.as_mut().ok_or_else(npe)?))
    }
    fn value(&self, item: Option<i32>) -> Value {
        worn_item_value(&self.0, item)
    }
    fn item_arg(&self, c: &NativeCall<'_>, i: usize) -> LuaResult<Option<i32>> {
        opt_item_id(c, i)
    }
}

/// The Lua object of the character's inventory item `id`.
fn worn_item_value(chr: &LuaGameCharacterRef, id: Option<i32>) -> Value {
    let item = id.and_then(|id| chr.borrow().items.item(id));
    item.as_ref()
        .map_or(Value::Nil, crate::bind_items::item_value)
}

/// `setWornItem(location, item, forceDropTooHeavy)` from Lua: the hair
/// styles are the shared population's; the container holding the new
/// item gets the character as its parent (`item.getContainer().parent =
/// this`).
fn set_worn_item(
    c: &mut NativeCall<'_>,
    sm: &ScriptManager,
    chr: &LuaGameCharacterRef,
    location: Option<Rc<pz_scripts::registry::RegistryKey>>,
    item: usize,
    force_drop_too_heavy: bool,
) -> LuaResult<()> {
    let id = opt_item_id(c, item)?;
    let mut floor = FloorAccess::capture().map_err(crate::bind_world_object::host_error)?;
    let value = character_value(chr);
    let changed = with_ctx_action_thread(c, &value, |thread, ctx| {
        crate::bind_appearance::with_styles(thread, |st| {
            let cx = Some(FloorCx::new(ctx, &mut floor));
            chr.try_borrow_mut().map_err(|_| RuntimeHostError::Borrowed("worn item character"))?
                .set_worn_item(sm, Some(st), location, id, force_drop_too_heavy, cx)
        })
    })?;
    if changed && id.is_some() {
        let item = crate::bind_items::item_arg(c, item)?;
        if let Some(container) = pz_inventory::shared::try_container_of(&item).map_err(crate::bind_world_object::host_error)? {
            set_character_parent(&container, chr, character_value(chr));
        }
    }
    Ok(())
}

/// The character's clothing members: `getWornItems` (the canonical
/// `WornItems` object over the character's worn items, `nil` without),
/// `getWornItem`, `setWornItem`, `removeWornItem`, `clearWornItems`,
/// `getBodyLocationGroup`, `isEquippedClothing`, `isEquipped` and the
/// `getClothingItem_*` / `setClothingItem_*` pairs.
fn register_clothing(thread: &mut Thread, sm: &Rc<ScriptManager>) {
    use crate::bind_characters::WornItemsObject;
    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    b.method("getWornItems", |c| {
        let chr = chr_of(c)?;
        if chr.borrow().items.worn_items.is_none() {
            return Ok(c.push(Value::Nil));
        }
        let v = canonical((Handle::WornItems, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(WornItemsObject::Character(chr.clone())))
        });
        Ok(c.push(v))
    });
    // `getHumanVisual()`: the character's `HumanVisual` (`nil` for a
    // character without one).
    b.method("getHumanVisual", |c| {
        let chr = chr_of(c)?;
        if chr.borrow().human_visual.is_none() {
            return Ok(c.push(Value::Nil));
        }
        let v = canonical((Handle::HumanVisual, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(crate::bind_characters::HumanVisualObject::Character(chr.clone())))
        });
        Ok(c.push(v))
    });
    b.method("getWornItem", |c| {
        let chr = chr_of(c)?;
        let loc = key_arg(c, 1)?;
        let id = chr.borrow().worn_item(loc.as_ref()).map_err(java_error)?;
        Ok(c.push(worn_item_value(&chr, id)))
    });
    let s = sm.clone();
    b.method("setWornItem", move |c| {
        let chr = chr_of(c)?;
        let loc = key_arg(c, 1)?;
        let force = c.nargs() <= 3 || bool_arg(c, 3);
        set_worn_item(c, &s, &chr, loc, 2, force)?;
        Ok(0)
    });
    let s = sm.clone();
    b.method("removeWornItem", move |c| {
        let chr = chr_of(c)?;
        let id = opt_item_id(c, 1)?;
        let force = c.nargs() <= 2 || bool_arg(c, 2);
        let mut floor = FloorAccess::capture().map_err(crate::bind_world_object::host_error)?;
        let value = character_value(&chr);
        with_ctx_action_thread(c, &value, |thread, ctx| {
            crate::bind_appearance::with_styles(thread, |st| {
                let cx = Some(FloorCx::new(ctx, &mut floor));
                chr.try_borrow_mut().map_err(|_| RuntimeHostError::Borrowed("remove worn item character"))?
                    .remove_worn_item(&s, Some(st), id, force, cx)
            })
        })?;
        Ok(0)
    });
    // `dropHandItems()` / `dropHeavyItems()` into the installed floor
    // world, firing `OnContainerUpdate` and
    // `onItemFall`.
    for (name, hand) in [("dropHandItems", true), ("dropHeavyItems", false)] {
        let s = sm.clone();
        b.method(name, move |c| {
            let chr = chr_of(c)?;
            let mut floor = FloorAccess::capture().map_err(crate::bind_world_object::host_error)?;
            let v = character_value(&chr);
            with_ctx_host(c, &v, |ctx| {
                let cx = FloorCx::new(ctx, &mut floor);
                let mut chr = chr.try_borrow_mut().map_err(|_| RuntimeHostError::Borrowed("drop character"))?;
                if hand {
                    chr.drop_hand_items(&s, cx)?;
                } else {
                    chr.drop_heavy_items(&s, cx)?;
                }
                Ok(())
            })?;
            Ok(0)
        });
    }
    let s = sm.clone();
    b.method("clearWornItems", move |c| {
        chr_of(c)?.borrow_mut().clear_worn_items(&s);
        Ok(0)
    });
    b.method("getBodyLocationGroup", |c| {
        let g = chr_of(c)?
            .borrow()
            .items
            .worn_items
            .as_ref()
            .map(|w| w.body_location_group().clone());
        Ok(c.push(
            g.as_ref()
                .map_or(Value::Nil, crate::bind_characters::group_value),
        ))
    });
    b.method("isEquippedClothing", |c| {
        let id = opt_item_id(c, 1)?;
        let v = chr_of(c)?
            .borrow()
            .is_equipped_clothing(id)
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    b.method("isEquipped", |c| {
        let id = opt_item_id(c, 1)?;
        let chr = chr_of(c)?;
        let chr = chr.borrow();
        let hand = id.is_some()
            && (chr.items.primary_hand_item == id || chr.items.secondary_hand_item == id);
        let v = chr.is_equipped_clothing(id).map_err(java_error)? || hand;
        Ok(c.push(v))
    });
    for (suffix, field) in pz_characters::character::CLOTHING_ITEM_LOCATIONS {
        let s = sm.clone();
        b.method(&format!("getClothingItem_{suffix}"), move |c| {
            let chr = chr_of(c)?;
            let id = chr.borrow().clothing_item(&s, field).map_err(java_error)?;
            Ok(c.push(worn_item_value(&chr, id)))
        });
        let s = sm.clone();
        b.method(&format!("setClothingItem_{suffix}"), move |c| {
            let chr = chr_of(c)?;
            let loc = pz_scripts::objects::items::ItemBodyLocation::constant(&s, field);
            set_worn_item(c, &s, &chr, loc, 1, true)?;
            Ok(0)
        });
    }
}

/// A character's `Stats`, or a free-standing `new Stats()`.
pub enum StatsObject {
    Of(LuaGameCharacterRef),
    Owned(RefCell<Stats>),
}

impl LuaObject for StatsObject {
    fn class_name(&self) -> &str {
        STATS_CLASS
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl StatsObject {
    fn with<R>(&self, f: impl FnOnce(&mut Stats) -> R) -> R {
        match self {
            StatsObject::Of(chr) => f(&mut chr.borrow_mut().stats),
            StatsObject::Owned(s) => f(&mut s.borrow_mut()),
        }
    }
}

/// `CharacterStat`.
pub struct CharacterStatObject(pub CharacterStatRef);

impl LuaObject for CharacterStatObject {
    fn class_name(&self) -> &str {
        CHARACTER_STAT_CLASS
    }
    fn to_lua_string(&self) -> String {
        self.0.to_java_string()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn stat_value(s: Option<&CharacterStatRef>) -> Value {
    match s {
        Some(s) => canonical((Handle::Stat, Rc::as_ptr(s) as usize, 0), || {
            Value::Object(Rc::new(CharacterStatObject(s.clone())))
        }),
        None => Value::Nil,
    }
}

fn npe() -> LuaError {
    LuaError::Runtime {
        message: String::new(),
        class: "java.lang.NullPointerException",
    }
}

fn stat_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<CharacterStatRef> {
    match c.arg(i) {
        Value::Object(o) => match o.as_any().downcast_ref::<CharacterStatObject>() {
            Some(s) => Ok(s.0.clone()),
            None => Err(class_cast(&c.arg(i), CHARACTER_STAT_CLASS)),
        },
        Value::Nil => Err(npe()),
        other => Err(class_cast(&other, CHARACTER_STAT_CLASS)),
    }
}

/// A character's `Moodles`.
pub struct MoodlesObject(pub LuaGameCharacterRef);

/// One `Moodle` of a character.
pub struct MoodleObject {
    pub chr: LuaGameCharacterRef,
    pub moodle_type: Rc<pz_scripts::registry::RegistryKey>,
}

/// A character's `XP`.
pub struct XpObject(pub LuaGameCharacterRef);

/// A `PerkInfo` of a character.
pub struct PerkInfoObject {
    pub chr: LuaGameCharacterRef,
    pub perk: PerkRef,
}

/// An `XPMultiplier` (a snapshot; it has public fields only).
pub struct XpMultiplierObject(pub pz_characters::character::XPMultiplier);

macro_rules! lua_object {
    ($t:ty, $class:expr) => {
        impl LuaObject for $t {
            fn class_name(&self) -> &str {
                $class
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
    };
}

lua_object!(MoodlesObject, MOODLES_CLASS);
lua_object!(MoodleObject, MOODLE_CLASS);
lua_object!(XpObject, XP_CLASS);
lua_object!(PerkInfoObject, PERK_INFO_CLASS);
lua_object!(XpMultiplierObject, XP_MULTIPLIER_CLASS);

/// `IsoGameCharacter.getCharacterGender()`.
fn character_gender(chr: &LuaGameCharacterRef) -> pz_characters::CharacterGender {
    match &chr.borrow().descriptor {
        None => pz_characters::CharacterGender::Female,
        Some(d) => d.borrow().character_gender,
    }
}

pub(crate) fn chr_of(c: &NativeCall<'_>) -> LuaResult<LuaGameCharacterRef> {
    with_this::<CharacterObject, _>(c, |o| o.0.clone())
}

pub(crate) fn chr_from_value(v: &Value) -> Option<LuaGameCharacterRef> {
    match v {
        Value::Object(o) => o.as_any().downcast_ref::<CharacterObject>().map(|c| c.0.clone()),
        _ => None,
    }
}

fn float_arg(c: &NativeCall<'_>, i: usize) -> f32 {
    num_arg(c, i) as f32
}

fn float_value(f: f32) -> Value {
    Value::Num(f64::from(f))
}

fn color_value(col: &ChevronColor) -> Value {
    thread_local! {
        static FIXED: [Value; 3] = [ChevronColor::White, ChevronColor::Negative, ChevronColor::Positive].map(|c| {
            let k = c.color();
            Value::Object(Rc::new(ColorObject::new(k.r, k.g, k.b, k.a)))
        });
    }
    match col {
        ChevronColor::White => FIXED.with(|f| f[0].clone()),
        ChevronColor::Negative => FIXED.with(|f| f[1].clone()),
        ChevronColor::Positive => FIXED.with(|f| f[2].clone()),
        ChevronColor::Other(rc) => COLORS.with(|m| {
            m.borrow()
                .values()
                .find(|(k, _)| Rc::ptr_eq(k, rc))
                .map(|(_, v)| v.clone())
                .unwrap_or_default()
        }),
    }
}

/// A `Color` argument: the three fixed colours by identity, any other
/// colour object as itself (its components when passed).
fn color_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<Option<ChevronColor>> {
    let v = c.arg(i);
    let Value::Object(o) = &v else {
        return if v.is_nil() {
            Ok(None)
        } else {
            Err(class_cast(&v, "zombie.core.Color"))
        };
    };
    for fixed in [
        ChevronColor::White,
        ChevronColor::Negative,
        ChevronColor::Positive,
    ] {
        if color_value(&fixed).raw_equals(&v) {
            return Ok(Some(fixed));
        }
    }
    let Some(col) = o.as_any().downcast_ref::<ColorObject>() else {
        return Err(class_cast(&v, "zombie.core.Color"));
    };
    let pz_render::Rgba(r, g, b, a) = col.rgba.get();
    let id = Rc::as_ptr(o) as *const () as usize;
    let rc = COLORS.with(|m| {
        m.borrow_mut()
            .entry(id)
            .or_insert_with(|| (Rc::new(Color { r, g, b, a }), v.clone()))
            .0
            .clone()
    });
    Ok(Some(ChevronColor::Other(rc)))
}

// ---- registration ---------------------------------------------------------

/// Register the classes, bound to `sm` and `chars`.
pub fn register(thread: &mut Thread, sm: Rc<ScriptManager>, chars: Rc<RefCell<Characters>>) {
    register_character_stat(thread, &chars);
    register_stats(thread, &chars);
    register_moodles(thread, &sm, &chars);
    register_xp(thread, &sm, &chars);
    register_character(thread, &sm, &chars);
    register_inventory(thread, &sm);
    register_clothing(thread, &sm);
    register_vision(thread, &sm);
    everyday::register(thread);
    deeds::register(thread);
}

/// `register` on the shared ScriptManager and Characters.
pub fn register_shared(thread: &mut Thread) {
    register(thread, shared_script_manager(), shared_characters());
}

fn register_character_stat(thread: &mut Thread, chars: &Rc<RefCell<Characters>>) {
    let b = expose_class(thread, CHARACTER_STAT_CLASS, None);
    for (field, stat) in chars.borrow().sim.character_stats.constants() {
        b.field(field, stat_value(Some(stat)));
    }
    let ch = chars.clone();
    b.static_fn("register", move |c| {
        let id = str_arg(c, 0).map(|s| s.to_string()).unwrap_or_default();
        let s = ch.borrow_mut().sim.character_stats.register(
            &id,
            float_arg(c, 1),
            float_arg(c, 2),
            float_arg(c, 3),
        );
        Ok(c.push(stat_value(Some(&s))))
    });
    let ch = chars.clone();
    b.static_fn("getById", move |c| {
        let id = str_arg(c, 0).map(|s| s.to_string()).unwrap_or_default();
        let s = ch.borrow().sim.character_stats.get_by_id(&id);
        Ok(c.push(stat_value(s.as_ref())))
    });
    let this = |c: &NativeCall<'_>| with_this::<CharacterStatObject, _>(c, |o| o.0.clone());
    b.method("getId", move |c| {
        let s = this(c)?;
        Ok(c.push(s.id()))
    });
    b.method("getMinimumValue", move |c| {
        let s = this(c)?;
        Ok(c.push(float_value(s.minimum_value())))
    });
    b.method("getMaximumValue", move |c| {
        let s = this(c)?;
        Ok(c.push(float_value(s.maximum_value())))
    });
    b.method("getDefaultValue", move |c| {
        let s = this(c)?;
        Ok(c.push(float_value(s.default_value())))
    });
    b.method("clamp", move |c| {
        let s = this(c)?;
        Ok(c.push(float_value(s.clamp(float_arg(c, 1)))))
    });
    b.method("isAtMinimum", move |c| {
        let s = this(c)?;
        Ok(c.push(s.is_at_minimum(float_arg(c, 1))))
    });
    b.method("isAtMaximum", move |c| {
        let s = this(c)?;
        Ok(c.push(s.is_at_maximum(float_arg(c, 1))))
    });
    b.method("toString", move |c| {
        let s = this(c)?;
        Ok(c.push(s.to_java_string()))
    });
}

fn stats_this(c: &NativeCall<'_>) -> LuaResult<Rc<dyn LuaObject>> {
    crate::expose::this::<StatsObject>(c)
}

fn with_stats<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut Stats) -> R) -> LuaResult<R> {
    let o = stats_this(c)?;
    Ok(o.as_any().downcast_ref::<StatsObject>().unwrap().with(f))
}

fn register_stats(thread: &mut Thread, chars: &Rc<RefCell<Characters>>) {
    let b = expose_class(thread, STATS_CLASS, None);
    b.ctor(|c| {
        Ok(
            c.push(Value::Object(Rc::new(StatsObject::Owned(RefCell::new(
                Stats::default(),
            ))))),
        )
    });
    type StatFn = fn(&mut Stats, &CharacterStatRef) -> Value;
    let by_stat: [(&str, StatFn); 6] = [
        ("get", |s, k| float_value(s.get(k))),
        ("reset", |s, k| Value::Bool(s.reset(k))),
        ("isAtMinimum", |s, k| Value::Bool(s.is_at_minimum(k))),
        ("isAtMaximum", |s, k| Value::Bool(s.is_at_maximum(k))),
        ("isAboveMinimum", |s, k| Value::Bool(s.is_above_minimum(k))),
        ("toString", |_, _| Value::Nil),
    ];
    for (name, f) in by_stat.into_iter().take(5) {
        b.method(name, move |c| {
            let k = stat_arg(c, 1)?;
            let v = with_stats(c, |s| f(s, &k))?;
            Ok(c.push(v))
        });
    }
    type AmountFn = fn(&mut Stats, &CharacterStatRef, f32) -> bool;
    let by_amount: [(&str, AmountFn); 3] = [
        ("set", |s, k, v| s.set(k, v)),
        ("add", |s, k, v| s.add(k, v)),
        ("remove", |s, k, v| s.remove(k, v)),
    ];
    for (name, f) in by_amount {
        b.method(name, move |c| {
            let k = stat_arg(c, 1)?;
            let v = float_arg(c, 2);
            let r = with_stats(c, |s| f(s, &k, v))?;
            Ok(c.push(r))
        });
    }
    let ch = chars.clone();
    b.method("resetStats", move |c| {
        let defs: CharacterStats = ch.borrow().sim.character_stats.clone();
        with_stats(c, |s| s.reset_stats(&defs))?;
        Ok(0)
    });
    let ch = chars.clone();
    b.method("getNicotineStress", move |c| {
        let defs = ch.borrow().sim.character_stats.clone();
        let v = with_stats(c, |s| s.nicotine_stress(&defs))?.map_err(java_error)?;
        Ok(c.push(float_value(v)))
    });
    b.method("toString", |c| {
        let v = with_stats(c, |s| s.to_java_string())?;
        Ok(c.push(v))
    });
    type IntGet = fn(&Stats) -> i32;
    let ints: [(&str, IntGet); 4] = [
        ("getNumVisibleZombies", Stats::num_visible_zombies),
        ("getVisibleZombies", Stats::num_visible_zombies),
        ("getNumChasingZombies", Stats::num_chasing_zombies),
        ("getNumVeryCloseZombies", Stats::num_very_close_zombies),
    ];
    for (name, f) in ints {
        b.method(name, move |c| {
            let v = with_stats(c, |s| f(s))?;
            Ok(c.push(v))
        });
    }
    b.method("setNumVisibleZombies", |c| {
        let n = int_arg(c, 1);
        with_stats(c, |s| s.set_num_visible_zombies(n))?;
        Ok(0)
    });
    b.method("setLastNumberChasingZombies", |c| {
        let n = int_arg(c, 1);
        with_stats(c, |s| s.set_last_number_chasing_zombies(n))?;
        Ok(0)
    });
    type FloatGet = fn(&Stats) -> f32;
    let floats: [(&str, FloatGet); 4] = [
        ("getLastEndurance", Stats::last_endurance),
        ("getTrippingRotAngle", Stats::tripping_rot_angle),
        ("getEnduranceDangerWarning", |_| {
            Stats::ENDURANCE_DANGER_WARNING
        }),
        ("getEnduranceWarning", |_| Stats::ENDURANCE_WARNING),
    ];
    for (name, f) in floats {
        b.method(name, move |c| {
            let v = with_stats(c, |s| f(s))?;
            Ok(c.push(float_value(v)))
        });
    }
    type FloatSet = fn(&mut Stats, f32);
    let setters: [(&str, FloatSet); 3] = [
        ("setLastEndurance", Stats::set_last_endurance),
        ("setTrippingRotAngle", Stats::set_tripping_rot_angle),
        ("addTrippingRotAngle", Stats::add_tripping_rot_angle),
    ];
    for (name, f) in setters {
        b.method(name, move |c| {
            let v = float_arg(c, 1);
            with_stats(c, |s| f(s, v))?;
            Ok(0)
        });
    }
    b.method("isEnduranceRecharging", |c| {
        let v = with_stats(c, |s| s.is_endurance_recharging())?;
        Ok(c.push(v))
    });
    b.method("isTripping", |c| {
        let v = with_stats(c, |s| s.is_tripping())?;
        Ok(c.push(v))
    });
    b.method("setTripping", |c| {
        let v = bool_arg(c, 1);
        with_stats(c, |s| s.set_tripping(v))?;
        Ok(0)
    });
}

fn moodles_chr(c: &NativeCall<'_>) -> LuaResult<LuaGameCharacterRef> {
    with_this::<MoodlesObject, _>(c, |o| o.0.clone())
}

fn moodle_this(
    c: &NativeCall<'_>,
) -> LuaResult<(LuaGameCharacterRef, Rc<pz_scripts::registry::RegistryKey>)> {
    with_this::<MoodleObject, _>(c, |o| (o.chr.clone(), o.moodle_type.clone()))
}

/// The canonical Lua object of `chr`'s moodle of type `t` (the original
/// hands `Moodle`s to its UI, not to scripts).
pub fn moodle_value(chr: &LuaGameCharacterRef, t: &Rc<pz_scripts::registry::RegistryKey>) -> Value {
    let id = (
        Handle::Moodle,
        Rc::as_ptr(chr) as usize,
        Rc::as_ptr(t) as usize,
    );
    canonical(id, || {
        Value::Object(Rc::new(MoodleObject {
            chr: chr.clone(),
            moodle_type: t.clone(),
        }))
    })
}

fn register_moodles(thread: &mut Thread, sm: &Rc<ScriptManager>, chars: &Rc<RefCell<Characters>>) {
    expose_enum(thread, MOODLE_LEVEL_CLASS, &MoodleLevel::NAMES);
    let b = expose_class(thread, MOODLES_CLASS, None);
    b.field("NeutralMoodleType", Moodles::NEUTRAL_MOODLE_TYPE);
    b.field("GoodMoodleType", Moodles::GOOD_MOODLE_TYPE);
    b.field("BadMoodleType", Moodles::BAD_MOODLE_TYPE);
    let s = sm.clone();
    b.method("getGoodBadNeutral", move |c| {
        let t = key_arg(c, 1)?;
        let chr = moodles_chr(c)?;
        let v = chr.borrow().moodles.good_bad_neutral(&s, t.as_deref());
        Ok(c.push(v))
    });
    b.method("getMoodleLevel", |c| {
        let t = key_arg(c, 1)?;
        let chr = moodles_chr(c)?;
        let v = chr
            .borrow()
            .moodles
            .moodle_level(t.as_deref())
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    b.method("isMaxMoodleLevel", |c| {
        let t = key_arg(c, 1)?;
        let chr = moodles_chr(c)?;
        let v = chr
            .borrow()
            .moodles
            .is_max_moodle_level(t.as_deref())
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    let get_text = || {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        move |k: &str| ctx.get_text(k)
    };
    b.method("getMoodleDisplayString", move |c| {
        let t = key_arg(c, 1)?;
        let chr = moodles_chr(c)?;
        let v = chr
            .borrow()
            .moodles
            .moodle_display_string(t.as_deref(), &get_text())
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    b.method("getMoodleDescriptionString", move |c| {
        let t = key_arg(c, 1)?;
        let chr = moodles_chr(c)?;
        let v = chr
            .borrow()
            .moodles
            .moodle_description_string(t.as_deref(), &get_text())
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    b.method("UI_RefreshNeeded", |c| {
        let chr = moodles_chr(c)?;
        let v = chr.borrow_mut().moodles.ui_refresh_needed();
        Ok(c.push(v))
    });
    b.method("setMoodlesStateChanged", |c| {
        let v = bool_arg(c, 1);
        moodles_chr(c)?
            .borrow_mut()
            .moodles
            .set_moodles_state_changed(v);
        Ok(0)
    });
    let ch = chars.clone();
    let s = sm.clone();
    b.method("Update", move |c| {
        let chr = moodles_chr(c)?;
        let v = character_value(&chr);
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut().update_moodles(&s, &chars, ctx)
        })?;
        Ok(0)
    });

    let b = expose_class(thread, MOODLE_CLASS, None);
    b.method("getMoodleType", |c| {
        let (_, t) = moodle_this(c)?;
        Ok(c.push(key_value(MOODLE_TYPE_CLASS, Some(&t))))
    });
    fn with_moodle<R>(
        c: &NativeCall<'_>,
        f: impl FnOnce(&mut pz_characters::character::Moodle) -> R,
    ) -> LuaResult<R> {
        let (chr, t) = moodle_this(c)?;
        let mut chr = chr.borrow_mut();
        chr.moodles.moodle_mut(&t).map(f).ok_or_else(npe)
    }
    b.method("getLevel", |c| {
        let v = with_moodle(c, |m| m.level())?;
        Ok(c.push(v))
    });
    b.method("getChevronCount", |c| {
        let v = with_moodle(c, |m| m.chevron_count())?;
        Ok(c.push(v))
    });
    b.method("isChevronIsUp", |c| {
        let v = with_moodle(c, |m| m.is_chevron_is_up())?;
        Ok(c.push(v))
    });
    b.method("getChevronColor", |c| {
        let v = with_moodle(c, |m| color_value(m.chevron_color()))?;
        Ok(c.push(v))
    });
    b.method("chevronDifference", |c| {
        let col = color_arg(c, 3)?;
        let (n, up) = (int_arg(c, 1), bool_arg(c, 2));
        // A `null` colour differs from any stored one.
        let v = with_moodle(c, |m| match &col {
            Some(col) => m.chevron_difference(n, up, col),
            None => true,
        })?;
        Ok(c.push(v))
    });
    b.method("setChevron", |c| {
        let col = color_arg(c, 3)?;
        let (n, up) = (int_arg(c, 1), bool_arg(c, 2));
        with_moodle(c, |m| m.set_chevron(n, up, col))?;
        Ok(0)
    });
    let ch = chars.clone();
    let s = sm.clone();
    b.method("Update", move |c| {
        let (chr, t) = moodle_this(c)?;
        let v = character_value(&chr);
        let chars = ch.borrow();
        let changed = with_ctx(c, &v, |ctx| {
            let mut g = chr.borrow_mut();
            let Some(i) = g
                .moodles
                .all()
                .iter()
                .position(|m| m.moodle_type().location == t.location)
            else {
                return Err(ScriptError::new("java.lang.NullPointerException"));
            };
            let mut m = g.moodles.all()[i].clone();
            let r = m.update(&mut g, &s, &chars, ctx);
            *g.moodles.moodle_mut(&t).expect("present") = m;
            r
        })?;
        Ok(c.push(changed))
    });
}

fn xp_chr(c: &NativeCall<'_>) -> LuaResult<LuaGameCharacterRef> {
    with_this::<XpObject, _>(c, |o| o.0.clone())
}

fn register_xp(thread: &mut Thread, sm: &Rc<ScriptManager>, chars: &Rc<RefCell<Characters>>) {
    expose_class(thread, XP_MULTIPLIER_CLASS, None);
    let b = expose_class(thread, XP_CLASS, None);
    let (s, ch) = (sm.clone(), chars.clone());
    b.method("AddXP", move |c| {
        let chr = xp_chr(c)?;
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let amount = float_arg(c, 2);
        let n = c.nargs() - 1;
        let flags: Vec<bool> = (3..=n).map(|i| bool_arg(c, i)).collect();
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            let mut g = chr.borrow_mut();
            let p = perk.as_ref();
            match n {
                // AddXP(perk, amount)
                2 => g.add_xp(&s, &chars, p, amount, ctx),
                // AddXP(perk, amount, noMultiplier[, haloText])
                3 => g.add_xp_no_multiplier_flag(&s, &chars, p, amount, flags[0], false, ctx),
                4 => g.add_xp_no_multiplier_flag(&s, &chars, p, amount, flags[0], flags[1], ctx),
                // AddXP(perk, amount, callLua, doXPBoost, remote[, haloText])
                5 => g.add_xp_full(
                    &s, &chars, p, amount, flags[0], flags[1], flags[2], false, ctx,
                ),
                _ => g.add_xp_full(
                    &s, &chars, p, amount, flags[0], flags[1], flags[2], flags[3], ctx,
                ),
            }
        })?;
        Ok(0)
    });
    // Global `addXp(player, perk, amount)`: in single player,
    // `player.getXp().AddXP(perk, amount)` when `player.isExistInTheWorld()`.
    // The port keeps no `square.movingObjects` lists, so a character is in
    // the world when its current square is a square of the current cell.
    let (s, ch) = (sm.clone(), chars.clone());
    crate::expose::global(thread, "addXp", move |c| {
        let chr = chr_of(c)?;
        let square = chr.borrow().current_square_xyz();
        let in_world =
            square.is_some_and(|(x, y, z)| !crate::bind_world::square_value(x, y, z).is_nil());
        if !in_world {
            return Ok(0);
        }
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let amount = float_arg(c, 2);
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut().add_xp(&s, &chars, perk.as_ref(), amount, ctx)
        })?;
        Ok(0)
    });
    let (s, ch) = (sm.clone(), chars.clone());
    b.method("AddXPHaloText", move |c| {
        let chr = xp_chr(c)?;
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let amount = float_arg(c, 2);
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut()
                .add_xp_halo_text(&s, &chars, perk.as_ref(), amount, ctx)
        })?;
        Ok(0)
    });
    let (s, ch) = (sm.clone(), chars.clone());
    b.method("AddXPNoMultiplier", move |c| {
        let chr = xp_chr(c)?;
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let amount = float_arg(c, 2);
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut()
                .add_xp_no_multiplier(&s, &chars, perk.as_ref(), amount, ctx)
        })?;
        Ok(0)
    });
    b.method("addXpMultiplier", |c| {
        let chr = xp_chr(c)?;
        let perk = perk_arg(c, 1)?.ok_or_else(npe)?;
        chr.borrow_mut()
            .xp
            .add_xp_multiplier(&perk, float_arg(c, 2), int_arg(c, 3), int_arg(c, 4));
        Ok(0)
    });
    b.method("getMultiplier", |c| {
        let chr = xp_chr(c)?;
        let v = perk_arg(c, 1)?.map_or(0.0, |p| chr.borrow().xp.multiplier(&p));
        Ok(c.push(float_value(v)))
    });
    b.method("getMultiplierMap", |c| {
        let chr = xp_chr(c)?;
        let read = move || {
            chr.borrow()
                .xp
                .xp_map_multiplier
                .iter()
                .map(|(p, m)| {
                    (
                        perk_value(Some(p)),
                        Value::Object(Rc::new(XpMultiplierObject(*m))),
                    )
                })
                .collect()
        };
        Ok(c.push(Value::Object(Rc::new(JavaMap::live(read, None)))))
    });
    b.method("getPerkBoost", |c| {
        let chr = xp_chr(c)?;
        let perk = perk_arg(c, 1)?;
        let v = match perk {
            Some(p) => chr.borrow().xp_perk_boost(&p).map_err(java_error)?,
            // `getXPBoostMap().get(null)`: no entry.
            None => 0,
        };
        Ok(c.push(v))
    });
    let ch = chars.clone();
    b.method("setPerkBoost", move |c| {
        let chr = xp_chr(c)?;
        let perk = perk_arg(c, 1)?;
        let chars = ch.borrow();
        chr.borrow_mut()
            .xp_set_perk_boost(&chars, perk.as_ref(), int_arg(c, 2))
            .map_err(java_error)?;
        Ok(0)
    });
    b.method("getLevel", |c| {
        let v = xp_chr(c)?.borrow().xp.level();
        Ok(c.push(v))
    });
    b.method("setLevel", |c| {
        let l = int_arg(c, 1);
        xp_chr(c)?.borrow_mut().xp.set_level(l);
        Ok(0)
    });
    b.method("getTotalXp", |c| {
        let v = xp_chr(c)?.borrow().xp.total_xp();
        Ok(c.push(float_value(v)))
    });
    b.method("setTotalXP", |c| {
        let v = float_arg(c, 1);
        xp_chr(c)?.borrow_mut().xp.set_total_xp(v);
        Ok(0)
    });
    b.method("getXP", |c| {
        let chr = xp_chr(c)?;
        let v = perk_arg(c, 1)?.map_or(0.0, |p| chr.borrow().xp.xp(&p));
        Ok(c.push(float_value(v)))
    });
    let ch = chars.clone();
    b.method("setXPToLevel", move |c| {
        let chr = xp_chr(c)?;
        let v = character_value(&chr);
        let Some(perk) = perk_arg(c, 1)? else {
            return Ok(0);
        };
        let level = int_arg(c, 2);
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut()
                .xp_set_xp_to_level(&chars, &perk, level, ctx)
        })?;
        Ok(0)
    });

    let b = expose_class(thread, PERK_INFO_CLASS, None);
    b.method("getLevel", |c| {
        let (chr, perk) = with_this::<PerkInfoObject, _>(c, |o| (o.chr.clone(), o.perk.clone()))?;
        let v = chr.borrow().perk_level(Some(&perk));
        Ok(c.push(v))
    });
}

fn perk_info_value(chr: &LuaGameCharacterRef, perk: &PerkRef) -> Value {
    let id = (
        Handle::PerkInfo,
        Rc::as_ptr(chr) as usize,
        Rc::as_ptr(perk) as usize,
    );
    canonical(id, || {
        Value::Object(Rc::new(PerkInfoObject {
            chr: chr.clone(),
            perk: perk.clone(),
        }))
    })
}

fn running_query(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let sm = shared_script_manager();
    let running = chr_of(c)?.borrow().is_running(&sm);
    Ok(c.push(running))
}

fn sprint_query(c: &mut NativeCall<'_>, can_sprint: bool) -> LuaResult<usize> {
    // canSprint's only context read is Core.gameMode. Resolve it at this
    // call, so Lua changes are visible even with an older FrameSim installed.
    struct SprintMode(String);
    impl SimContext for SprintMode {
        fn game_mode(&self) -> &str {
            &self.0
        }
    }
    let tutorial = crate::bind_core::shared_core().borrow().is_tutorial()
        .map_err(crate::bind_core::game_mode_error)?;
    let mode = SprintMode(if tutorial { "Tutorial" } else { "" }.to_owned());
    let sm = shared_script_manager();
    let chr = chr_of(c)?;
    let chr = chr.borrow();
    let value = if can_sprint {
        chr.can_sprint(&sm, &mode)
    } else {
        chr.is_sprinting(&sm, &mode)
    };
    Ok(c.push(value))
}

fn register_character(
    thread: &mut Thread,
    sm: &Rc<ScriptManager>,
    chars: &Rc<RefCell<Characters>>,
) {
    let b = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    for class in [
        ISO_PLAYER_CLASS,
        ISO_SURVIVOR_CLASS,
        ISO_ZOMBIE_CLASS,
        ISO_ANIMAL_CLASS,
    ] {
        let sub = expose_class(thread, class, Some(ISO_GAME_CHARACTER_CLASS));
        if class == ISO_PLAYER_CLASS || class == ISO_ANIMAL_CLASS {
            control::register_player(&sub);
            climb::register_player(&sub);
        }
    }
    control::register(&b);
    climb::register(&b);
    outline::register(&b);
    control::register_globals(thread);
    known_poison::register(&b, sm, chars);
    reading::register(&b);
    read_flags::register(&b);
    safety::register(thread);
    // getCharacterGender(): FEMALE without a descriptor, else the
    // descriptor's. isFemale(): true when that gender is FEMALE.
    b.method("getCharacterGender", |c| {
        let gender = character_gender(&chr_of(c)?);
        Ok(c.push(crate::bind_characters::gender_value(gender)))
    });
    b.method("isFemale", |c| {
        let gender = character_gender(&chr_of(c)?);
        Ok(c.push(gender == pz_characters::CharacterGender::Female))
    });
    // setFemale(b): setCharacterGender(FEMALE or MALE), which sets the
    // descriptor's gender and does nothing without a descriptor.
    b.method("setFemale", |c| {
        let female = bool_arg(c, 1);
        if let Some(d) = &chr_of(c)?.borrow().descriptor {
            d.borrow_mut().set_female(female);
        }
        Ok(0)
    });
    // `IsoObject`'s: someone is on no square's list of objects, nor plugged in.
    b.method("getObjectIndex", |c| Ok(c.push(-1)));
    b.method("checkObjectPowered", |c| Ok(c.push(false)));
    b.method("createKeyRing", key_ring::create_key_ring);
    b.method(
        "canUseAsGenericCraftingSurface",
        crafting_surface::can_use_as_generic_crafting_surface,
    );
    b.method("getModData", |c| {
        let table = chr_of(c)?.borrow_mut().get_mod_data();
        Ok(c.push(table))
    });
    b.method("getMusicIntensityEventModData", |c| {
        let chr = chr_of(c)?;
        let body = chr.try_borrow().map_err(|_| crate::bind_world_object::borrowed("character music data"))?;
        let value = str_arg(c, 1).map_or(Value::Nil, |key| body.music_intensity_event_data(&key));
        Ok(c.push(value))
    });
    b.method("setMusicIntensityEventModData", |c| {
        let chr = chr_of(c)?;
        if let Some(key) = str_arg(c, 1) {
            chr.try_borrow_mut().map_err(|_| crate::bind_world_object::borrowed("character music data"))?
                .set_music_intensity_event_data(&key, c.arg(2));
        }
        Ok(0)
    });
    b.method("hasModData", |c| {
        let has_data = chr_of(c)?.borrow().has_mod_data();
        Ok(c.push(has_data))
    });
    b.method("setModData", |c| {
        let table = match c.arg(1) {
            Value::Nil => None,
            Value::Table(table) => Some(table),
            _ => return Err(LuaError::runtime("Expected a KahluaTable")),
        };
        chr_of(c)?.borrow_mut().mod_data = table;
        Ok(0)
    });
    b.method("getX", |c| {
        let v = chr_of(c)?.borrow().vars.x;
        Ok(c.push(float_value(v)))
    });
    b.method("getY", |c| {
        let v = chr_of(c)?.borrow().vars.y;
        Ok(c.push(float_value(v)))
    });
    b.method("getZ", |c| {
        let v = chr_of(c)?.borrow().vars.z;
        Ok(c.push(float_value(v)))
    });
    // The character holds its current square's coordinates; return the
    // same handle the world exposes, including `nil` for an unloaded square.
    for name in ["getCurrentSquare", "getSquare"] {
        b.method(name, |c| {
            let square = chr_of(c)?.borrow().current_square_xyz();
            let value = square.map_or(Value::Nil, |(x, y, z)| {
                crate::bind_world::square_value(x, y, z)
            });
            Ok(c.push(value))
        });
    }
    // `IsoMovingObject.isOutside()`: `current != null && current.isOutside()`.
    b.method("isOutside", |c| {
        let square = chr_of(c)?.borrow().current_square_xyz();
        let v = match square {
            Some((x, y, z)) if !crate::bind_world::square_value(x, y, z).is_nil() => {
                crate::bind_world::square_queries::square_is_outside(x, y, z)?
            }
            _ => false,
        };
        Ok(c.push(v))
    });
    b.method("getCell", |c| {
        chr_of(c)?;
        Ok(c.push(crate::bind_world::current_cell()))
    });
    // `new IsoSurvivor(desc, cell, x, y, z)` (character creation's avatar):
    // `GameCharacter::new_survivor`, `desc.setInstance(this)`, then the
    // `OnCreateSurvivor` and `OnCreateLivingCharacter` events.
    {
        let sm = sm.clone();
        expose_class(thread, ISO_SURVIVOR_CLASS, Some(ISO_GAME_CHARACTER_CLASS)).ctor(move |c| {
            let d = desc_arg(c, 0)?;
            let desc_value = c.arg(0);
            adopt_survivor_desc_value(&desc_value);
            let chr = Rc::new(RefCell::new(LuaGameCharacter::new_survivor(
                &sm,
                d.clone(),
                || {
                    crate::bind_items::create_item("Base.BareHands", 1.0)
                        .map(|i| i.borrow().clone())
                },
            )));
            let v = character_value(&chr);
            set_survivor_desc_instance(&d, v.clone());
            if let Some(sink) = SINK.with(|s| s.borrow().clone()) {
                sink(c.thread, "OnCreateSurvivor", std::slice::from_ref(&v));
                sink(
                    c.thread,
                    "OnCreateLivingCharacter",
                    &[v.clone(), desc_value],
                );
            }
            Ok(c.push(v))
        });
    }
    b.method("getStats", |c| {
        let chr = chr_of(c)?;
        let v = canonical((Handle::Stats, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(StatsObject::Of(chr.clone())))
        });
        Ok(c.push(v))
    });
    // getCharacterTraits(): the characterTraits field (one Lua object).
    b.method("getCharacterTraits", |c| {
        let chr = chr_of(c)?;
        let v = canonical((Handle::Traits, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(crate::bind_characters::CharacterTraitsObject::Of(chr.clone())))
        });
        Ok(c.push(v))
    });
    b.method("getSafety", safety::get_safety);
    b.method("getMoodles", |c| {
        let chr = chr_of(c)?;
        let v = canonical((Handle::Moodles, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(MoodlesObject(chr.clone())))
        });
        Ok(c.push(v))
    });
    b.method("getXp", |c| {
        let chr = chr_of(c)?;
        let v = canonical((Handle::Xp, Rc::as_ptr(&chr) as usize, 0), || {
            Value::Object(Rc::new(XpObject(chr.clone())))
        });
        Ok(c.push(v))
    });
    b.method("getPerkLevel", |c| {
        let perk = perk_arg(c, 1)?;
        let v = chr_of(c)?.borrow().perk_level(perk.as_ref());
        Ok(c.push(v))
    });
    b.method("setPerkLevelDebug", |c| {
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let level = int_arg(c, 2);
        with_ctx(c, &v, |ctx| {
            // `null` is stored as a PerkInfo with no perk in the original;
            // nothing can read it back.
            if let Some(p) = &perk {
                chr.borrow_mut().set_perk_level_debug(p, level, ctx);
            }
            Ok(())
        })?;
        Ok(0)
    });
    let ch = chars.clone();
    b.method("LevelPerk", move |c| {
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut().level_perk(&chars, perk.as_ref(), ctx)
        })?;
        Ok(0)
    });
    let ch = chars.clone();
    b.method("LoseLevel", move |c| {
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let perk = perk_arg(c, 1)?;
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            // `null` finds no PerkInfo: the level-0 event with a nil perk is
            // not raised here.
            if let Some(p) = &perk {
                chr.borrow_mut().lose_level(&chars, p, ctx);
            }
            Ok(())
        })?;
        Ok(0)
    });
    b.method("level0", |c| {
        let perk = perk_arg(c, 1)?;
        if let Some(p) = perk {
            chr_of(c)?.borrow_mut().level0(&p);
        }
        Ok(0)
    });
    b.method("getPerkInfo", |c| {
        let chr = chr_of(c)?;
        let perk = perk_arg(c, 1)?;
        let found = chr
            .borrow()
            .perk_info(perk.as_ref())
            .map(|i| i.perk.clone());
        Ok(c.push(found.map_or(Value::Nil, |p| perk_info_value(&chr, &p))))
    });
    b.method("getPerkList", |c| {
        let chr = chr_of(c)?;
        let read = move || {
            chr.borrow()
                .perk_list
                .iter()
                .map(|i| perk_info_value(&chr, &i.perk))
                .collect()
        };
        Ok(c.push(Value::Object(Rc::new(JavaList::live(read, None)))))
    });
    b.method("getPerkToUnit", |c| {
        let perk = perk_arg(c, 1)?.ok_or_else(npe)?;
        let v = chr_of(c)?.borrow().perk_to_unit(&perk);
        Ok(c.push(float_value(v)))
    });
    let ch = chars.clone();
    b.method("getXpForLevel", move |c| {
        let v = chr_of(c)?
            .borrow()
            .xp_for_level(&ch.borrow(), int_arg(c, 1))
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    let ch = chars.clone();
    b.method("getLevelUpLevels", move |c| {
        let v = chr_of(c)?
            .borrow()
            .level_up_levels(&ch.borrow(), int_arg(c, 1))
            .map_err(java_error)?;
        Ok(c.push(v))
    });
    let ch = chars.clone();
    b.method("getLevelMaxForXp", move |c| {
        let v = chr_of(c)?.borrow().level_max_for_xp(&ch.borrow());
        Ok(c.push(v))
    });
    b.method("hasTrait", |c| {
        let chr = chr_of(c)?;
        // `hasTrait(CharacterTrait...)` with several arguments: any of them.
        let mut any = false;
        for i in 1..c.nargs().max(2) {
            let t = key_arg(c, i)?;
            if chr
                .borrow()
                .character_traits
                .get(t.as_ref())
                .map_err(java_error)?
            {
                any = true;
                break;
            }
        }
        Ok(c.push(any))
    });
    let s = sm.clone();
    b.method("isWearingAwkwardGloves", move |c| {
        let v = chr_of(c)?.borrow().is_wearing_awkward_gloves(&s);
        Ok(c.push(v))
    });
    // `isRecipeKnown(CraftRecipe[, actuallyKnown])`: unless `actuallyKnown`,
    // `SandboxOptions.seeNotLearntRecipe` makes every recipe known.
    // `isRecipeKnown(Recipe)` checks its original name, and
    // `isRecipeKnown(name[, actuallyKnown])` the `Recipe` of that name, else
    // the name itself.
    let s = sm.clone();
    b.method("isRecipeKnown", move |c| {
        use pz_scripts::objects::entity::components::crafting::CraftRecipe;
        use pz_scripts::objects::recipes::Recipe;
        fn see_not_learnt(t: &mut Thread) -> LuaResult<bool> {
            crate::bind_sandbox::instance(t)?;
            crate::bind_sandbox::current_bool("SeeNotLearntRecipe")
                .ok_or_else(|| crate::bind_world_object::unsupported("SandboxOptions.seeNotLearntRecipe"))
        }
        let know_all = |c: &NativeCall<'_>| -> LuaResult<bool> {
            let ctx = current_sim_context();
            Ok(chr_of(c)?.borrow().cheats.is_set(&*ctx, "KNOW_ALL_RECIPES"))
        };
        let known = |c: &NativeCall<'_>, name: Option<&str>| -> LuaResult<bool> {
            let chr = chr_of(c)?;
            let chr = chr.borrow();
            Ok(name.is_some_and(|n| chr.known_recipes.iter().any(|k| k == n)))
        };
        // `isRecipeKnown(Recipe)`.
        let old_recipe = |c: &mut NativeCall<'_>, r: &Recipe| -> LuaResult<bool> {
            if know_all(c)? || see_not_learnt(c.thread)? {
                return Ok(true);
            }
            known(c, r.originalname())
        };
        let actually = c.arg(2).truthy();
        let (craft, old) = match c.arg(1) {
            Value::Str(name) => {
                let v = match pz_scripts::objects::recipes::get_recipe(&s, &name) {
                    Some(r) => old_recipe(c, &r.borrow())?,
                    None => (!actually && see_not_learnt(c.thread)?) || know_all(c)? || known(c, Some(&*name))?,
                };
                return Ok(c.push(v));
            }
            Value::Object(o) => match o.as_any().downcast_ref::<crate::bind_scripts::ScriptHandle>() {
                Some(h) => (h.root.downcast::<CraftRecipe>(), h.root.downcast::<Recipe>()),
                None => (None, None),
            },
            _ => (None, None),
        };
        if let Some(r) = old {
            let v = old_recipe(c, &r.borrow())?;
            return Ok(c.push(v));
        }
        let Some(recipe) = craft else {
            return Err(LuaError::runtime("java.lang.ClassCastException: not a recipe"));
        };
        if !actually && see_not_learnt(c.thread)? {
            return Ok(c.push(true));
        }
        let r = recipe.borrow();
        let v = know_all(c)?
            || !r.need_to_be_learn()
            || known(c, r.name())?
            || known(c, r.meta_recipe())?
            || known(c, r.translation_name())?;
        Ok(c.push(v))
    });
    let s = sm.clone();
    b.method("isInventive", move |c| {
        let v = chr_of(c)?.borrow().is_inventive(&s).map_err(java_error)?;
        Ok(c.push(v))
    });
    b.method("isUnlimitedEndurance", |c| {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        let v = chr_of(c)?.borrow().is_unlimited_endurance(&*ctx);
        Ok(c.push(v))
    });
    b.method("getZombieKills", |c| {
        let v = chr_of(c)?.borrow().zombie_kills;
        Ok(c.push(v))
    });
    // `isBuildCheat()`: `getCheats().isSet(CheatType.BUILD)`.
    b.method("isBuildCheat", |c| {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        let v = chr_of(c)?.borrow().cheats.is_set(&*ctx, "BUILD");
        Ok(c.push(v))
    });
    // `isCheatSet(CheatType)`: `getCheats().isSet(cheat)`.
    b.method("isCheatSet", |c| {
        let cheat = match c.arg(1) {
            Value::Nil => None,
            Value::Object(o) => match o.as_any().downcast_ref::<crate::expose::JavaEnum>() {
                Some(e) if e.class == crate::bind_cheat_type::CHEAT_TYPE_CLASS => Some(e.name),
                _ => return Err(class_cast(&c.arg(1), crate::bind_cheat_type::CHEAT_TYPE_CLASS)),
            },
            other => return Err(class_cast(&other, crate::bind_cheat_type::CHEAT_TYPE_CLASS)),
        };
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        // `EnumSet.contains(null)` is false.
        let chr = chr_of(c)?;
        let v = cheat.is_some_and(|n| chr.borrow().cheats.is_set(&*ctx, n));
        Ok(c.push(v))
    });
    b.method("isGodMod", |c| {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        let v = chr_of(c)?.borrow().is_god_mod(&*ctx);
        Ok(c.push(v))
    });
    // `getCheats().isSet(CheatType.MOVABLES)`.
    b.method("isMovablesCheat", |c| {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        let v = chr_of(c)?.borrow().cheats.is_set(&*ctx, "MOVABLES");
        Ok(c.push(v))
    });
    b.method("isAsleep", |c| {
        let v = chr_of(c)?.borrow().is_asleep();
        Ok(c.push(v))
    });
    b.method("isSneaking", |c| {
        let v = chr_of(c)?.borrow().is_sneaking();
        Ok(c.push(v))
    });
    b.method("isRunning", running_query);
    // `IsoPlayer.isBuildButtonDown()` and `isBuildButtonReleased()`: the left
    // button, when it was the world and not a window that was pressed.
    b.method("isBuildButtonDown", |c| {
        let v = pz_ui::with_ui(|m| m.mouse.world_press && m.mouse.is_button_down(0));
        Ok(c.push(v))
    });
    b.method("isBuildButtonReleased", |c| {
        let v = pz_ui::with_ui(|m| m.mouse.world_press && m.mouse.is_button_released(0));
        Ok(c.push(v))
    });
    // IsoObject.getDir delegates to the virtual getForwardIsoDirection;
    // characters inherit its read of the current dir field.
    for name in ["getDir", "getForwardIsoDirection"] {
        b.method(name, |c| {
            let direction = chr_of(c)?.borrow().vars.dir;
            Ok(c.push(crate::expose::enum_value(
                crate::bind_iso_enums::ISO_DIRECTIONS,
                &format!("{direction:?}"),
            )))
        });
    }
    b.method("isDraggingCorpse", |c| {
        let value = chr_of(c)?.borrow().is_dragging_corpse();
        Ok(c.push(value))
    });
    b.method("isSprinting", |c| sprint_query(c, false));
    b.method("canSprint", |c| sprint_query(c, true));
    b.method("setSneaking", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow_mut().environment.sneaking = v;
        Ok(0)
    });
    b.method("setAsleep", |c| {
        let v = bool_arg(c, 1);
        chr_of(c)?.borrow_mut().asleep = v;
        Ok(0)
    });
    b.method("isDead", |c| {
        let v = chr_of(c)?.borrow().is_dead();
        Ok(c.push(v))
    });
    b.method("getMaxWeight", |c| {
        let v = chr_of(c)?.borrow().max_weight();
        Ok(c.push(v))
    });
    b.method("setMaxWeight", |c| {
        let v = int_arg(c, 1);
        chr_of(c)?.borrow_mut().max_weight = v;
        Ok(0)
    });
    b.method("getBedType", |c| {
        let v = chr_of(c)?.borrow().bed_type.clone();
        Ok(c.push(v))
    });
    b.method("setBedType", |c| {
        let v = str_arg(c, 1).map(|s| s.to_string()).unwrap_or_default();
        chr_of(c)?.borrow_mut().bed_type = v;
        Ok(0)
    });
    // `IsoPlayer.setHoursSurvived(hours)`.
    b.method("setHoursSurvived", |c| {
        let v = num_arg(c, 1);
        chr_of(c)?.borrow_mut().hours_survived = v;
        Ok(0)
    });
    b.method("getHoursSurvived", |c| {
        let ctx = CONTEXT.with(|c| c.borrow().clone());
        let v = chr_of(c)?.borrow().hours_survived(&*ctx);
        Ok(c.push(v))
    });
    let (s, ch) = (sm.clone(), chars.clone());
    b.method("getRecoveryMod", move |c| {
        let v = chr_of(c)?
            .borrow()
            .recovery_mod(&s, &ch.borrow())
            .map_err(java_error)?;
        Ok(c.push(float_value(v)))
    });
    let (s, ch) = (sm.clone(), chars.clone());
    b.method("updateEnduranceWhileSitting", move |c| {
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut()
                .update_endurance_while_sitting(&s, &chars, ctx)
        })?;
        Ok(0)
    });
    b.method("getDescriptor", |c| {
        let d = chr_of(c)?.borrow().descriptor.clone();
        Ok(c.push(d.as_ref().map_or(Value::Nil, survivor_desc_value)))
    });
    b.method("setDescriptor", |c| {
        let d = if c.arg(1).is_nil() {
            None
        } else {
            Some(desc_arg(c, 1)?)
        };
        adopt_survivor_desc_value(&c.arg(1));
        chr_of(c)?.borrow_mut().descriptor = d;
        Ok(0)
    });
    b.method("modifyTraitXPBoost", |c| {
        let def = trait_def_arg(c, 1)?;
        let removing = bool_arg(c, 2);
        chr_of(c)?
            .borrow_mut()
            .modify_trait_xp_boost(def.as_ref(), removing)
            .map_err(java_error)?;
        Ok(0)
    });
    let (s, ch) = (sm.clone(), chars.clone());
    b.method("applyTraits", move |c| {
        let chr = chr_of(c)?;
        let v = character_value(&chr);
        let traits: Option<Vec<Option<Rc<pz_scripts::registry::RegistryKey>>>> = match c.arg(1) {
            Value::Nil => None,
            Value::Object(o) => {
                let list = o
                    .as_any()
                    .downcast_ref::<JavaList>()
                    .ok_or_else(|| class_cast(&c.arg(1), "java.util.List"))?;
                let mut out = Vec::new();
                for item in list.snapshot() {
                    out.push(match &item {
                        Value::Nil => None,
                        Value::Object(k) => Some(
                            k.as_any()
                                .downcast_ref::<crate::bind_registry::KeyObject>()
                                .map(|k| k.key.clone())
                                .ok_or_else(|| {
                                    class_cast(&item, crate::bind_registry::CHARACTER_TRAIT_CLASS)
                                })?,
                        ),
                        other => {
                            return Err(class_cast(
                                other,
                                crate::bind_registry::CHARACTER_TRAIT_CLASS,
                            ))
                        }
                    });
                }
                Some(out)
            }
            other => return Err(class_cast(&other, "java.util.List")),
        };
        let chars = ch.borrow();
        with_ctx(c, &v, |ctx| {
            chr.borrow_mut()
                .apply_traits(&s, &chars, traits.as_deref(), ctx)
        })?;
        Ok(0)
    });
    let s = sm.clone();
    b.method("applyProfessionRecipes", move |c| {
        chr_of(c)?
            .borrow_mut()
            .apply_profession_recipes(&s)
            .map_err(java_error)?;
        Ok(0)
    });
    let s = sm.clone();
    b.method("applyCharacterTraitsRecipes", move |c| {
        chr_of(c)?.borrow_mut().apply_character_traits_recipes(&s);
        Ok(0)
    });
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pz_characters::SurvivorDesc;
    use pz_kahlua::TableRef;
    use pz_scripts::registry::builtin::{
        BuiltinTables, CharacterStatDecl, MoodleStatDecl, PerkDecl, PerkInit,
    };

    pub(crate) fn run(t: &mut Thread, src: &str) -> Result<(), String> {
        let p = pz_kahlua::compiler::compile(src, Some("test"), Some("test"), None).unwrap();
        let f = Value::Closure(pz_kahlua::vm::LuaClosure::new(
            Rc::new(p),
            t.globals().clone(),
        ));
        t.pcall(&f, &[])
            .map(|_| ())
            .map_err(|(e, tr)| format!("{}\n{tr}", pz_kahlua::exec::java_value_of(&e)))
    }

    /// Invented stats, moodle types, traits and perks.
    fn setup() -> (Thread, LuaGameCharacterRef, Rc<RefCell<Vec<String>>>) {
        setup_with(ScriptManager::new())
    }

    pub(crate) fn setup_with(
        sm: ScriptManager,
    ) -> (Thread, LuaGameCharacterRef, Rc<RefCell<Vec<String>>>) {
        let mut t = Thread::new(TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        run(&mut t, "function assert(v, msg) if not v then error(msg or 'assertion failed!', 2) end return v end")
            .unwrap();
        crate::bind_java_util::register(&mut t);
        let sm = Rc::new(sm);
        crate::bind_registry::install_script_manager(sm.clone());
        {
            let mut st = sm.statics.items.borrow_mut();
            for (reg, field, id) in [
                ("character_trait", "FAST_LEARNER", "t:quick"),
                ("character_trait", "STRONG", "t:strong"),
                ("character_trait", "SLOW_LEARNER", "t:slow"),
                ("character_trait", "PACIFIST", "t:calm"),
                ("character_trait", "CRAFTY", "t:handy"),
                ("moodle_type", "PANIC", "t:Scared"),
                ("moodle_type", "FOOD_EATEN", "t:Fed"),
            ] {
                sm.registries
                    .get(reg)
                    .unwrap()
                    .borrow_mut()
                    .register_id(id, false)
                    .unwrap();
                st.constants.insert(reg, field, id);
            }
        }
        let mut tables = BuiltinTables::default();
        for f in [
            "PANIC",
            "FITNESS",
            "STRESS",
            "NICOTINE_WITHDRAWAL",
            "TEMPERATURE",
            "ZOMBIE_INFECTION",
        ] {
            let max = if f == "PANIC" { 100.0 } else { 1.0 };
            tables.character_stats.push(CharacterStatDecl {
                field: f.into(),
                id: f.to_lowercase(),
                minimum: if f == "FITNESS" { -1.0 } else { 0.0 },
                maximum: max,
                default: 0.0,
            });
        }
        tables.moodle_stats = vec![MoodleStatDecl {
            field: "PANIC".into(),
            moodle_type: "PANIC".into(),
            thresholds: [0.0, 5.0, 10.0, 20.0, 40.0],
        }];
        tables.level_up_levels = vec![5, 10];
        let decl = |f: &str| PerkDecl {
            field: f.into(),
            id: f.into(),
            parent: None,
        };
        tables.perks = ["None", "Fitness", "Strength", "Sprinting", "Knit", "MAX"]
            .map(decl)
            .to_vec();
        tables.perk_ids = tables.perks.iter().map(|p| p.id.clone()).collect();
        let xp = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100];
        tables.perk_init = vec![PerkInit::SetParent {
            perk: "None".into(),
            parent: "None".into(),
        }];
        for p in ["Fitness", "Strength", "Sprinting", "Knit"] {
            tables.perk_init.push(PerkInit::AddPerk {
                perk: p.into(),
                translation: p.into(),
                parent: None,
                xp,
                passiv: false,
            });
        }
        *sm.builtin_tables.borrow_mut() = tables.clone();
        let mut chars = Characters {
            perks: pz_characters::PerkFactory::from_tables(&tables).unwrap(),
            ..Default::default()
        };
        chars.perks.init(&tables, &|k| k.to_string()).unwrap();
        chars.sim = pz_characters::SimStatics::from_tables(&tables).unwrap();
        let desc = SurvivorDesc::<LuaItem>::new_unregistered(&mut chars, &sm).unwrap();
        let chars = Rc::new(RefCell::new(chars));
        crate::bind_registry::register(&mut t, sm.clone());
        crate::bind_characters::register(&mut t, sm.clone(), chars.clone());
        crate::bind_skills::register(&mut t, sm.clone(), chars.clone());
        register(&mut t, sm.clone(), chars);
        let mut chr = GameCharacter::new(&sm, CharacterKind::Player);
        chr.in_players = true;
        chr.descriptor = Some(Rc::new(RefCell::new(desc)));
        let chr = Rc::new(RefCell::new(chr));
        t.globals().set_str("player", character_value(&chr));
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let l = log.clone();
        install_event_sink(Rc::new(
            move |_t: &mut Thread, name: &str, args: &[Value]| {
                let rest: Vec<String> = args
                    .iter()
                    .skip(1)
                    .map(pz_kahlua::exec::java_value_of)
                    .collect();
                l.borrow_mut().push(format!("{name} {}", rest.join(" ")));
            },
        ));
        (t, chr, log)
    }

    #[test]
    fn smash_car_window_hits_the_retained_part_on_the_animation_event() {
        use pz_characters::character::state::{StateCx, StateWorld};
        use pz_vehicles::{part::{VehiclePart, VehicleWindow}, vehicle::BaseVehicle};
        let (mut thread, player, _) = setup();
        crate::bind_vehicles::register(&mut thread);
        let vehicle = BaseVehicle::new();
        let part = VehiclePart::new(&vehicle);
        part.st_mut().window = Some(VehicleWindow::default());
        part.set_condition(85);
        thread.globals().set_str("panePart", pz_vehicles::lua::part_value(&part));
        run(&mut thread, "player:smashCarWindow(panePart); assert(panePart:getWindow():getHealth() == 85)").unwrap();
        let weak = Rc::downgrade(&vehicle);
        drop(vehicle);
        assert!(weak.upgrade().is_some());
        struct World;
        impl StateWorld<LuaItem> for World {}
        let script = shared_script_manager();
        let chars = shared_characters();
        let chars = chars.borrow();
        let sim = current_sim_context();
        let mut world = World;
        let mut cx = StateCx::new(&script, &chars, &*sim, &mut world);
        let state = pz_characters::character::states::window::smash_window();
        let event = pz_anim::AnimEventRecord {
            state_name: None, layer_depth: -1, track: None,
            event: Rc::new(pz_anim::AnimEvent { event_name: "AttackCollisionCheck".into(), ..Default::default() }),
        };
        state.anim_event(&mut player.borrow_mut(), &mut cx, &event);
        run(&mut thread, r#"
            local pane = panePart:getWindow()
            assert(pane:isDestroyed())
            panePart:setCondition(40)
            pane:setOpen(true)
            pane:hit(player)
            assert(pane:isDestroyed())
        "#).unwrap();
    }

    #[test]
    fn music_events_belong_to_the_player_across_handles_and_frames() {
        let (mut thread, player, _) = setup();
        crate::bind_audio::register(&mut thread);
        let other = Rc::new(RefCell::new(GameCharacter::new(&shared_script_manager(), CharacterKind::Player)));
        thread.globals().set_str("otherPlayer", character_value(&other));
        player.borrow().player.music_intensity_events.update_at(1000);
        run(&mut thread, r#"
            MusicIntensityConfig.getInstance():initEvents({
                {id="SearchNewContainer", intensity=-10, duration=30000, multiple=false}
            })
            local events = player:getMusicIntensityEvents()
            assert(events == player:getMusicIntensityEvents())
            assert(events ~= otherPlayer:getMusicIntensityEvents())
            player:triggerMusicIntensityEvent("missing")
            player:triggerMusicIntensityEvent("SearchNewContainer")
            local first = events:getEventByIndex(0)
            player:triggerMusicIntensityEvent("SearchNewContainer")
            assert(first == events:findEventById("SearchNewContainer") and events:getEventCount() == 1)
            assert(otherPlayer:getMusicIntensityEvents():getEventCount() == 0)
        "#).unwrap();
        let events = player.borrow().player.music_intensity_events.clone();
        events.update_at(1001);
        assert_eq!(events.intensity(), 40.0);
        events.update_at(31000);
        assert_eq!(events.intensity(), 50.0);
        assert_eq!(events.count(), 0);
    }

    #[test]
    fn player_threat_tracks_live_stats_and_lua_overrides() {
        let (mut thread, player, _) = setup();
        crate::bind_audio::register(&mut thread);
        {
            let mut p = player.borrow_mut();
            p.health = 0.5;
            p.stats.music_zombies_visible = 25;
            p.stats.music_zombies_targeting_nearby_moving = 110;
        }
        run(&mut thread, r#"
            local cfg = MusicThreatConfig.getInstance()
            cfg:initStatuses({
                {id="PlayerHealth", intensity=2}, {id="ZombiesVisible", intensity=4},
                {id="ZombiesTargeting.NearbyMoving", intensity=8}
            })
            local s = player:getMusicThreatStatuses()
            assert(s == player:getMusicThreatStatuses())
            s:update()
            assert(s:getStatusCount() == 7 and s:getIntensity() == 10)
            local visible = s:findStatusById("ZombiesVisible")
            assert(visible:getIntensity() == 0.25)
            cfg:setStatusIntensityOverride("ZombiesVisible", 0.5)
            s:update()
            assert(s:getIntensity() == 11 and visible == s:findStatusById("zombiesvisible"))
            local separate = MusicThreatStatuses.new(player)
            separate:update()
            assert(separate ~= s and separate:getIntensity() == 11)
            separate:clear()
            assert(separate:getStatusCount() == 0 and s:getStatusCount() == 7)
        "#).unwrap();
        assert_eq!(player.borrow().player.music_threat_levels.intensity(), 11.0);
    }

    #[test]
    fn seeing_a_bite_records_the_world_age_once_until_full_health() {
        let (mut thread, player, _) = setup();
        crate::bind_audio::register(&mut thread);
        run(&mut thread, r#"
            cfg = MusicIntensityConfig.getInstance()
            cfg:initEvents({{id="HealthPanel_SeeBite", intensity=20, duration=1000}})
            cfg:checkHealthPanelVisible(player)
            assert(not player:hasModData())
            player:setMusicIntensityEventModData("  ", true)
            player:setMusicIntensityEventModData("missing", nil)
            assert(not player:hasModData())
            player:setMusicIntensityEventModData("Other", false)
            assert(player:getMusicIntensityEventModData("Other") == false)
        "#).unwrap();
        let sm = shared_script_manager();
        sm.builtin_tables.borrow_mut().body_parts = ["Torso_Upper", "MAX"].map(|field| {
            pz_scripts::registry::builtin::BodyPartDecl { field: field.into(), ..Default::default() }
        }).to_vec();
        sm.builtin_tables.borrow_mut().metabolics.push(("Default".into(), 1.0));
        let mut body = pz_characters::character::BodyDamage::new(&sm, true);
        body.parts[0].bitten = true;
        player.borrow_mut().body_damage = body;
        run(&mut thread, r#"
            cfg:checkHealthPanelVisible(player)
            cfg:checkHealthPanelVisible(player)
            assert(type(player:getMusicIntensityEventModData("HealthPanel_SeeBite")) == "number")
            assert(player:getMusicIntensityEvents():getEventCount() == 1)
        "#).unwrap();
        let saved = player.borrow().saved_mod_data().unwrap().unwrap();
        let reloaded = Rc::new(RefCell::new(GameCharacter::new(&shared_script_manager(), CharacterKind::Player)));
        reloaded.borrow_mut().load_mod_data(&saved).unwrap();
        thread.globals().set_str("reloaded", character_value(&reloaded));
        run(&mut thread, r#"
            assert(reloaded:getMusicIntensityEventModData("HealthPanel_SeeBite") ==
                player:getMusicIntensityEventModData("HealthPanel_SeeBite"))
            cfg:restoreToFullHealth(reloaded)
            assert(reloaded:getMusicIntensityEventModData("HealthPanel_SeeBite") == nil)
        "#).unwrap();
        player.borrow_mut().restore_to_full_health(&shared_characters().borrow()).unwrap();
        run(&mut thread, r#"
            assert(player:getMusicIntensityEventModData("HealthPanel_SeeBite") == nil)
            assert(player:getMusicIntensityEventModData("Other") == false)
        "#).unwrap();
    }

    #[test]
    fn mod_data_is_live_per_character_and_survives_save_table_import() {
        let (mut thread, player, _) = setup();
        let other = Rc::new(RefCell::new(GameCharacter::new(
            &shared_script_manager(),
            CharacterKind::Zombie,
        )));
        thread.globals().set_str("other", character_value(&other));
        thread.globals().set_str("alias", character_value(&player));
        run(
            &mut thread,
            r#"
            assert(not player:hasModData())
            held = player:getModData()
            heldNested = { fitnessMod = 2.5, [1] = true }
            held.nested = heldNested
            held.strengthUpTimer = -50000
            assert(held == player:getModData() and held == alias:getModData())
            assert(player:hasModData())
            otherHeld = other:getModData()
            assert(held ~= otherHeld and not other:hasModData())
            heldNested.fitnessMod = 3.5
        "#,
        )
        .unwrap();
        let owned = player.borrow_mut().get_mod_data();
        owned.set_str("fromRust", Value::str("live"));
        let snapshot = player.borrow().saved_mod_data().unwrap().unwrap();
        other.borrow_mut().load_mod_data(&snapshot).unwrap();
        run(
            &mut thread,
            r#"
            assert(held.fromRust == 'live')
            assert(otherHeld == other:getModData())
            assert(otherHeld.strengthUpTimer == -50000)
            assert(otherHeld.nested.fitnessMod == 3.5 and otherHeld.nested[1] == true)
            assert(otherHeld.nested ~= heldNested)
            heldNested.fitnessMod = 4.5
            assert(player:getModData().nested.fitnessMod == 4.5)
            assert(other:getModData().nested.fitnessMod == 3.5)
            replacement = { flag = true }
            player:setModData(replacement)
            assert(player:getModData() == replacement and held ~= replacement)
            replacement.flag = nil
            assert(not player:hasModData())
            player:setModData(nil)
            assert(not player:hasModData())
            assert(player:getModData() ~= replacement)
            local ok = pcall(function() player:setModData(12) end)
            assert(not ok)
            assert(heldNested.fitnessMod == 4.5)
        "#,
        )
        .unwrap();
    }

    /// A script manager with an invented item, loaded from a unique temp
    /// dir.
    /// `isRecipeKnown(name[, actuallyKnown])`: the `Recipe` of that name
    /// takes the `Recipe` form; any other name is looked up as it is.
    #[test]
    fn is_recipe_known_takes_a_recipe_name() {
        let dir = std::env::temp_dir().join(format!("pz-bind-character-recipe-{}", std::process::id()));
        let p = dir.join("media/scripts/test.txt");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "module Base { recipe Make Brick { Base.Nails, Result:Base.Nails, Time:10, } }").unwrap();
        let sm = ScriptManager::new();
        sm.load(&pz_fs::GameFs::new(dir.clone()), &[]).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        let (mut t, player, _) = setup_with(sm);
        run(&mut t, "assert(not player:isRecipeKnown('Sew Thing', true))").unwrap();
        player.borrow_mut().known_recipes.push("Sew Thing".into());
        run(&mut t, "assert(player:isRecipeKnown('Sew Thing', true))").unwrap();
        // A `Recipe` name takes the `Recipe` form, which reads
        // `seeNotLearntRecipe` even when `actuallyKnown` (the test has no
        // sandbox options).
        let err = run(&mut t, "player:isRecipeKnown('Make Brick', true)").unwrap_err();
        assert!(err.contains("SandboxOptions used before init"), "{err}");
    }

    fn item_scripts() -> ScriptManager {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pz-bind-character-inv-{}-{n}", std::process::id()));
        let p = dir.join("media/scripts/test.txt");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, "module Base { item TestBrick { DisplayName = Test Brick, ItemType = base:normal, Weight = 2.5, } }").unwrap();
        let sm = ScriptManager::new();
        sm.enable_texture_capture();
        sm.registries
            .get("item_type")
            .unwrap()
            .borrow_mut()
            .register_id("base:normal", true)
            .unwrap();
        sm.statics
            .items
            .borrow_mut()
            .constants
            .insert("item_type", "NORMAL", "base:normal");
        sm.load(&pz_fs::GameFs::new(dir.clone()), &[]).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        sm
    }

    /// `Item.isFavouriteRecipeInput(player)` / `isUsedInRecipes(player)`:
    /// a recipe resolved at post-world-dictionary init lists its input item,
    /// and the player's `recipeFavourite:<name>` mod data decides.
    #[test]
    fn favourite_recipe_input_reads_the_player_favourites() {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("pz-bind-character-fav-{}-{n}", std::process::id()));
        let p = dir.join("media/scripts/test.txt");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(
            &p,
            "module Base { item Plank { DisplayName = Plank, ItemType = base:normal, } \
             item Box { DisplayName = Box, ItemType = base:normal, } \
             craftRecipe MakeBox { inputs { item 1 [Base.Plank], } outputs { item 1 Base.Box, } } }",
        )
        .unwrap();
        let sm = ScriptManager::new();
        sm.registries.get("item_type").unwrap().borrow_mut().register_id("base:normal", true).unwrap();
        sm.statics.items.borrow_mut().constants.insert("item_type", "NORMAL", "base:normal");
        sm.load(&pz_fs::GameFs::new(dir.clone()), &[]).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        sm.post_world_dictionary_init();
        let plank = sm
            .get_script(pz_scripts::ScriptType::Item, "Base.Plank")
            .expect("Base.Plank");
        let (mut t, _player, _) = setup_with(sm);
        crate::bind_scripts::register(&mut t, crate::bind_registry::shared_script_manager());
        t.globals().set_str("plank", crate::bind_scripts::script_value(Some(&plank)));
        run(
            &mut t,
            r#"
            assert(plank:getUsedInRecipes():size() == 1)
            assert(plank:isUsedInRecipes(player))
            assert(not plank:isFavouriteRecipeInput(player))
            player:getModData()["recipeFavourite:MakeBox"] = true
            assert(plank:isFavouriteRecipeInput(player))
            player:getModData()["recipeFavourite:MakeBox"] = false
            assert(not plank:isFavouriteRecipeInput(player))
            local ok, err = pcall(function() return plank:isFavouriteRecipeInput(nil) end)
            assert(not ok)
            "#,
        )
        .unwrap();
    }

    #[test]
    fn set_female_sets_the_descriptor_gender() {
        let (mut t, player, _log) = setup();
        let desc = player.borrow().descriptor.clone().unwrap();
        t.globals().set_str("desc", survivor_desc_value(&desc));
        run(
            &mut t,
            r#"
            s = IsoSurvivor.new(desc, nil, 0, 0, 0)
            s:setFemale(false)
            assert(not s:isFemale() and not desc:isFemale())
            s:setFemale(true)
            assert(s:isFemale() and desc:isFemale())
            "#,
        )
        .unwrap();
    }

    #[test]
    fn survivor_inventory_is_shared_with_lua() {
        let (mut t, player, log) = setup_with(item_scripts());
        let mut env = crate::bind_items::GameItemEnv::new(None);
        env.rand = Some(pz_core::random::Rand::new(7));
        crate::bind_items::install_item_env(Rc::new(env));
        crate::bind_items::register(&mut t);
        crate::bind_item_container::register(&mut t);
        // `getInventoryWeight` (the item scripts are all it reads).
        crate::bind_body::register(&mut t, shared_script_manager(), Rc::default());
        let desc = player.borrow().descriptor.clone().unwrap();
        t.globals().set_str("desc", survivor_desc_value(&desc));
        run(
            &mut t,
            r#"
            s = IsoSurvivor.new(desc, nil, 0, 0, 0)
            local inv = s:getInventory()
            assert(inv == s:getInventory() and inv:getParent() == s and inv:getCharacter() == s)
            assert(inv:isExplored())
            brick = inv:AddItem("Base.TestBrick")
            assert(brick ~= nil and brick:getContainer() == inv and inv:getItems():size() == 1)
            assert(inv:getCapacityWeight() == 2.5 and s:getInventoryWeight() == 2.5)
            s:setPrimaryHandItem(brick)
            assert(s:getPrimaryHandItem() == brick and s:isPrimaryHandItem(brick))
            assert(s:getSecondaryHandItem() == nil)
            heldWeight = s:getInventoryWeight()
            "#,
        )
        .unwrap();
        // The Rust side sees the same container and item.
        let Value::Object(o) = t.globals().get_str("s") else {
            panic!("no survivor")
        };
        let chr = o
            .as_any()
            .downcast_ref::<CharacterObject>()
            .unwrap()
            .0
            .clone();
        let (id, weight) = {
            let c = chr.borrow();
            let i = c.items.primary_hand_item().expect("held brick");
            let ctx = current_sim_context();
            let i = i.borrow();
            (i.id, c.inventory_weight(&shared_script_manager(), &*ctx))
        };
        assert_eq!(chr.borrow().items.inventory_items().len(), 1);
        // Held: `getEquippedWeight`, the same from Lua and Rust.
        let mult = current_sim_context()
            .zomboid_globals()
            .equipped_or_worn_encumbrance_multiplier as f32;
        assert_eq!(weight, 2.5 * mult);
        assert!(t
            .globals()
            .get_str("heldWeight")
            .raw_equals(&float_value(weight)));
        // Removing the item from Lua takes it out of the hand (`removeFromHands`).
        run(&mut t, "s:getInventory():Remove(brick) assert(s:getPrimaryHandItem() == nil and brick:getContainer() == nil)")
            .unwrap();
        assert!(
            chr.borrow().items.item(id).is_none() && chr.borrow().items.primary_hand_item.is_none()
        );
        assert!(log.borrow().iter().any(|l| l.starts_with("OnEquipPrimary")));
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|l| l.starts_with("OnEquipPrimary"))
                .count(),
            2
        );
    }

    /// A script manager with invented clothing (`t:` body locations and
    /// tags), loaded from a unique temp dir.
    pub(crate) fn clothing_scripts() -> ScriptManager {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("pz-bind-character-worn-{}-{n}", std::process::id()));
        let p = dir.join("media/scripts/test.txt");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let item = |name: &str, loc: &str, extra: &str| {
            format!("item {name} {{ DisplayCategory = Clothing, ItemType = t:clothing, Weight = 1, BodyLocation = {loc}, {extra} }}")
        };
        let src = format!(
            "module Base {{ {} {} {} {} }}",
            item("TestCap", "t:hat", "Tags = t:noragdoll,"),
            item("TestTee", "t:tee", ""),
            item("TestCoat", "t:coat", ""),
            item("TestBoots", "t:boots", ""),
        );
        std::fs::write(&p, src).unwrap();
        let sm = ScriptManager::new();
        sm.enable_texture_capture();
        for (reg, id, field) in [
            ("item_type", "t:clothing", "CLOTHING"),
            ("item_body_location", "t:hat", "HAT"),
            ("item_body_location", "t:tee", "TSHIRT"),
            ("item_body_location", "t:coat", "JACKET"),
            ("item_body_location", "t:boots", "SHOES"),
            ("item_body_location", "t:ring", "RIGHT_RING_FINGER"),
            ("item_tag", "t:noragdoll", "NO_RAGDOLL"),
        ] {
            sm.registries
                .get(reg)
                .unwrap()
                .borrow_mut()
                .register_id(id, true)
                .unwrap();
            sm.statics
                .items
                .borrow_mut()
                .constants
                .insert(reg, field, id);
        }
        sm.load(&pz_fs::GameFs::new(dir.clone()), &[]).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        sm
    }

    #[test]
    fn worn_items_from_lua() {
        let (mut t, player, _log) = setup_with(clothing_scripts());
        let mut env = crate::bind_items::GameItemEnv::new(None);
        env.rand = Some(pz_core::random::Rand::new(7));
        crate::bind_items::install_item_env(Rc::new(env));
        crate::bind_items::register(&mut t);
        crate::bind_item_container::register(&mut t);
        crate::bind_item_visual::register(&mut t);
        let desc = player.borrow().descriptor.clone().unwrap();
        t.globals().set_str("desc", survivor_desc_value(&desc));
        run(
            &mut t,
            r#"
            local L = ItemBodyLocation
            local g = BodyLocations.getGroup("Human")
            local ls = {L.HAT, L.TSHIRT, L.JACKET, L.SHOES}
            for i = 1, #ls do g:getOrCreateLocation(ls[i]) end
            g:setExclusive(L.TSHIRT, L.JACKET)
            s = IsoSurvivor.new(desc, nil, 0, 0, 0)
            local inv = s:getInventory()
            w = s:getWornItems()
            assert(w ~= nil and w == s:getWornItems() and w:size() == 0 and w:isEmpty())
            assert(w:getBodyLocationGroup() == g and s:getBodyLocationGroup() == g)
            cap = inv:AddItem("Base.TestCap")
            tee = inv:AddItem("Base.TestTee")
            coat = inv:AddItem("Base.TestCoat")
            boots = inv:AddItem("Base.TestBoots")
            assert(cap:getBodyLocation() == L.HAT)

            -- ISWearClothing: setWornItem(item:getBodyLocation(), item), in group order.
            s:setWornItem(tee:getBodyLocation(), tee)
            s:setWornItem(cap:getBodyLocation(), cap)
            assert(w:size() == 2 and w:get(0):getItem() == cap and w:get(1):getItem() == tee)
            assert(w:get(0):getLocation() == L.HAT and w:getItemByIndex(1) == tee)
            assert(s:getWornItem(L.HAT) == cap and s:getClothingItem_Head() == cap and s:getClothingItem_Torso() == tee)
            assert(w:getItem(L.TSHIRT) == tee and w:contains(cap) and w:getLocation(tee) == L.TSHIRT)
            assert(s:getClothingItem_Feet() == nil and s:getClothingItem_Back() == nil)
            assert(s:isEquippedClothing(cap) and s:isEquipped(cap))
            assert(not s:isEquippedClothing(coat) and not s:isEquipped(coat) and not s:isEquippedClothing(nil))
            -- ISUnequipAction / getItemFromType(type, chr, notEquipped, ...) skip worn items.
            assert(inv:getItemFromType("Base.TestCap", s, true, false, false) == nil)
            assert(inv:getItemFromType("Base.TestCap", s, false, false, false) == cap)

            -- An exclusive location drops the other item.
            s:setWornItem(L.JACKET, coat)
            assert(w:size() == 2 and not w:contains(tee) and s:getWornItem(L.TSHIRT) == nil)
            s:setClothingItem_Feet(boots)
            assert(s:getClothingItem_Feet() == boots and w:get(2):getItem() == boots)
            -- The same item again changes nothing; a location outside the group throws.
            s:setWornItem(L.JACKET, coat)
            assert(w:size() == 3)
            assert(not pcall(function() s:setWornItem(L.RIGHT_RING_FINGER, tee) end))

            s:removeWornItem(cap)
            assert(s:getClothingItem_Head() == nil and not s:isEquippedClothing(cap) and w:size() == 2)
            s:removeWornItem(cap)
            s:removeWornItem(cap, false)
            assert(w:size() == 2)

            -- isEquipped: worn or in a hand.
            s:setPrimaryHandItem(cap)
            assert(s:isEquipped(cap) and not s:isEquippedClothing(cap))

            -- The WornItems object writes through to the character.
            w:remove(coat)
            assert(not s:isEquippedClothing(coat) and s:getWornItem(L.JACKET) == nil)
            w:setItem(L.HAT, cap)
            assert(s:getClothingItem_Head() == cap)
            "#,
        )
        .unwrap();
        let Value::Object(o) = t.globals().get_str("s") else {
            panic!("no survivor")
        };
        let chr = o
            .as_any()
            .downcast_ref::<CharacterObject>()
            .unwrap()
            .0
            .clone();
        let cap = chr
            .borrow()
            .items
            .inventory_items()
            .iter()
            .find(|i| i.borrow().get_type() == "TestCap")
            .unwrap()
            .borrow()
            .id;
        assert!(chr.borrow().items.is_worn(cap));
        // `onWornItemsChanged` reads the worn tags (the raw `WornItems.setItem` does not run it).
        run(
            &mut t,
            "s:clearWornItems() assert(w:size() == 0) s:setWornItem(ItemBodyLocation.HAT, cap)",
        )
        .unwrap();
        assert!(!chr.borrow().worn_clothing_can_ragdoll);
        // A worn item taken out of the inventory reads back as nil.
        run(&mut t, "s:getInventory():Remove(cap) assert(w:size() == 1 and w:get(0):getItem() == nil and s:getClothingItem_Head() == nil)")
            .unwrap();
        run(&mut t, "s:clearWornItems() assert(w:isEmpty())").unwrap();
        assert!(chr.borrow().worn_clothing_can_ragdoll);
        // Without worn items (a character made without `initWornItems`).
        run(
            &mut t,
            "assert(player:getWornItems() == nil and player:getBodyLocationGroup() == nil)",
        )
        .unwrap();
        assert!(run(&mut t, "player:getWornItem(ItemBodyLocation.HAT)").is_err());
        assert!(run(&mut t, "player:isEquippedClothing(nil)").is_err());
        run(&mut t, "player:clearWornItems()").unwrap();
    }

    /// A floor that records the ids put down and where.
    #[derive(Default)]
    struct RecFloor(Vec<((i32, i32, i32), i32)>);

    impl FloorWorld for RecFloor {
        fn solid_floor_ref_at(
            &self,
            x: i32,
            y: i32,
            z: i32,
        ) -> pz_inventory::floor_drop::HostResult<Option<pz_inventory::floor_drop::FloorSquare>>
        {
            self.solid_floor_at(x, y, z)
                .map(|sq| sq.map(pz_inventory::floor_drop::FloorSquare::data_projection))
        }
        fn apparent_z_on(
            &self,
            sq: &pz_inventory::floor_drop::FloorSquare,
            x: f32,
            y: f32,
        ) -> pz_inventory::floor_drop::HostResult<f32> {
            assert!(
                sq.owner_slot().is_none(),
                "explicit coordinate-only test profile"
            );
            self.apparent_z(sq.position(), x, y)
        }
        fn add_world_inventory_item_on(
            &mut self,
            sq: &pz_inventory::floor_drop::FloorSquare,
            item: &pz_inventory::shared::ItemRef,
            x: f32,
            y: f32,
            h: f32,
        ) -> pz_inventory::floor_drop::HostResult<()> {
            assert!(
                sq.owner_slot().is_none(),
                "explicit coordinate-only test profile"
            );
            self.add_world_inventory_item(sq.position(), item, x, y, h)
        }

        fn solid_floor_at(&self, x: i32, y: i32, z: i32) -> HostResult<Option<(i32, i32, i32)>> {
            Ok(Some((x, y, z)))
        }
        fn apparent_z(&self, sq: (i32, i32, i32), _dx: f32, _dy: f32) -> HostResult<f32> {
            Ok(sq.2 as f32)
        }
        fn rand_float(&mut self, min: f32, _max: f32) -> HostResult<f32> {
            Ok(min)
        }
        fn add_world_inventory_item(
            &mut self,
            sq: (i32, i32, i32),
            item: &pz_inventory::shared::ItemRef,
            _x: f32,
            _y: f32,
            _h: f32,
        ) -> HostResult<()> {
            self.0.push((sq, item.borrow().id));
            Ok(())
        }
    }

    #[test]
    fn drop_host_failure_preserves_typed_error_and_only_completed_prefix_events() {
        struct FailingFloor { calls: Rc<std::cell::Cell<usize>>, fail_at: usize }
        impl FloorWorld for FailingFloor {
            fn solid_floor_ref_at(
                &self,
                x: i32,
                y: i32,
                z: i32,
            ) -> pz_inventory::floor_drop::HostResult<Option<pz_inventory::floor_drop::FloorSquare>>
            {
                self.solid_floor_at(x, y, z)
                    .map(|sq| sq.map(pz_inventory::floor_drop::FloorSquare::data_projection))
            }
            fn apparent_z_on(
                &self,
                sq: &pz_inventory::floor_drop::FloorSquare,
                x: f32,
                y: f32,
            ) -> pz_inventory::floor_drop::HostResult<f32> {
                assert!(
                    sq.owner_slot().is_none(),
                    "explicit coordinate-only test profile"
                );
                self.apparent_z(sq.position(), x, y)
            }
            fn add_world_inventory_item_on(
                &mut self,
                sq: &pz_inventory::floor_drop::FloorSquare,
                item: &pz_inventory::shared::ItemRef,
                x: f32,
                y: f32,
                h: f32,
            ) -> pz_inventory::floor_drop::HostResult<()> {
                assert!(
                    sq.owner_slot().is_none(),
                    "explicit coordinate-only test profile"
                );
                self.add_world_inventory_item(sq.position(), item, x, y, h)
            }

            fn solid_floor_at(
                &self,
                x: i32,
                y: i32,
                z: i32,
            ) -> HostResult<Option<(i32, i32, i32)>> {
                Ok(Some((x, y, z)))
            }
            fn apparent_z(&self, sq: (i32, i32, i32), _: f32, _: f32) -> HostResult<f32> {
                Ok(sq.2 as f32)
            }
            fn rand_float(&mut self, min: f32, _: f32) -> HostResult<f32> {
                Ok(min)
            }
            fn add_world_inventory_item(
                &mut self,
                _: (i32, i32, i32),
                _: &pz_inventory::shared::ItemRef,
                _: f32,
                _: f32,
                _: f32,
            ) -> HostResult<()> {
                self.calls.set(self.calls.get() + 1);
                if self.calls.get() == self.fail_at {
                    return Err(RuntimeHostError::Unsupported {
                        operation: "fixture floor placement phase",
                        kind: None,
                    });
                }
                Ok(())
            }
        }
        struct Restore(Option<FloorWorldRef>);
        impl Drop for Restore { fn drop(&mut self) { drop(install_floor_world(self.0.take())); } }
        for fail_at in [1,2] {
            let (mut t, player, log) = setup_with(clothing_scripts());
            let _restore = Restore(floor_world());
            crate::bind_items::install_item_env(Rc::new(crate::bind_items::GameItemEnv::new(None)));
            crate::bind_items::register(&mut t);
            crate::bind_item_container::register(&mut t);
            crate::bind_item_visual::register(&mut t);
            player.borrow_mut().path.current_square=Some((4,6,0));
            run(&mut t, "local inv=player:getInventory(); first=inv:AddItem('Base.TestBoots'); second=inv:AddItem('Base.TestBoots'); player:setPrimaryHandItem(first); player:setSecondaryHandItem(second)").unwrap();
            let calls=Rc::new(std::cell::Cell::new(0));
            drop(install_floor_world(Some(Rc::new(RefCell::new(FailingFloor {calls:calls.clone(),fail_at})))));
            log.borrow_mut().clear();
            let error=run(&mut t,"player:dropHandItems(); error('false success after failed placement')").unwrap_err();
            assert!(error.contains("fixture floor placement phase") && error.contains("pz.host.Unsupported"));
            assert!(!error.contains("false success"));
            assert_eq!(calls.get(),fail_at);
            let events=log.borrow();
            assert_eq!(events.iter().filter(|e|e.starts_with("OnContainerUpdate ")).count(),fail_at-1);
            assert_eq!(events.iter().filter(|e|e.starts_with("onItemFall ")).count(),fail_at-1);
            assert!(player.borrow().items.primary_hand_item.is_none());
            if fail_at==1 { assert!(player.borrow().items.secondary_hand_item.is_some()); }
        }
    }

    #[test]
    fn held_drop_world_is_typed_borrow_and_does_not_run_later_drop_work() {
        let (mut t, player, log)=setup_with(clothing_scripts());
        crate::bind_items::install_item_env(Rc::new(crate::bind_items::GameItemEnv::new(None)));
        crate::bind_items::register(&mut t);
        crate::bind_item_container::register(&mut t);
        crate::bind_item_visual::register(&mut t);
        player.borrow_mut().path.current_square=Some((4,6,0));
        run(&mut t,"local inv=player:getInventory(); first=inv:AddItem('Base.TestBoots'); player:setPrimaryHandItem(first)").unwrap();
        log.borrow_mut().clear();
        let old=floor_world();
        let floor=Rc::new(RefCell::new(RecFloor::default()));
        drop(install_floor_world(Some(floor.clone())));
        let guard=floor.borrow_mut();
        let error=run(&mut t,"player:dropHandItems(); error('false success')").unwrap_err();
        assert!(error.contains("pz.host.Borrowed") && !error.contains("false success"));
        assert!(guard.0.is_empty());
        assert!(log.borrow().is_empty());
        assert!(player.borrow().items.primary_hand_item.is_some());
        drop(guard);
        drop(install_floor_world(old));
    }

    /// `setWornItem`'s `forceDropTooHeavy` and `dropHandItems` from Lua
    /// drop into the installed floor world.
    #[test]
    fn worn_swap_and_hand_items_drop_to_the_installed_floor() {
        let (mut t, player, log) = setup_with(clothing_scripts());
        let mut env = crate::bind_items::GameItemEnv::new(None);
        env.rand = Some(pz_core::random::Rand::new(7));
        crate::bind_items::install_item_env(Rc::new(env));
        crate::bind_items::register(&mut t);
        crate::bind_item_container::register(&mut t);
        crate::bind_item_visual::register(&mut t);
        let group = pz_characters::BodyLocationGroup::new("Human").unwrap();
        {
            let mut p = player.borrow_mut();
            p.init_worn_items(&shared_script_manager(), Rc::new(RefCell::new(group)));
            p.path.current_square = Some((4, 6, 0));
            p.items.inventory.borrow_mut().capacity = 1;
        }
        // These still-default names have no effective item weight, so the
        // native capacity check does not need a floor service yet.
        drop(install_floor_world(None));
        run(
            &mut t,
            r#"
            local L = ItemBodyLocation
            player:getBodyLocationGroup():getOrCreateLocation(L.JACKET)
            local inv = player:getInventory()
            coat = inv:AddItem("Base.TestCoat")
            tee = inv:AddItem("Base.TestTee")
            player:setWornItem(L.JACKET, coat)
            player:setWornItem(L.JACKET, tee)
            assert(coat:getContainer() == inv)
            player:setWornItem(L.JACKET, coat)
            "#,
        )
        .unwrap();
        // A name of their own, so the items weigh their script weight (an
        // item named by its full type weighs 0, as in the original).
        for i in player.borrow().items.inventory_items() {
            i.borrow_mut().name = "Invented".into();
        }
        let floor = Rc::new(RefCell::new(RecFloor::default()));
        drop(install_floor_world(Some(floor.clone())));
        // The swap leaves the coat unequipped (1; the worn tee weighs 0 with
        // this context's multiplier): no room for another 1 in a capacity
        // of 1, so it drops; with forceDropTooHeavy false it stays.
        run(
            &mut t,
            r#"
            local L = ItemBodyLocation
            local inv = player:getInventory()
            player:setWornItem(L.JACKET, tee, false)
            assert(coat:getContainer() == inv)
            player:setWornItem(L.JACKET, coat, false)
            player:setWornItem(L.JACKET, tee)
            assert(coat:getContainer() == nil and player:getWornItem(L.JACKET) == tee)
            boots = inv:AddItem("Base.TestBoots")
            player:setPrimaryHandItem(boots)
            player:dropHandItems()
            assert(player:getPrimaryHandItem() == nil and boots:getContainer() == nil)
            "#,
        )
        .unwrap();
        drop(install_floor_world(None));
        let ids: Vec<i32> = floor.borrow().0.iter().map(|d| d.1).collect();
        let (coat, boots) = {
            let id = |n: &str| match t.globals().get_str(n) {
                Value::Object(o) => o
                    .as_any()
                    .downcast_ref::<crate::bind_items::LuaInventoryItem>()
                    .map(|i| i.item.borrow().id),
                _ => None,
            };
            (id("coat"), id("boots"))
        };
        assert_eq!(ids.into_iter().map(Some).collect::<Vec<_>>(), [coat, boots]);
        assert!(floor.borrow().0.iter().all(|d| d.0 == (4, 6, 0)));
        let log = log.borrow();
        assert!(log.iter().any(|l| l.starts_with("OnContainerUpdate")));
        assert!(log.iter().any(|l| l.starts_with("onItemFall")));
    }

    /// Item-side `isEquipped()`/`isWorn()`/`isInPlayerInventory()` reach
    /// the character through its inventory's parent
    /// ([`CharacterItemOwner`]).
    #[test]
    fn item_equipped_and_worn_through_character_from_lua() {
        let (mut t, player, _log) = setup_with(clothing_scripts());
        let mut env = crate::bind_items::GameItemEnv::new(None);
        env.rand = Some(pz_core::random::Rand::new(7));
        crate::bind_items::install_item_env(Rc::new(env));
        crate::bind_items::register(&mut t);
        crate::bind_item_container::register(&mut t);
        crate::bind_item_visual::register(&mut t);
        let desc = player.borrow().descriptor.clone().unwrap();
        t.globals().set_str("desc", survivor_desc_value(&desc));
        run(
            &mut t,
            r#"
            local L = ItemBodyLocation
            local g = BodyLocations.getGroup("Human")
            local ls = {L.HAT, L.TSHIRT, L.JACKET, L.SHOES}
            for i = 1, #ls do g:getOrCreateLocation(ls[i]) end
            s = IsoSurvivor.new(desc, nil, 0, 0, 0)
            local inv = s:getInventory()
            local tee = inv:AddItem("Base.TestTee")
            local coat = inv:AddItem("Base.TestCoat")
            local boots = inv:AddItem("Base.TestBoots")
            assert(not tee:isWorn() and not tee:isEquipped())

            s:setWornItem(tee:getBodyLocation(), tee)
            assert(tee:isWorn() and tee:isEquipped())
            assert(not coat:isWorn() and not coat:isEquipped())
            -- Held, not worn.
            s:setPrimaryHandItem(boots)
            assert(boots:isEquipped() and not boots:isWorn())
            -- A survivor is not an IsoPlayer.
            assert(not tee:isInPlayerInventory())
            -- The same answers while the item changes through its object.
            tee:setCondition(tee:getCondition())
            assert(tee:isWorn())

            -- Taken out of the inventory: no container, no character.
            inv:Remove(tee)
            assert(tee:getContainer() == nil and not tee:isWorn() and not tee:isEquipped())
            inv:Remove(boots)
            assert(not boots:isEquipped())
            -- Unworn while still in the inventory.
            s:setWornItem(coat:getBodyLocation(), coat)
            assert(coat:isWorn())
            s:removeWornItem(coat)
            assert(coat:getContainer() == inv and not coat:isWorn() and not coat:isEquipped())

            -- A player's held item is in a player inventory.
            local pinv = player:getInventory()
            local cap = pinv:AddItem("Base.TestCap")
            assert(cap:isInPlayerInventory() and not cap:isEquipped())
            player:setPrimaryHandItem(cap)
            assert(cap:isEquipped() and not cap:isWorn())
            pinv:Remove(cap)
            assert(not cap:isInPlayerInventory() and not cap:isEquipped())
            "#,
        )
        .unwrap();
    }

    #[test]
    fn firearm_and_ragdoll_members_from_lua() {
        let (mut t, _chr, _) = setup();
        crate::bind_states::register(&mut t, &Rc::new(ScriptManager::new()));
        run(
            &mut t,
            r#"
            player:setAimingDelay(12.5)
            assert(player:getAimingDelay() == 12.5)
            player:setRecoilDelay(3)
            assert(player:getRecoilDelay() == 3)
            player:setBeenMovingFor(90)
            assert(player:getBeenMovingFor() == 70)
            player:setUsePhysicHitReaction(true)
            assert(player:usePhysicHitReaction() and player:getVariableBoolean("usePhysicHitReaction"))
            player:setRagdollFall(true)
            assert(player:isRagdollFall())
            assert(not player:isRagdoll() and not player:isUpright() and not player:isOnBack())
            assert(not player:canRagdoll())
            "#,
        )
        .unwrap();
    }

    #[test]
    fn player_num_and_vehicle_from_lua() {
        let (mut t, chr, _) = setup();
        chr.borrow_mut().player.player_index = 2;
        run(
            &mut t,
            r#"
            assert(player:getPlayerNum() == 2 and player:getIndex() == 2)
            assert(player:getVehicle() == nil)
            assert(player:getJoypadBind() == -1)
            "#,
        )
        .unwrap();
        // A vehicle id the manager does not know reads as no vehicle.
        chr.borrow_mut().path.vehicle = Some(i16::MAX);
        run(&mut t, "assert(player:getVehicle() == nil)").unwrap();
        chr.borrow_mut().player.input.joypad_bind = 3;
        run(&mut t, "assert(player:getJoypadBind() == 3)").unwrap();
    }

    /// `ISCharacterScreen.render` shows `getZombieKills()`.
    #[test]
    fn zombie_kills_from_lua() {
        let (mut t, chr, _) = setup();
        run(&mut t, "assert(player:getZombieKills() == 0)").unwrap();
        chr.borrow_mut().zombie_kills = 7;
        run(&mut t, "assert(player:getZombieKills() == 7 and player:getZombieKills() .. '' == '7')").unwrap();
    }

    #[test]
    fn movables_cheat_reads_the_player_cheats() {
        struct Restore(Rc<dyn SimContext>);
        impl Drop for Restore {
            fn drop(&mut self) {
                install_sim_context(self.0.clone());
            }
        }
        struct Debug;
        impl SimContext for Debug {
            fn is_debug(&self) -> bool {
                true
            }
        }
        let _restore = Restore(current_sim_context());
        let (mut t, chr, _) = setup();
        run(&mut t, "assert(player:isMovablesCheat() == false)").unwrap();
        install_sim_context(Rc::new(Debug));
        chr.borrow_mut().cheats.set(&Debug, "MOVABLES", true);
        run(&mut t, "assert(player:isMovablesCheat() == true)").unwrap();
        // `PlayerCheats.isSet` also needs debug, client or server.
        install_sim_context(_restore.0.clone());
        run(&mut t, "assert(player:isMovablesCheat() == false)").unwrap();
    }

    /// `isCheatSet(CheatType)`: `PlayerCheats.isSet`, which also needs
    /// debug, client or server.
    #[test]
    fn is_cheat_set_reads_the_player_cheats() {
        struct Debug;
        impl SimContext for Debug {
            fn is_debug(&self) -> bool {
                true
            }
        }
        struct Restore(Rc<dyn SimContext>);
        impl Drop for Restore {
            fn drop(&mut self) {
                install_sim_context(self.0.clone());
            }
        }
        let _restore = Restore(current_sim_context());
        let (mut t, chr, _) = setup();
        let types = ["GOD_MODE", "INVISIBLE"].map(|n| crate::bind_cheat_type::CheatType { name: n.into(), tooltip: n.into(), capability: None, set_on_grant: false });
        crate::bind_cheat_type::register(&mut t, &types);
        install_sim_context(Rc::new(Debug));
        chr.borrow_mut().cheats.set(&Debug, "INVISIBLE", true);
        run(
            &mut t,
            "assert(player:isCheatSet(CheatType.INVISIBLE) and not player:isCheatSet(CheatType.GOD_MODE))
             assert(not player:isCheatSet(nil))
             assert(not pcall(function() return player:isCheatSet('INVISIBLE') end))",
        )
        .unwrap();
        install_sim_context(Rc::new(DefaultSimContext));
        run(&mut t, "assert(not player:isCheatSet(CheatType.INVISIBLE))").unwrap();
    }

    #[test]
    fn character_coordinates_and_local_player_membership_from_lua() {
        struct Restore {
            context: Rc<dyn SimContext>,
            slot: Option<LuaGameCharacterRef>,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                install_sim_context(self.context.clone());
                crate::bind_players::set_player(0, self.slot.clone());
            }
        }
        struct Server;
        impl SimContext for Server {
            fn is_server(&self) -> bool {
                true
            }
        }
        let _restore = Restore {
            context: current_sim_context(),
            slot: crate::bind_players::player(0),
        };
        let (mut t, chr, _) = setup();
        {
            let mut c = chr.borrow_mut();
            (c.vars.x, c.vars.y, c.vars.z) = (12.5, -7.75, 3.125);
        }
        run(
            &mut t,
            "assert(player:getX() == 12.5 and player:getY() == -7.75 and player:getZ() == 3.125)",
        )
        .unwrap();
        {
            let mut c = chr.borrow_mut();
            (c.vars.x, c.vars.y, c.vars.z) = (-22.25, 14.0, -1.0);
        }
        run(
            &mut t,
            "assert(player:getX() == -22.25 and player:getY() == 14 and player:getZ() == -1)",
        )
        .unwrap();

        install_sim_context(Rc::new(DefaultSimContext));
        crate::bind_players::set_player(0, Some(chr.clone()));
        run(&mut t, "assert(player:isLocalPlayer())").unwrap();
        crate::bind_players::set_player(0, None);
        run(&mut t, "assert(not player:isLocalPlayer())").unwrap();
        crate::bind_players::set_player(0, Some(chr));
        install_sim_context(Rc::new(Server));
        run(&mut t, "assert(not player:isLocalPlayer())").unwrap();
    }

    #[test]
    fn character_world_handles_follow_loaded_cell() {
        let (mut t, chr, _) = setup();
        crate::bind_world::register(&mut t);
        crate::bind_world::set_cell(None);
        run(
            &mut t,
            "assert(player:getCurrentSquare() == nil and player:getCell() == nil)",
        )
        .unwrap();

        let mut cell = pz_world::IsoCell::default();
        let mut chunk = pz_world::IsoChunk::new(0, 0);
        chunk.set_square(
            1,
            2,
            0,
            Some((pz_world::IsoGridSquare::new(1, 2, 0)).into()),
        );
        cell.chunks.insert((0, 0), chunk);
        crate::bind_world::set_cell(Some(cell));
        chr.borrow_mut().path.current_square = Some((1, 2, 0));
        run(
            &mut t,
            r#"
            local cell = IsoWorld.instance:getCell()
            local square = cell:getGridSquare(1, 2, 0)
            assert(player:getCell() == cell)
            assert(player:getCurrentSquare() == square and player:getSquare() == square)
            "#,
        )
        .unwrap();
        // A coordinate outside the loaded cell does not create a square.
        chr.borrow_mut().path.current_square = Some((100, 100, 0));
        run(&mut t, "assert(player:getCurrentSquare() == nil)").unwrap();
        crate::bind_world::set_cell(None);
        run(&mut t, "assert(player:getCell() == nil)").unwrap();
    }

    #[test]
    fn states_and_variables_from_lua() {
        let (mut t, chr, _) = setup();
        crate::bind_states::register(&mut t, &Rc::new(ScriptManager::new()));
        run(
            &mut t,
            r#"
            assert(player:getCurrentState() == nil)
            player:changeState(IdleState.instance())
            assert(player:getCurrentState() == IdleState.instance() and player:isCurrentState(IdleState.instance()))
            assert(player:getCurrentStateName() == "IdleState")
            player:setDefaultState()
            assert(player:getCurrentState() == GenericDefaultState.instance())
            assert(player:getPreviousStateName() == "IdleState")
            player:setVariable("hitreaction", "Bite")
            assert(player:getHitReaction() == "Bite" and player:getVariableBoolean("hashitreaction"))
            player:setVariable("Speed", 2.5)
            assert(player:getVariableFloat("speed", 0) == 2.5 and player:getVariableString("Speed") == "2.5")
            player:setVariable("Flag", true)
            assert(player:getVariableBoolean("flag") and player:isVariable("Flag", "TRUE"))
            player:clearVariable("Flag")
            assert(not player:getVariableBoolean("Flag") and player:getVariableBoolean("Nope", true))
            player:setIsAiming(true)
            assert(player:isAiming() and player:getVariableBoolean("aim"))
            player:setDoShove(true)
            assert(player:isDoShove() and player:getVariableBoolean("bDoShove"))
            player:reportEvent("EventX")
            player:Kill(nil)
            assert(player:getVariableBoolean("bdead"))
            "#,
        )
        .unwrap();
        assert!(chr
            .borrow()
            .state
            .action_context
            .has_event_occurred("eventx", None));
    }

    #[test]
    fn xp_and_perks_from_lua() {
        let (mut t, chr, log) = setup();
        run(
            &mut t,
            r#"
            local xp = player:getXp()
            assert(xp == player:getXp() and player:getStats() == player:getStats())
            xp:setPerkBoost(Perks.Knit, 2)
            assert(xp:getPerkBoost(Perks.Knit) == 2 and player:getDescriptor():getXPBoostMap():size() == 1)
            xp:AddXP(Perks.Knit, 20)
            assert(math.abs(xp:getXP(Perks.Knit) - 26.6) < 1e-4, tostring(xp:getXP(Perks.Knit)))
            assert(player:getPerkLevel(Perks.Knit) == 1 and player:getPerkInfo(Perks.Knit):getLevel() == 1)
            assert(player:getPerkList():size() == 1 and player:getPerkInfo(Perks.Strength) == nil)
            xp:AddXP(Perks.Knit, 10, true)
            assert(math.abs(xp:getXP(Perks.Knit) - 36.6) < 1e-4)
            xp:addXpMultiplier(Perks.Strength, 3, 1, 10)
            assert(xp:getMultiplier(Perks.Strength) == 3 and xp:getMultiplierMap():containsKey(Perks.Strength))
            player:LevelPerk(Perks.Sprinting)
            player:LoseLevel(Perks.Sprinting)
            assert(player:getPerkLevel(Perks.Sprinting) == 0)
            assert(player:getXpForLevel(1) == 25 and player:getLevelUpLevels(9) == 10)
            assert(not pcall(function() player:LevelPerk(Perks.MAX) end))
            player:setPerkLevelDebug(Perks.Fitness, 7)
            assert(player:getPerkLevel(Perks.Fitness) == 7)
            "#,
        )
        .unwrap();
        let log = log.borrow();
        assert_eq!(log[0], "LevelPerk Knit 1.0 true");
        assert!(log[1].starts_with("AddXP Knit 26.6"), "{}", log[1]);
        assert!(log.contains(&"LevelPerk Sprinting 0.0 false".to_string()));
        assert_eq!(chr.borrow().perk_list.len(), 3);
    }

    #[test]
    fn add_xp_global_needs_a_square_of_the_cell() {
        let (mut t, chr, log) = setup();
        let none = "addXp(player, Perks.Knit, 20) assert(player:getXp():getXP(Perks.Knit) == 0)";
        // No current square.
        run(&mut t, none).unwrap();
        // A current square that the cell does not have.
        chr.borrow_mut().path.current_square = Some((1, 1, 0));
        run(&mut t, none).unwrap();
        assert!(log.borrow().iter().all(|l| !l.starts_with("AddXP")));

        let mut chunk = pz_world::IsoChunk::new(0, 0);
        chunk.set_square(1, 1, 0, Some(pz_world::IsoGridSquare::new(1, 1, 0).into()));
        let mut cell = pz_world::IsoCell::default();
        cell.chunks.insert((0, 0), chunk);
        let old = crate::bind_world::with_world(|w| w.cell.replace(cell));
        let added = run(
            &mut t,
            "addXp(player, Perks.Knit, 20) assert(player:getXp():getXP(Perks.Knit) > 0)",
        );
        crate::bind_world::with_world(|w| w.cell = old);
        added.unwrap();
        assert!(log.borrow().iter().any(|l| l.starts_with("AddXP Knit")));
    }

    #[test]
    fn stats_and_moodles_from_lua() {
        let (mut t, chr, _) = setup();
        run(
            &mut t,
            r#"
            local s = player:getStats()
            assert(CharacterStat.PANIC:getId() == "panic" and CharacterStat.getById("panic") == CharacterStat.PANIC)
            assert(s:set(CharacterStat.PANIC, 150) and s:get(CharacterStat.PANIC) == 100)
            assert(s:isAtMaximum(CharacterStat.PANIC) and not s:isAtMinimum(CharacterStat.PANIC))
            s:remove(CharacterStat.PANIC, 85)
            assert(s:get(CharacterStat.PANIC) == 15)
            local free = Stats.new()
            assert(free:get(CharacterStat.PANIC) == 0 and free:add(CharacterStat.STRESS, 2) and free:getNicotineStress() == 1)
            local m = player:getMoodles()
            m:Update()
            assert(m:getMoodleLevel(MoodleType.PANIC) == 2, tostring(m:getMoodleLevel(MoodleType.PANIC)))
            assert(m:UI_RefreshNeeded(), "refresh")
            assert(not m:UI_RefreshNeeded(), "refreshed")
            assert(m:getMoodleDisplayString(MoodleType.PANIC) == "Moodles_t:Scared_lvl2")
            assert(m:getGoodBadNeutral(MoodleType.FOOD_EATEN) == Moodles.GoodMoodleType)
            assert(MoodleType.PANIC:getTranslationName() == "t:Scared")
            assert(Moodle.MoodleLevel.MaxMoodleLevel:ordinal() == 4)
            local r = CharacterStat.register("custom", 0, 5, 2)
            assert(s:get(r) == 2 and tostring(r) == "CharacterStat{id='custom', min=0.0, max=5.0, default=2.0}")
            "#,
        )
        .unwrap();
        assert_eq!(
            chr.borrow().moodles.all().iter().map(|m| m.level()).max(),
            Some(2)
        );
    }
}
