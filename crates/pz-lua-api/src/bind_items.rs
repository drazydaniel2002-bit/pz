//! `zombie.inventory.InventoryItem` and its subclasses exposed to Lua, over
//! [`pz_inventory`] items, with the original class names, superclass
//! chains (`InventoryItem < GameEntity`, `Radio < Moveable`,
//! `AlarmClockClothing < Clothing`) and the methods `pz-inventory`
//! supports. `WeaponType` is exposed as an enum.
//!
//! An item is shared as an [`ItemRef`]; [`item_value`] gives one Lua
//! object per item while that object lives, so Lua `==` is Java identity.
//! Methods that read the holder or the game state (weights, `isEquipped`,
//! wetness, `getVisual`, `Use`) go through the installed [`ItemLuaEnv`]
//! ([`install_item_env`]); without one they see the item's own container
//! and its parent ([`crate::bind_item_container::container_owner`]), the
//! shared scripts, no `ClothingItem` assets and zero globals
//! ([`GameItemEnv`]). `instanceItem` ([`create_item`]) creates
//! items through it; see [`crate::bind_item_visual`].
//!
//! Not exposed yet: methods returning or taking objects that have no Lua
//! binding here (`getScriptItem`, `getWorldItem`,
//! `getTags`; `getContainer` and `InventoryContainer.getInventory` are in
//! [`crate::bind_item_container`]), the registry-object
//! returns (`getBloodClothingType` a list of names, `hasTag` takes ids or
//! objects whose `tostring` is the id). `getVisual`, `getClothingItem`
//! and `canBeEquipped` live in [`crate::bind_item_visual`].

mod context_menu;
pub(crate) mod deeds;
mod from_script;
mod native_item_code_on_create;
mod on_create_callbacks;
#[cfg(test)]
mod on_create_tests;
pub(crate) mod on_create_data;
mod reading;
mod recipe_code_on_test;
pub(crate) mod row_read_flags;
mod texture_fields;

use crate::bind_java_util::JavaList;
use crate::expose::{
    bool_arg, enum_value, expose_class, expose_enum, int_arg, num_arg, str_arg, with_this,
};
use pz_inventory::api::Offline;
use pz_inventory::gameplay::{ConditionOutcome, ItemError, UseOutcome};
use pz_inventory::item::ItemKind;
use pz_inventory::visual::VisualRng;
use pz_inventory::{InventoryItem, ItemAssets, ItemClass, ItemContext, ItemEnv, ItemOwner};
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

pub const GAME_ENTITY_CLASS: &str = "zombie.entity.GameEntity";
pub const INVENTORY_ITEM_CLASS: &str = "zombie.inventory.InventoryItem";
pub const WEAPON_TYPE_CLASS: &str = "zombie.inventory.types.WeaponType";
const WEAPON_TYPES: [&str; 10] = [
    "UNARMED",
    "TWO_HANDED",
    "ONE_HANDED",
    "HEAVY",
    "KNIFE",
    "SPEAR",
    "HANDGUN",
    "FIREARM",
    "THROWING",
    "CHAINSAW",
];

/// A shared item (the original's object identity).
pub type ItemRef = Rc<RefCell<InventoryItem>>;

/// What an item's side effects did, for the installed environment.
pub enum ItemOutcome {
    Use(Box<UseOutcome>),
    Condition(ConditionOutcome),
}

/// The holder and game state the item methods read from Lua; installed by
/// the character simulation.
pub trait ItemLuaEnv {
    fn context(&self) -> &dyn ItemContext;
    /// The item's holder (its container's parent).
    fn owner(&self, item: &ItemRef) -> Rc<dyn ItemOwner>;
    /// Called after `Use`, `setCondition` and wetness updates with what
    /// the container or character must do (add or remove items, play
    /// sounds, call `OnBreak`).
    fn outcome(&self, _item: &ItemRef, _o: ItemOutcome) {}
    /// `Rand.Next(bound)` (`RandStandard`), for item creation.
    fn rand_next(&self, bound: i32) -> i32 {
        pz_core::random::next(bound)
    }
    /// `Rand.Next(min, max)` for floats.
    fn rand_float(&self, min: f32, max: f32) -> f32 {
        pz_core::random::next_float(min, max)
    }
    /// `OutfitRNG` and `ClothingDecals` for item visuals.
    fn visual_rng(&self) -> &dyn VisualRng {
        &OutfitVisualRng
    }
    /// The entity registries (attributes, fluids) items' ECS components
    /// resolve against: new items get their factory components
    /// (`GameEntityFactory.CreateInventoryItemEntity`) only with one.
    fn entity(&self) -> Option<&dyn pz_entity::EntityContext> {
        None
    }
    /// A moveable world sprite's properties (`IsoSpriteManager.namedMap`)
    /// for `Moveable.ReadFromWorldSprite` at creation; `None` without the
    /// sprite tables.
    fn world_sprite(&self, _name: &str) -> Option<pz_inventory::env::WorldSpriteInfo> {
        None
    }
}

/// The item environment outside a game (the main menu and character
/// creation): no holder, game state at its defaults, scripts from the
/// shared `ScriptManager` and the `ClothingItem` assets it was given.
pub struct GameItemEnv {
    pub assets: Option<ItemAssets>,
    /// A generator for `Rand` instead of `RandStandard` (tests, oracles).
    pub rand: Option<pz_core::random::Rand>,
    /// The entity registries ([`ItemLuaEnv::entity`]).
    pub entity: Option<Rc<pz_entity::BasicContext>>,
    /// `ZomboidGlobals.equippedOrWornEncumbranceMultiplier` once
    /// `ZomboidGlobals.Load` read it (the offline default otherwise).
    pub encumbrance_multiplier: Option<f64>,
}

impl GameItemEnv {
    pub fn new(assets: Option<ItemAssets>) -> Self {
        GameItemEnv {
            assets,
            rand: None,
            entity: None,
            encumbrance_multiplier: None,
        }
    }
}

/// The entity registries of the game (`AttributeType`s from the jar,
/// `Fluid`s from the jar and the loaded scripts), as the item factory
/// needs them for `FluidContainer` and other item components.
pub fn item_entity_context(
    jar: &std::path::Path,
    sm: &pz_scripts::ScriptManager,
) -> Result<pz_entity::BasicContext, String> {
    let jar = &pz_classfile::Jar::open(jar).map_err(|e| format!("{}: {e:?}", jar.display()))?;
    Ok(pz_entity::BasicContext {
        attributes: pz_entity::AttributeTypes::from_jar(jar)
            .map_err(|e| format!("attribute types: {e:?}"))?,
        fluids: Some(
            pz_entity::FluidRegistry::from_scripts(jar, sm)
                .map_err(|e| format!("fluids: {e:?}"))?,
        ),
        ..Default::default()
    })
}

impl ItemContext for GameItemEnv {
    fn world_age_hours(&self) -> f64 {
        Offline.world_age_hours()
    }
    fn multiplier(&self) -> f32 {
        Offline.multiplier()
    }
    fn rain_intensity(&self) -> f32 {
        Offline.rain_intensity()
    }
    fn is_raining(&self) -> bool {
        Offline.is_raining()
    }
    fn equipped_or_worn_encumbrance_multiplier(&self) -> f64 {
        self.encumbrance_multiplier
            .or_else(crate::bind_character_sim::loaded_encumbrance_multiplier)
            .unwrap_or_else(|| Offline.equipped_or_worn_encumbrance_multiplier())
    }
    fn basic_mask_defense(&self) -> f32 {
        Offline.basic_mask_defense()
    }
    fn improvised_gas_mask_defense(&self) -> f32 {
        Offline.improvised_gas_mask_defense()
    }
    fn standard_gas_mask_defense(&self) -> f32 {
        Offline.standard_gas_mask_defense()
    }
    fn script(&self, name: &str) -> Option<Rc<pz_inventory::ItemTemplate>> {
        let sm = crate::bind_registry::shared_script_manager();
        let s = sm
            .find_item(name, true)?
            .downcast::<pz_scripts::objects::items::Item>()?;
        pz_inventory::ItemTemplate::from_script_ref(&sm, &s)
    }
    fn create_item(&self, full_type: &str) -> Option<InventoryItem> {
        create_item_with(self, self.entity.as_deref().map(|e| e as _), full_type, 1.0)
    }
    fn fluid_amount(&self, item: &InventoryItem) -> Option<f32> {
        match &self.entity {
            Some(e) => pz_inventory::gameplay::fluid_container_amount(item, e.as_ref(), 0),
            None => pz_inventory::gameplay::fluid_container_amount(
                item,
                &pz_entity::BasicContext::default(),
                0,
            ),
        }
    }
    fn assets(&self) -> Option<&ItemAssets> {
        self.assets.as_ref()
    }
}

impl ItemLuaEnv for GameItemEnv {
    fn context(&self) -> &dyn ItemContext {
        self
    }
    /// The item's holder through its container
    /// ([`crate::bind_item_container::container_owner`]).
    fn owner(&self, item: &ItemRef) -> Rc<dyn ItemOwner> {
        crate::bind_item_container::container_owner(item)
    }
    fn world_sprite(&self, name: &str) -> Option<pz_inventory::env::WorldSpriteInfo> {
        let sprites = crate::bind_sprites::manager().ok()?;
        let sprites = sprites.try_borrow().ok()?;
        pz_world::save::items::moveable_sprite(&sprites, name)
    }
    fn rand_next(&self, bound: i32) -> i32 {
        match &self.rand {
            Some(r) => r.next(bound),
            None => pz_core::random::next(bound),
        }
    }
    fn rand_float(&self, min: f32, max: f32) -> f32 {
        match &self.rand {
            Some(r) => r.next_float(min, max),
            None => pz_core::random::next_float(min, max),
        }
    }
    fn entity(&self) -> Option<&dyn pz_entity::EntityContext> {
        self.entity.as_deref().map(|e| e as _)
    }
}

/// `OutfitRNG` (the shared per-thread generator) and
/// `ClothingDecals.instance` from the shared population.
pub struct OutfitVisualRng;

impl VisualRng for OutfitVisualRng {
    fn next(&self, bound: i32) -> i32 {
        pz_core::random::outfit_rng::next(bound)
    }
    fn random_color(&self) -> [f32; 3] {
        // `randomImmutableColor()`: `SandboxOptions.noBlackClothes`
        // (default true; the menu has no game sandbox).
        pz_core::random::outfit_rng::random_immutable_color(true)
    }
    fn random_decal(&self, group: &str) -> Option<String> {
        let pop = crate::bind_appearance::shared_population();
        let pop = pop.borrow();
        pop.clothing_decals.as_ref()?.get_random_decal(group)
    }
    fn set_seed(&self, seed: i64) {
        pz_core::random::outfit_rng::set_seed(seed);
    }
    fn get_seed(&self) -> i64 {
        pz_core::random::outfit_rng::get_seed()
    }
}

/// What `InventoryItemFactory.CreateItem` reads, from an item environment.
struct CreateEnv<'a> {
    lua: Option<&'a dyn ItemLuaEnv>,
    ctx: &'a dyn ItemContext,
    sm: &'a pz_scripts::ScriptManager,
    /// `EntityCodec` over the environment's entity registries.
    codec: Option<pz_inventory::component::EntityCodec<'a>>,
}

impl ItemEnv for CreateEnv<'_> {
    fn components(&self) -> &dyn pz_inventory::component::ComponentCodec {
        match &self.codec {
            Some(c) => c,
            None => &pz_inventory::component::OpaqueComponents,
        }
    }
    fn world_age_hours(&self) -> f64 {
        self.ctx.world_age_hours()
    }
    fn rand_next(&self, bound: i32) -> i32 {
        match self.lua {
            Some(l) => l.rand_next(bound),
            None => pz_core::random::next(bound),
        }
    }
    fn rand_float(&self, min: f32, max: f32) -> f32 {
        match self.lua {
            Some(l) => l.rand_float(min, max),
            None => pz_core::random::next_float(min, max),
        }
    }
    fn assets(&self) -> Option<&ItemAssets> {
        self.ctx.assets()
    }
    fn visual_rng(&self) -> &dyn VisualRng {
        match self.lua {
            Some(l) => l.visual_rng(),
            None => &OutfitVisualRng,
        }
    }
    fn world_sprite(&self, name: &str) -> Option<pz_inventory::env::WorldSpriteInfo> {
        self.lua?.world_sprite(name)
    }
    fn get_text(&self, key: &str) -> String {
        crate::bind_text::translate(key)
    }
    fn map_definitions(&self) -> Vec<String> {
        crate::worldmap::map_definitions::definitions()
    }
    fn script_actual_weight(&self, name: &str) -> Option<f32> {
        let s = self
            .sm
            .find_item(name, true)?
            .downcast::<pz_scripts::objects::items::Item>()?;
        let w = s.borrow().actual_weight;
        Some(w)
    }
}

/// The installed item factory environment, including the entity component
/// codec, for serializing items that have just been created by a script.
pub(crate) fn with_factory_env<R>(f: impl FnOnce(&dyn ItemEnv, &pz_scripts::ScriptManager) -> R) -> R {
    let lua = item_env();
    let sm = crate::bind_registry::shared_script_manager();
    let factory = CreateEnv {
        lua: Some(lua.as_ref()),
        ctx: lua.context(),
        sm: &sm,
        codec: lua.entity().map(|ctx| pz_inventory::component::EntityCodec { ctx }),
    };
    f(&factory, &sm)
}

/// The script item's `getDisplayName()` (translated at load, the full
/// name when it has none).
pub fn script_display_name(full_type: &str) -> Option<String> {
    let sm = crate::bind_registry::shared_script_manager();
    let s = sm
        .find_item(full_type, true)?
        .downcast::<pz_scripts::objects::items::Item>()?;
    let s = s.borrow();
    Some(
        translated_name(&s.module_dot_type)
            .or_else(|| s.display_name.clone().filter(|n| !n.is_empty()))
            .unwrap_or_else(|| s.module_dot_type.clone()),
    )
}

/// The script item's `vehicleType` (`getMechanicType()`), 0 without one.
pub fn script_vehicle_type(full_type: &str) -> i32 {
    let sm = crate::bind_registry::shared_script_manager();
    sm.find_item(full_type, true)
        .and_then(|s| s.downcast::<pz_scripts::objects::items::Item>())
        .map_or(0, |s| s.borrow().vehicle_type)
}

/// `Translator.getItemNameFromFullType` when the translator is loaded.
fn translated_name(full_type: &str) -> Option<String> {
    crate::bind_text::with_translator_mut(|t| t.get_item_name_from_full_type(full_type, |_| None))
        .filter(|n| n != full_type)
}

fn create_item_with(
    ctx: &dyn ItemContext,
    entity: Option<&dyn pz_entity::EntityContext>,
    item_type: &str,
    use_delta: f32,
) -> Option<InventoryItem> {
    let sm = crate::bind_registry::shared_script_manager();
    let env = CreateEnv {
        lua: None,
        ctx,
        sm: &sm,
        codec: entity.map(|ctx| pz_inventory::component::EntityCodec { ctx }),
    };
    pz_inventory::factory::create_item_by_type(
        &env,
        &sm,
        item_type,
        use_delta,
        true,
        &translated_name,
    )
}

/// `InventoryItemFactory.CreateItem(itemType, useDelta)` through the
/// installed environment (its `Rand`, `OutfitRNG` and assets) and the
/// shared `ScriptManager`: `None` for an unknown type.
pub fn try_create_item_host(
    item_type: &str,
    use_delta: f32,
) -> pz_entity::runtime_load::HostResult<Option<ItemRef>> {
    with_factory_env(|env, scripts| {
        pz_inventory::factory::create_item_by_type_ref(env, scripts, item_type, use_delta, true, &translated_name)
    })
    .map_err(|failure| failure.into_error_and_retire())
}

/// Native Lua adapter preserves typed host failures after factory guards end.
pub fn try_create_item(item_type: &str, use_delta: f32) -> LuaResult<Option<ItemRef>> {
    try_create_item_host(item_type, use_delta).map_err(crate::bind_world_object::host_error)
}

/// Legacy synchronous adapter. Production Lua uses [`try_create_item`] so
/// unsupported lifecycle/borrow failures cannot become a false missing item.
pub fn create_item(item_type: &str, use_delta: f32) -> Option<ItemRef> {
    try_create_item(item_type, use_delta)
        .expect("create_item failed; production callers must use try_create_item")
}

/// `IsoLivingCharacter`'s constructor makes the `BareHands` every shove,
/// stomp and punch hits with: without them the blow was dropped after
/// finding its target.
pub fn give_bare_hands(chr: &crate::bind_character_sim::LuaGameCharacterRef) {
    if chr.try_borrow().map_or(true, |c| c.bare_hands.is_some()) {
        return;
    }
    let hands = try_create_item("Base.BareHands", 1.0).ok().flatten().map(|i| i.borrow().clone());
    if let Ok(mut c) = chr.try_borrow_mut() {
        c.bare_hands = hands;
    }
}

/// The `BareHands` weapon of an unarmed character, one for the session.
pub fn bare_hands_value(chr: &crate::bind_character_sim::LuaGameCharacterRef) -> Value {
    thread_local! {
        static BARE: RefCell<Option<ItemRef>> = const { RefCell::new(None) };
    }
    let own = chr.try_borrow().ok().and_then(|c| c.bare_hands.clone());
    let item = BARE.with(|b| b.borrow().clone()).or_else(|| {
        let item = match own {
            Some(item) => Some(Rc::new(RefCell::new(item))),
            None => try_create_item("Base.BareHands", 1.0).ok().flatten(),
        };
        BARE.with(|b| *b.borrow_mut() = item.clone());
        item
    });
    item.map(|i| item_value(&i)).unwrap_or_default()
}

/// `initialiseItem` on a game/loading-thread factory result. Set the flag
/// before the protected LuaCreate call, including on callback failure.
/// The caller must not hold world, sprite, container or item guards.
pub fn initialise_item(thread: &mut Thread, item: &ItemRef) {
    let (full_type, script) = {
        let mut item = item.borrow_mut();
        if item.is_initialised {
            return;
        }
        item.is_initialised = true;
        (item.get_full_type(), item.template.script.clone())
    };
    let name = script.and_then(|s| s.0.borrow().lua_create.clone());
    if let Some(name) = name {
        let function = crate::bind_item_container::function_object(thread, &name);
        if !function.is_nil() {
            if let Err((error, trace)) = thread.pcall(&function, &[item_value(item)]) {
                eprintln!("InventoryItem.initialiseItem {full_type}: {}\n{trace}", pz_kahlua::exec::java_value_of(&error));
            }
        }
    }
}

/// `InventoryItem.setKeyId`, including `Key`'s own field and -1 RNG.
pub(crate) fn set_key_id(item: &ItemRef, key_id: i32) {
    let e = env();
    let sm = crate::bind_registry::shared_script_manager();
    let ce = CreateEnv {
        lua: Some(e.as_ref()),
        ctx: e.context(),
        sm: &sm,
        codec: None,
    };
    item.borrow_mut().set_key_id(key_id, &ce);
}

/// Installs a [`GameItemEnv`] with the `ClothingItem` assets
/// (`ItemAssets::load(game_dir)`), so items made from Lua have visuals.
pub fn install_item_assets(assets: ItemAssets) {
    install_item_env(Rc::new(GameItemEnv::new(Some(assets))));
}

/// Installs a [`GameItemEnv`] with the `ClothingItem` assets and the entity
/// registries ([`item_entity_context`]), so items made from Lua have
/// visuals and their factory components (`FluidContainer`, ...).
pub fn install_item_runtime(assets: Option<ItemAssets>, entity: Option<pz_entity::BasicContext>) {
    let mut env = GameItemEnv::new(assets);
    env.entity = entity.map(Rc::new);
    install_item_env(Rc::new(env));
}

thread_local! {
    static ENV: RefCell<Rc<dyn ItemLuaEnv>> = RefCell::new(Rc::new(GameItemEnv::new(None)));
    static OBJECTS: RefCell<HashMap<usize, Weak<LuaInventoryItem>>> = RefCell::new(HashMap::new());
}

/// Installs the environment the item methods use.
pub fn install_item_env(env: Rc<dyn ItemLuaEnv>) {
    ENV.with(|e| *e.borrow_mut() = env);
}

fn env() -> Rc<dyn ItemLuaEnv> {
    ENV.with(|e| e.borrow().clone())
}

/// The installed environment (for bindings outside this module that use
/// items, such as `BodyDamage:JustTookPill`).
pub fn item_env() -> Rc<dyn ItemLuaEnv> {
    env()
}

/// The Java class of an item.
pub fn class_of(item: &InventoryItem) -> &'static str {
    match item.template.class {
        ItemClass::Normal => "zombie.inventory.types.ComboItem",
        ItemClass::Key => "zombie.inventory.types.Key",
        ItemClass::WeaponPart => "zombie.inventory.types.WeaponPart",
        ItemClass::Container => "zombie.inventory.types.InventoryContainer",
        ItemClass::Food => "zombie.inventory.types.Food",
        ItemClass::Literature => "zombie.inventory.types.Literature",
        ItemClass::AlarmClock => "zombie.inventory.types.AlarmClock",
        ItemClass::AlarmClockClothing => "zombie.inventory.types.AlarmClockClothing",
        ItemClass::Weapon => "zombie.inventory.types.HandWeapon",
        ItemClass::Clothing => "zombie.inventory.types.Clothing",
        ItemClass::Drainable => "zombie.inventory.types.DrainableComboItem",
        ItemClass::Radio => "zombie.inventory.types.Radio",
        ItemClass::Moveable => "zombie.inventory.types.Moveable",
        ItemClass::Map => "zombie.inventory.types.MapItem",
        ItemClass::Animal => "zombie.inventory.types.AnimalInventoryItem",
    }
}

/// An item's Lua object.
pub struct LuaInventoryItem {
    pub item: ItemRef,
    class: &'static str,
}

impl LuaObject for LuaInventoryItem {
    fn class_name(&self) -> &str {
        self.class
    }
    fn to_lua_string(&self) -> String {
        // `getFullType() + ":" + super.toString()`.
        let i = self.item.borrow();
        format!(
            "{}:{}@{:x}",
            i.get_full_type(),
            self.class,
            Rc::as_ptr(&self.item) as usize
        )
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn super_classes(&self) -> &[&'static str] {
        const ITEM: &[&str] = &[INVENTORY_ITEM_CLASS, GAME_ENTITY_CLASS];
        const RADIO: &[&str] = &[
            "zombie.inventory.types.Moveable",
            INVENTORY_ITEM_CLASS,
            GAME_ENTITY_CLASS,
        ];
        const ALARM: &[&str] = &[
            "zombie.inventory.types.Clothing",
            INVENTORY_ITEM_CLASS,
            GAME_ENTITY_CLASS,
        ];
        match self.class {
            "zombie.inventory.types.Radio" => RADIO,
            "zombie.inventory.types.AlarmClockClothing" => ALARM,
            _ => ITEM,
        }
    }
}

fn item_userdata(item: &ItemRef) -> LuaResult<Rc<LuaInventoryItem>> {
    let key = Rc::as_ptr(item) as *const () as usize;
    let cached = OBJECTS.with(|m| m.borrow().get(&key).and_then(Weak::upgrade));
    let object = match cached {
        Some(object) if Rc::ptr_eq(&object.item, item) => object,
        _ => {
            let body = item.try_borrow().map_err(|_| LuaError::runtime("InventoryItem is in use"))?;
            let class = class_of(&body);
            drop(body);
            let object = Rc::new(LuaInventoryItem {
                item: Rc::clone(item),
                class,
            });
            OBJECTS.with(|m| {
                let mut m = m.borrow_mut();
                // Sweeping when the table is full keeps the cost per item
                // constant, however many are alive.
                if m.len() == m.capacity() {
                    m.retain(|_, w| w.strong_count() > 0);
                }
                m.insert(key, Rc::downgrade(&object));
            });
            object
        }
    };
    Ok(object)
}

/// Fallible native userdata conversion. A cold class lookup under an item
/// guard is a visible host error; an existing cached identity needs no body
/// lookup. Hard metadata conflicts are never turned into a fake null owner.
pub fn try_item_value(item: &ItemRef) -> LuaResult<Value> {
    let object = item_userdata(item)?;
    crate::component_gc::register_item_userdata(&object)
        .map_err(|error| LuaError::runtime(error.to_string()))?;
    Ok(Value::Object(object))
}

/// The Lua object of `item` (the same object while it is alive).
pub fn item_value(item: &ItemRef) -> Value {
    let object = item_userdata(item).expect("item_value requires an unborrowed item or an existing userdata; native getters use try_item_value");
    // Typed registration precedes dyn erasure, including canonical cache hits.
    // This legacy infallible adapter retains conservative ownership on a
    // registry conflict; component_gc records explicit faults and weak retries.
    let _ = crate::component_gc::register_item_userdata(&object);
    Value::Object(object)
}

/// `Key.setHighlightDoors(playerNum, item)`. The original un-highlights
/// the doors it highlighted for `playerNum` and forgets its key; then, for
/// a key that is not a padlock key, it highlights the doors within 20
/// tiles of the player that the key opens. The port draws no object
/// highlights, so there is nothing to un-highlight, and highlighting a
/// key's doors is unsupported.
fn set_highlight_doors(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let player = int_arg(c, 0);
    let item = match c.arg(1) {
        Value::Nil => None,
        _ => Some(item_arg(c, 1)?),
    };
    // `highlightDoor` has one slot per local player.
    if !(0..4).contains(&player) {
        return Err(LuaError::Runtime {
            message: format!("Index {player} out of bounds for length 4"),
            class: "java.lang.ArrayIndexOutOfBoundsException",
        });
    }
    let opens_doors = item.is_some_and(|i| {
        let i = i.borrow();
        let digital = i.template.script.as_ref().is_some_and(|s| s.0.borrow().digital_padlock);
        matches!(i.kind, ItemKind::Key { .. }) && !i.template.padlock && !digital
    });
    if opens_doors {
        return Err(crate::bind_world_object::unsupported(
            "Key.setHighlightDoors: highlighting the doors a key opens (IsoObject.setHighlighted)",
        ));
    }
    Ok(0)
}

/// The item behind a Lua `InventoryItem` object.
pub fn item_arg_value(v: &Value) -> Option<ItemRef> {
    match v {
        Value::Object(o) => o
            .as_any()
            .downcast_ref::<LuaInventoryItem>()
            .map(|l| l.item.clone()),
        _ => None,
    }
}

/// The item behind argument `i`.
pub fn item_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<ItemRef> {
    match c.arg(i) {
        Value::Object(o) => match o.as_any().downcast_ref::<LuaInventoryItem>() {
            Some(l) => Ok(l.item.clone()),
            None => Err(LuaError::runtime(format!(
                "Expected an InventoryItem but got {}",
                o.class_name()
            ))),
        },
        other => Err(LuaError::runtime(format!(
            "Expected an InventoryItem but got {}",
            pz_kahlua::stdlib::java_class_name(&other)
        ))),
    }
}

/// The actual canonical `InventoryItem.getTexture()` reference.
pub fn item_texture(item: &ItemRef) -> LuaResult<Option<pz_render::TextureRef>> {
    pz_inventory::item_texture::get_texture_ref(item).map_err(crate::bind_world_object::host_error)
}

fn moddata_read<T>(
    item: &ItemRef,
    read: impl FnOnce(&InventoryItem) -> pz_inventory::moddata::ModDataResult<T>,
) -> LuaResult<T> {
    let result = {
        let body = item.try_borrow().map_err(|_| {
            pz_inventory::moddata::ModDataError::Borrowed("item ModData body").to_lua_error()
        })?;
        read(&body)
    };
    result.map_err(|error| error.to_lua_error())
}

fn moddata_write<T>(
    item: &ItemRef,
    write: impl FnOnce(&mut InventoryItem) -> pz_inventory::moddata::ModDataResult<T>,
) -> LuaResult<T> {
    let result = {
        let mut body = item.try_borrow_mut().map_err(|_| {
            pz_inventory::moddata::ModDataError::Borrowed("item ModData body").to_lua_error()
        })?;
        write(&mut body)
    };
    pz_inventory::shared::observe_item(item);
    result.map_err(|error| error.to_lua_error())
}

/// Clothing's filter/tank queries call getModData only after their tag
/// gates. Adopt outside the body guard before those actual queries.
pub(crate) fn ensure_clothing_mod_data(item: &ItemRef) -> LuaResult<()> {
    pz_inventory::moddata::prepare_clothing_mod_data_ref(item).map_err(|error| error.to_lua_error())
}

fn prepare_mod_data_when(
    item: &ItemRef,
    reads: impl FnOnce(&InventoryItem) -> bool,
) -> LuaResult<()> {
    if moddata_read(item, |body| Ok(reads(body)))? {
        pz_inventory::moddata::get_mod_data_ref(item).map_err(|error| error.to_lua_error())?;
    } else {
        pz_inventory::moddata::prepare_existing_mod_data_ref(item).map_err(|error| error.to_lua_error())?;
    }
    Ok(())
}

fn this(c: &NativeCall<'_>) -> LuaResult<ItemRef> {
    item_arg(c, 0)
}

fn java_error(e: ItemError) -> LuaError {
    match e {
        ItemError::ModData(error) => error.to_lua_error(),
        ItemError::NullPointer(what) => LuaError::Runtime {
            message: format!("{what} is null"),
            class: "java.lang.NullPointerException",
        },
    }
}

fn opt_str(s: Option<&str>) -> Value {
    s.map(Value::from).unwrap_or_default()
}

fn f(v: f32) -> Value {
    Value::Num(v as f64)
}

/// An id from a string or an object whose `toString` is the id.
fn id_arg(c: &NativeCall<'_>, i: usize) -> Option<String> {
    match c.arg(i) {
        Value::Object(o) => Some(o.to_lua_string()),
        _ => str_arg(c, i).map(|s| s.to_string()),
    }
}

/// An `ItemTag` argument (or its id).
pub(crate) fn tag_id_arg(c: &NativeCall<'_>, i: usize) -> Option<String> {
    id_arg(c, i)
}

/// A `BloodBodyPartType` (enum object) or its index.
fn part_arg(c: &NativeCall<'_>, i: usize) -> usize {
    if let Value::Object(o) = c.arg(i) {
        if let Some(e) = o.as_any().downcast_ref::<crate::expose::JavaEnum>() {
            return e.ordinal.max(0) as usize;
        }
    }
    int_arg(c, i).max(0) as usize
}

/// Read-only method: `get!(b, "name", |item| value)`.
macro_rules! get {
    ($b:expr, $name:literal, |$i:ident| $body:expr) => {
        $b.method($name, |c| {
            let r = this(c)?;
            let $i = r.borrow();
            let v: Value = $body;
            drop($i);
            Ok(c.push(v))
        });
    };
}

/// Method with the call and the item mutably: `with!(b, "name", |item, c| value)`.
macro_rules! with {
    ($b:expr, $name:literal, |$i:ident, $c:ident| $body:expr) => {
        $b.method($name, |$c| {
            let r = this($c)?;
            let v: LuaResult<Value> = {
                #[allow(unused_mut)]
                let mut $i = r.borrow_mut();
                $body
            };
            let v = v?;
            if matches!(v, Value::Nil) {
                Ok(0)
            } else {
                Ok($c.push(v))
            }
        });
    };
}

/// Method with the environment: `envd!(b, "name", |ref, env, ctx, owner, c| value)`.
macro_rules! envd {
    ($b:expr, $name:literal, |$r:ident, $e:ident, $ctx:ident, $o:ident, $c:ident| $body:expr) => {
        $b.method($name, |$c| {
            let $r = this($c)?;
            let $e = env();
            let $ctx = $e.context();
            let $o = $e.owner(&$r);
            let v: LuaResult<Value> = $body;
            let v = v?;
            if matches!(v, Value::Nil) {
                Ok(0)
            } else {
                Ok($c.push(v))
            }
        });
    };
}

fn register_inventory_item(thread: &mut Thread) {
    let entity = expose_class(thread, GAME_ENTITY_CLASS, None);
    entity.method("getFluidContainer", |c| {
        let component = crate::bind_world_object::fluid_component(&c.arg(0))?;
        let value = match component {
            Some(component) => crate::bind_fluid_container::fluid_value(&component)?,
            None => Value::Nil,
        };
        Ok(c.push(value))
    });
    crate::bind_world_object::register_classes(thread);
    crate::bind_climb::register(thread);
    let b = expose_class(thread, INVENTORY_ITEM_CLASS, Some(GAME_ENTITY_CLASS));
    b.method("getWorldItem", |c| {
        let item = crate::bind_world_object::item_argument(&c.arg(0))?;
        if c.nargs() != 1 {
            return Err(LuaError::runtime(format!(
                "expected 0 arguments, got {}",
                c.nargs().saturating_sub(1)
            )));
        }
        Ok(c.push(crate::bind_world_object::get_world_item(&item)?))
    });
    b.method("setWorldItem", |c| {
        let item = crate::bind_world_object::item_argument(&c.arg(0))?;
        if c.nargs() != 2 {
            return Err(LuaError::runtime(format!(
                "expected 1 argument, got {}",
                c.nargs().saturating_sub(1)
            )));
        }
        crate::bind_world_object::set_world_item(&item, &c.arg(1))?;
        Ok(0)
    });
    b.method("getModData", |c| {
        let item = this(c)?;
        let table = pz_inventory::moddata::get_mod_data_ref(&item)
            .map_err(|error| error.to_lua_error())?;
        Ok(c.push(Value::Table(table)))
    });
    b.method("isUnwanted", |c| {
        let item = this(c)?;
        let unwanted = crate::item_tooltip::chr::unwanted_by(c.thread, &item, &c.arg(1))?;
        Ok(c.push(unwanted))
    });
    b.method("hasModData", |c| {
        let item = this(c)?;
        let value = pz_inventory::moddata::has_mod_data_ref(&item)
            .map_err(|error| error.to_lua_error())?;
        Ok(c.push(Value::Bool(value)))
    });
    for name in ["copyModData", "CopyModData"] {
        b.method(name, |c| {
            let item = this(c)?;
            let table = match c.arg(1) {
                Value::Nil => None,
                Value::Table(table) => Some(table),
                value => {
                    return Err(crate::bind_java_util::class_cast(
                        &value,
                        "se.krka.kahlua.vm.KahluaTable",
                    ))
                }
            };
            pz_inventory::moddata::copy_mod_data_ref(&item, table.as_ref())
                .map_err(|error| error.to_lua_error())?;
            Ok(0)
        });
    }
    b.method("updateAge", |c| {
        let item = this(c)?;
        let argument = match c.nargs() {
            1 => None,
            2 => match c.arg(1) {
                Value::Bool(value) => Some(value),
                _ => return Err(LuaError::runtime("updateAge(boolean): expected boolean")),
            },
            _ => return Err(LuaError::runtime("updateAge: invalid argument count")),
        };
        crate::bind_item_age::update_age(c.thread, &item, argument)?;
        Ok(0)
    });
    get!(b, "getType", |i| Value::from(i.get_type()));
    // `getWorldStaticItem()` / `getWorldStaticModel()`: a `worldStaticModel`
    // mod data string, the indexed model, or the script's.
    for name in ["getWorldStaticItem", "getWorldStaticModel"] {
        b.method(name, |c| {
            let item = this(c)?;
            let model = item
                .borrow()
                .try_get_world_static_model()
                .map_err(|error| error.to_lua_error())?;
            Ok(c.push(opt_str(model.as_deref())))
        });
    }
    // `getAmmoType()`: the script's `ammoType`, which `InstanceItem` sets.
    // `setAmmoType` is not bound, so the template's value is the item's.
    get!(b, "getAmmoType", |i| crate::bind_registry::key_value(
        crate::bind_registry::AMMO_TYPE_CLASS,
        i.template.ammo_type.as_ref()
    ));
    get!(b, "getFullType", |i| Value::from(i.get_full_type()));
    get!(b, "getCategory", |i| Value::from(i.get_category()));
    b.method("getItemType", |c| {
        let item = this(c)?;
        let key = crate::bind_registry::key_value(
            crate::bind_registry::ITEM_TYPE_CLASS,
            item.borrow().item_type.as_ref(),
        );
        Ok(c.push(key))
    });
    for (name, set) in [("isItemType", false), ("setItemType", true)] {
        b.method(name, move |c| {
            let item = this(c)?;
            let key = match c.arg(1) {
                Value::Nil => None,
                Value::Object(o) => {
                    match o.as_any().downcast_ref::<crate::bind_registry::KeyObject>() {
                        Some(key) if key.class == crate::bind_registry::ITEM_TYPE_CLASS => {
                            Some(key.key.clone())
                        }
                        _ => {
                            return Err(crate::bind_java_util::class_cast(
                                &Value::Object(o),
                                crate::bind_registry::ITEM_TYPE_CLASS,
                            ))
                        }
                    }
                }
                other => {
                    return Err(crate::bind_java_util::class_cast(
                        &other,
                        crate::bind_registry::ITEM_TYPE_CLASS,
                    ))
                }
            };
            if set {
                item.borrow_mut().item_type = key;
                Ok(0)
            } else {
                let matches = match (&item.borrow().item_type, key) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Rc::ptr_eq(a, &b),
                    _ => false,
                };
                Ok(c.push(matches))
            }
        });
    }
    get!(b, "getModule", |i| Value::from(i.get_module()));
    b.method("isHidden", |c| {
        // InventoryItem delegates to its retained scriptItem, including
        // script mutations after item creation and a null-script failure.
        let script = this(c)?.borrow().template.script.clone().ok_or_else(|| LuaError::Runtime {
            message: String::new(),
            class: "java.lang.NullPointerException",
        })?;
        let hidden = script.0.borrow().hidden;
        Ok(c.push(hidden))
    });
    for (name, unequip) in [("getEquipSound", false), ("getUnequipSound", true)] {
        // `scriptItem.getEquipSound()` / `getUnequipSound()`.
        b.method(name, move |c| {
            let script = this(c)?.borrow().template.script.clone().ok_or_else(|| LuaError::Runtime {
                message: String::new(),
                class: "java.lang.NullPointerException",
            })?;
            let script = script.0.borrow();
            let sound = if unequip { &script.unequip_sound } else { &script.equip_sound };
            Ok(c.push(sound.as_deref().map_or(Value::Nil, Value::str)))
        });
    }
    // `getName` and `getDisplayName` with the class overrides and state
    // prefixes ([`crate::bind_item_name`]).
    get!(b, "getDisplayName", |i| Value::from(
        crate::bind_item_name::display_name(&i, env().as_ref())
    ));
    get!(b, "getName", |i| Value::from(
        crate::bind_item_name::item_name(&i, env().as_ref())
    ));
    get!(b, "getID", |i| Value::from(i.id));
    // Distinct native virtual getters preserve actual Food dispatch and
    // canonical asset identity; no texture is rebuilt from a name here.
    for (name, getter) in [
        (
            "getTex",
            pz_inventory::item_texture::get_tex_ref
                as fn(
                    &ItemRef,
                )
                    -> pz_entity::runtime_load::HostResult<Option<pz_render::TextureRef>>,
        ),
        ("getTexture", pz_inventory::item_texture::get_texture_ref),
        ("getIcon", pz_inventory::item_texture::get_icon_ref),
        (
            "getTextureColorMask",
            pz_inventory::item_texture::get_texture_color_mask_ref,
        ),
        (
            "getTextureFluidMask",
            pz_inventory::item_texture::get_texture_fluid_mask_ref,
        ),
    ] {
        b.method(name, move |c| {
            let item = this(c)?;
            let texture = getter(&item).map_err(crate::bind_world_object::host_error)?;
            Ok(c.push(crate::bind_render::texture_value_ref(texture.as_ref())))
        });
    }
    // `nameAfterDescriptor(SurvivorDesc)` / `monogramAfterDescriptor`.
    for (name, mono) in [
        ("nameAfterDescriptor", false),
        ("monogramAfterDescriptor", true),
    ] {
        b.method(name, move |c| {
            let item = this(c)?;
            if c.arg(1).is_nil() {
                return Ok(0);
            }
            let d = crate::bind_characters::desc_arg(c, 1)?;
            let (fore, sur) = {
                let d = d.borrow();
                (d.forename.clone(), d.surname.clone())
            };
            let full = item.borrow().get_full_type();
            let display = script_display_name(&full).ok_or_else(|| LuaError::Runtime {
                message: String::new(),
                class: "java.lang.NullPointerException",
            })?;
            let display = crate::bind_text::translate(&display);
            let mut i = item.borrow_mut();
            if mono {
                i.monogram_after_descriptor(&display, fore.as_deref(), sur.as_deref())
                    .map_err(|class| LuaError::Runtime {
                        message: String::new(),
                        class,
                    })?;
            } else {
                i.name_after_descriptor(&display, fore.as_deref(), sur.as_deref());
            }
            Ok(0)
        });
    }
    b.method("setName", |c| {
        let item = this(c)?;
        let name = str_arg(c, 1).ok_or_else(|| LuaError::Runtime {
            message: String::new(),
            class: "java.lang.NullPointerException",
        })?;
        item.borrow_mut().set_name(&name);
        Ok(0)
    });

    get!(b, "getCondition", |i| Value::from(i.condition));
    get!(b, "getConditionMax", |i| Value::from(i.condition_max));
    get!(b, "getCurrentCondition", |i| f(i.get_current_condition()));
    get!(b, "isBroken", |i| Value::from(i.is_broken()));
    get!(b, "getHaveBeenRepaired", |i| Value::from(
        i.have_been_repaired
    ));
    get!(b, "getCurrentUses", |i| Value::from(i.get_current_uses()));
    get!(b, "getMaxUses", |i| Value::from(i.get_max_uses()));
    get!(b, "isAlcoholic", |i| Value::from(i.is_alcoholic()));
    get!(b, "getAge", |i| f(i.get_age()));
    b.method("setAge", |c| {
        let age = num_arg(c, 1) as f32;
        let item = this(c)?;
        let mut item = item.borrow_mut();
        if let pz_inventory::item::ItemKind::Food(food) = &mut item.kind {
            food.age = age;
        }
        Ok(0)
    });
    get!(b, "getWorldZRotation", |i| f(i.world_z_rotation));
    b.method("setWorldZRotation", |c| {
        this(c)?.borrow_mut().world_z_rotation = num_arg(c, 1) as f32;
        Ok(0)
    });
    get!(b, "isHumanCorpse", |i| Value::from(i.is_human_corpse()));
    get!(b, "getLightStrength", |i| f(i.get_light_strength()));
    get!(b, "canEmitLight", |i| Value::from(i.can_emit_light()));
    get!(b, "getLightDistance", |i| Value::from(i.get_light_distance()));
    get!(b, "isTorchCone", |i| Value::from(i.is_torch_cone()));
    get!(b, "getTorchDot", |i| f(i.get_torch_dot()));
    b.method("playActivateDeactivateSound", |_c| Ok(0));
    b.method("syncItemFields", |_c| Ok(0));
    get!(b, "getOffAge", |i| Value::from(i.get_off_age()));
    get!(b, "getOffAgeMax", |i| Value::from(i.get_off_age_max()));
    get!(b, "getStressChange", |i| f(i.get_stress_change()));
    get!(b, "getBoredomChange", |i| f(i.get_boredom_change()));
    get!(b, "getUnhappyChange", |i| f(i.get_unhappy_change()));
    get!(b, "getFatigueChange", |i| f(i.get_fatigue_change()));
    get!(b, "getReduceInfectionPower", |i| f(
        i.get_reduce_infection_power()
    ));
    get!(b, "isCooked", |i| Value::from(i.is_cooked()));
    get!(b, "isBurnt", |i| Value::from(i.is_burnt()));
    get!(b, "getWetness", |i| f(i.get_wetness()));
    get!(b, "getBloodLevel", |i| f(
        crate::bind_item_name::blood_level(&i, env().context().assets())
    ));
    get!(b, "isCustomWeight", |i| Value::from(i.custom_weight));
    get!(b, "isCustomName", |i| Value::from(i.custom_name));
    get!(b, "isFavorite", |i| Value::from(i.favorite));
    get!(b, "isActivated", |i| Value::from(i.activated));
    get!(b, "isInfected", |i| Value::from(i.zombie_infected));
    // `getR/G/B/A`: the components of `col` (the tint item icons are drawn
    // with), not `colorRed/Green/Blue`.
    get!(b, "getR", |i| f(i.col[0]));
    get!(b, "getG", |i| f(i.col[1]));
    get!(b, "getB", |i| f(i.col[2]));
    get!(b, "getA", |i| f(i.col[3]));
    get!(b, "getColorRed", |i| f(i.color_red));
    get!(b, "getColorGreen", |i| f(i.color_green));
    get!(b, "getColorBlue", |i| f(i.color_blue));
    get!(b, "getAttachedSlot", |i| Value::from(i.attached_slot));
    b.method("setAttachedSlot", |c| {
        this(c)?.borrow_mut().attached_slot = int_arg(c, 1);
        Ok(0)
    });
    get!(b, "getAttachedSlotType", |i| opt_str(
        i.attached_slot_type.as_deref()
    ));
    b.method("setAttachedSlotType", |c| {
        let s = str_arg(c, 1).map(|s| s.to_string());
        this(c)?.borrow_mut().attached_slot_type = s;
        Ok(0)
    });
    get!(b, "getAttachedToModel", |i| opt_str(
        i.attached_to_model.as_deref()
    ));
    b.method("setAttachedToModel", |c| {
        let s = str_arg(c, 1).map(|s| s.to_string());
        this(c)?.borrow_mut().attached_to_model = s;
        Ok(0)
    });
    get!(b, "getKeyId", |i| Value::from(match &i.kind {
        ItemKind::Key { key_id, .. } => *key_id,
        _ => i.key_id,
    }));
    b.method("setKeyId", |c| {
        let item = this(c)?;
        set_key_id(&item, int_arg(c, 1));
        Ok(0)
    });
    get!(b, "getModelIndex", |i| Value::from(i.model_index));
    get!(b, "getCurrentAmmoCount", |i| Value::from(
        i.current_ammo_count
    ));
    get!(b, "getMaxAmmo", |i| {
        let sm = crate::bind_registry::shared_script_manager();
        Value::from(
            pz_characters::character::items::script_item(&sm, &i)
                .map_or(0, |s| s.borrow().max_ammo),
        )
    });
    b.method("setCurrentAmmoCount", |c| {
        let n = int_arg(c, 1);
        this(c)?.borrow_mut().set_current_ammo_count(n);
        Ok(0)
    });
    get!(b, "getWetCooldown", |i| f(i.wet_cooldown));
    get!(b, "getCount", |i| Value::from(i.template.count));
    get!(b, "getDisplayCategory", |i| opt_str(
        i.template.display_category.as_deref()
    ));
    get!(b, "getReplaceOnUse", |i| opt_str(i.get_replace_on_use()));
    get!(b, "getReplaceOnUseFullType", |i| i
        .get_replace_on_use_full_type()
        .map(Value::from)
        .unwrap_or_default());
    get!(b, "getBodyLocation", |i| {
        crate::bind_item_visual::body_location_value(i.get_body_location())
    });
    get!(
        b,
        "getBloodClothingType",
        |i| match i.get_blood_clothing_type() {
            Some(n) => Value::Object(Rc::new(JavaList::new(
                n.iter().map(|s| Value::from(s.as_str())).collect()
            ))),
            None => Value::Nil,
        }
    );
    get!(b, "isEquippedNoSprint", |i| Value::from(
        i.is_equipped_no_sprint()
    ));
    get!(b, "isProtectFromRainWhileEquipped", |i| Value::from(
        i.is_protect_from_rain_while_equipped()
    ));
    get!(b, "getClothingItemName", |i| opt_str(
        i.get_clothing_item_name()
    ));
    get!(b, "getWithoutDrainable", |i| opt_str(
        i.template.without_drainable.as_deref()
    ));
    get!(b, "getSwingAnim", |i| opt_str(i.get_swing_anim()));
    get!(b, "isTwoHandWeapon", |i| Value::from(
        i.is_two_hand_weapon()
    ));
    get!(b, "isDisappearOnUse", |i| Value::from(
        i.is_disappear_on_use()
    ));
    get!(b, "isKeepOnDeplete", |i| Value::from(
        i.is_keep_on_deplete()
    ));
    get!(b, "isKeyRing", |i| Value::from(i.is_key_ring()));
    get!(b, "getBreakSound", |i| opt_str(
        i.template.break_sound.as_deref()
    ));
    get!(b, "getDamagedSound", |i| opt_str(
        i.template.damaged_sound.as_deref()
    ));
    // `getUseDelta` and `getCurrentUsesFloat` dispatch on the item's
    // class like the Java overrides (`Clothing`, `DrainableComboItem`,
    // `Food`, `Radio`, `WeaponPart`).
    get!(b, "getUseDelta", |i| f(i.get_use_delta()));
    get!(b, "getCurrentUsesFloat", |i| f(i.get_current_uses_float()));
    get!(b, "IsFood", |i| Value::from(matches!(
        i.kind,
        ItemKind::Food(_)
    )));
    get!(b, "IsWeapon", |i| Value::from(matches!(
        i.kind,
        ItemKind::Weapon(_)
    )));
    get!(b, "IsDrainable", |i| Value::from(
        i.template.class == ItemClass::Drainable
    ));
    get!(b, "IsClothing", |i| Value::from(matches!(
        i.kind,
        ItemKind::Clothing(_) | ItemKind::AlarmClockClothing(..)
    )));
    get!(b, "IsInventoryContainer", |i| Value::from(matches!(
        i.kind,
        ItemKind::Container(_)
    )));
    b.method("IsLiterature", reading::is_literature);
    get!(b, "IsMap", |i| Value::from(matches!(
        i.kind,
        ItemKind::Map { .. }
    )));
    b.method("hasTag", |c| {
        let r = this(c)?;
        let i = r.borrow();
        let mut has = false;
        for a in 1..c.nargs() {
            if id_arg(c, a).is_some_and(|t| i.has_tag(&t)) {
                has = true;
            }
        }
        drop(i);
        Ok(c.push(has))
    });
    with!(b, "isBodyLocation", |i, c| Ok(Value::from(
        id_arg(c, 1).is_some_and(|l| i.is_body_location(&l))
    )));
    // `HandWeapon.setActivated` also switches its active light part.
    with!(b, "setActivated", |i, c| {
        i.set_activated(bool_arg(c, 1));
        Ok(Value::Nil)
    });
    // `itemHeat` (1 is room temperature), `getInvHeat()` = 1 - itemHeat.
    get!(b, "getItemHeat", |i| f(i.get_item_heat()));
    get!(b, "getInvHeat", |i| f(1.0 - i.get_item_heat()));
    with!(b, "setItemHeat", |i, c| {
        i.set_item_heat(num_arg(c, 1) as f32);
        Ok(Value::Nil)
    });
    get!(b, "getJobDelta", |i| f(i.job_delta));
    get!(b, "getJobType", |i| opt_str(i.job_type.as_deref()));
    with!(b, "setJobDelta", |i, c| {
        i.job_delta = num_arg(c, 1) as f32;
        Ok(Value::Nil)
    });
    with!(b, "setJobType", |i, c| {
        i.job_type = str_arg(c, 1).map(|s| s.to_string());
        Ok(Value::Nil)
    });
    // `isFavouriteRecipeInput(player)`: false without a script item, else
    // the script item's `isFavouriteRecipeInput(player)` (bind_scripts).
    b.method("isFavouriteRecipeInput", |c| {
        let script = this(c)?.borrow().template.script.clone();
        let Some(script) = script else {
            return Ok(c.push(false));
        };
        // An item used in no recipe answers false before reading the player.
        if !script.0.borrow().is_used_in_recipes() {
            return Ok(c.push(false));
        }
        let handle = crate::bind_scripts::script_value(Some(&pz_scripts::ScriptRef::from_shared(script.0)));
        let player = c.arg(1);
        let v = crate::item_tooltip::chr::call_or(c.thread, &handle, "isFavouriteRecipeInput", &[player], Value::Nil)?;
        if v.is_nil() {
            return Err(LuaError::runtime("Item.isFavouriteRecipeInput is not bound (ScriptManager bindings missing)"));
        }
        Ok(c.push(v))
    });
    with!(b, "setFavorite", |i, c| {
        i.favorite = bool_arg(c, 1);
        Ok(Value::Nil)
    });
    with!(b, "setActualWeight", |i, c| {
        i.actual_weight = (num_arg(c, 1) as f32).max(0.0);
        Ok(Value::Nil)
    });
    with!(b, "setWeight", |i, c| {
        i.weight = (num_arg(c, 1) as f32).max(0.0);
        Ok(Value::Nil)
    });
    with!(b, "setCustomWeight", |i, c| {
        i.custom_weight = bool_arg(c, 1);
        Ok(Value::Nil)
    });
    with!(b, "setWorldScale", |i, c| {
        i.world_scale = num_arg(c, 1) as f32;
        Ok(Value::Nil)
    });
    // `setTooltip`: `getModData().rawset("Tooltip", tooltip)`, then the
    // field. Here the field stays the script's tooltip (`getTooltip`
    // reads the mod data first).
    b.method("setTooltip", |c| {
        let item = this(c)?;
        let value = c.arg(1);
        let value = (!value.is_nil()).then_some(value);
        crate::item_tooltip::mod_set(&item, "Tooltip", value)?;
        Ok(0)
    });
    envd!(b, "setCurrentUses", |r, e, ctx, _o, c| {
        r.borrow_mut()
            .set_current_uses_with(int_arg(c, 1), Some(ctx));
        Ok(Value::Nil)
    });
    envd!(b, "getActualWeight", |r, e, ctx, _o, _c| Ok(f(r
        .borrow()
        .get_actual_weight_with(ctx))));
    envd!(b, "getWeight", |r, e, ctx, _o, _c| Ok(f(r
        .borrow()
        .get_weight_with(ctx))));
    envd!(b, "getContentsWeight", |r, e, ctx, o, _c| Ok(f(r
        .borrow()
        .get_contents_weight_with(ctx, o.as_ref()))));
    envd!(b, "getUnequippedWeight", |r, e, ctx, o, _c| Ok(f(r
        .borrow()
        .get_unequipped_weight(ctx, o.as_ref()))));
    envd!(b, "getEquippedWeight", |r, e, ctx, o, _c| Ok(f(r
        .borrow()
        .get_equipped_weight(ctx, o.as_ref()))));
    envd!(b, "getHotbarEquippedWeight", |r, e, ctx, o, _c| Ok(f(r
        .borrow()
        .get_hotbar_equipped_weight(ctx, o.as_ref()))));
    envd!(b, "isEquipped", |r, e, _ctx, o, _c| Ok(Value::from(
        r.borrow().is_equipped(o.as_ref())
    )));
    envd!(b, "isFakeEquipped", |r, e, _ctx, o, _c| Ok(Value::from(
        r.borrow().is_fake_equipped(o.as_ref())
    )));
    envd!(b, "isInPlayerInventory", |r, e, _ctx, o, _c| Ok(Value::from(
        o.is_in_player_inventory(&r.borrow())
    )));
    envd!(b, "isWorn", |r, e, _ctx, o, _c| {
        let i = r.borrow();
        let clothing = matches!(
            i.kind,
            ItemKind::Clothing(_) | ItemKind::AlarmClockClothing(..)
        );
        Ok(Value::from(clothing && o.is_worn(&i)))
    });
    envd!(b, "getAlternateModelName", |r, e, ctx, o, _c| {
        ensure_clothing_mod_data(&r)?;
        let value = moddata_read(&r, |body| {
            body.try_get_alternate_model_name(ctx.assets(), o.as_ref())
        })?;
        Ok(opt_str(value.as_deref()))
    });
    envd!(b, "setCondition", |r, e, ctx, o, c| {
        let cond = int_arg(c, 1);
        let out = if c.nargs() > 2 {
            r.borrow_mut()
                .set_condition_sound(cond, bool_arg(c, 2), o.as_ref(), ctx)
        } else {
            r.borrow_mut().set_condition(cond, o.as_ref(), ctx)
        };
        e.outcome(&r, ItemOutcome::Condition(out));
        Ok(Value::Nil)
    });
    envd!(b, "setConditionNoSound", |r, e, ctx, o, c| {
        let out = r
            .borrow_mut()
            .set_condition_no_sound(int_arg(c, 1), o.as_ref(), ctx);
        e.outcome(&r, ItemOutcome::Condition(out));
        Ok(Value::Nil)
    });
    let use_ = |name: &'static str| {
        move |c: &mut NativeCall<'_>| -> LuaResult<usize> {
            let r = this(c)?;
            let e = env();
            let (crafting, in_container, sync) = match name {
                "Use" => (bool_arg(c, 1), bool_arg(c, 2), bool_arg(c, 3)),
                _ => (false, false, false),
            };
            let owner = e.owner(&r);
            let out = r.borrow_mut().use_with(
                crafting,
                in_container,
                sync,
                owner.as_ref(),
                e.context(),
            );
            e.outcome(&r, ItemOutcome::Use(Box::new(out)));
            Ok(0)
        }
    };
    b.method("Use", use_("Use"));
    b.method("UseAndSync", use_("UseAndSync"));
    b.method("UseItem", use_("UseItem"));
}

fn register_clothing(thread: &mut Thread) {
    let b = expose_class(
        thread,
        "zombie.inventory.types.Clothing",
        Some(INVENTORY_ITEM_CLASS),
    );
    get!(b, "getScratchDefense", |i| f(i.get_scratch_defense()));
    get!(b, "getBiteDefense", |i| f(i.get_bite_defense()));
    get!(b, "getBulletDefense", |i| f(i.get_bullet_defense()));
    get!(b, "getInsulation", |i| f(i.get_insulation()));
    get!(b, "getWindresistance", |i| f(i.get_windresistance()));
    get!(b, "getWaterResistance", |i| f(i.get_water_resistance()));
    get!(b, "getWeightWet", |i| f(i.get_weight_wet()));
    get!(b, "getNeckProtectionModifier", |i| f(i
        .template
        .neck_protection_modifier));
    get!(b, "getDirtiness", |i| f(i.get_dirtyness()));
    get!(b, "getBloodlevel", |i| f(i.get_bloodlevel()));
    get!(b, "isRemoveOnBroken", |i| Value::from(
        i.template.remove_on_broken
    ));
    get!(b, "getCanHaveHoles", |i| Value::from(
        i.template.can_have_holes
    ));
    get!(b, "isCosmetic", |i| Value::from(i.template.cosmetic));
    b.method("hasFilter", |c| {
        let item = this(c)?;
        prepare_mod_data_when(&item, |body| body.is_gas_mask())?;
        Ok(c.push(Value::Bool(moddata_read(&item, |body| {
            body.try_has_filter()
        })?)))
    });
    b.method("hasTank", |c| {
        let item = this(c)?;
        prepare_mod_data_when(&item, |body| body.has_tag("base:scba"))?;
        Ok(c.push(Value::Bool(moddata_read(&item, |body| {
            body.try_has_tank()
        })?)))
    });
    b.method("getFilterType", |c| {
        let item = this(c)?;
        pz_inventory::moddata::get_mod_data_ref(&item).map_err(|error| error.to_lua_error())?;
        let value = moddata_read(&item, |body| body.try_get_filter_type())?;
        Ok(c.push(opt_str(value.as_deref())))
    });
    b.method("getTankType", |c| {
        let item = this(c)?;
        pz_inventory::moddata::get_mod_data_ref(&item).map_err(|error| error.to_lua_error())?;
        let value = moddata_read(&item, |body| body.try_get_tank_type())?;
        Ok(c.push(opt_str(value.as_deref())))
    });
    get!(b, "getHolesNumber", |i| Value::from(
        i.visual.as_ref().map_or(0, |v| v.get_holes_number())
    ));
    get!(b, "getPatchesNumber", |i| Value::from(match &i.kind {
        ItemKind::Clothing(c) | ItemKind::AlarmClockClothing(c, _) =>
            c.patches.as_ref().map_or(0, |p| p.len() as i32),
        _ => 0,
    }));
    with!(b, "setWetness", |i, c| {
        i.set_wetness(num_arg(c, 1) as f32);
        Ok(Value::Nil)
    });
    b.method("setFilterType", |c| {
        let item = this(c)?;
        let value = str_arg(c, 1).unwrap_or_else(|| Rc::from(""));
        moddata_write(&item, |body| body.try_set_filter_type(&value))?;
        Ok(0)
    });
    b.method("setTankType", |c| {
        let item = this(c)?;
        let value = str_arg(c, 1).unwrap_or_else(|| Rc::from(""));
        moddata_write(&item, |body| body.try_set_tank_type(&value))?;
        Ok(0)
    });
    b.method("getUsedDelta", |c| {
        let item = this(c)?;
        let value = moddata_write(&item, |body| body.try_get_used_delta())?;
        Ok(c.push(f(value)))
    });
    b.method("setUsedDelta", |c| {
        let item = this(c)?;
        let value = num_arg(c, 1) as f32;
        moddata_write(&item, |body| body.try_set_used_delta(value))?;
        Ok(0)
    });
    envd!(b, "getCorpseSicknessDefense", |r, e, ctx, _o, _c| {
        prepare_mod_data_when(&r, |body| body.condition > 0 && body.is_gas_mask())?;
        Ok(f(moddata_read(&r, |body| {
            body.try_get_corpse_sickness_defense_with(ctx)
        })?))
    });
    envd!(b, "getDefForPart", |r, e, ctx, _o, c| {
        let Some(a) = ctx.assets() else {
            return Err(java_error(ItemError::NullPointer("getVisual()")));
        };
        let d = r
            .borrow()
            .get_def_for_part(part_arg(c, 1), bool_arg(c, 2), bool_arg(c, 3), a)
            .map_err(java_error)?;
        Ok(f(d))
    });
    envd!(b, "getCoveredParts", |r, e, ctx, _o, _c| {
        let parts = ctx.assets().and_then(|a| r.borrow().get_covered_parts(a));
        Ok(Value::Object(Rc::new(JavaList::new(
            parts
                .unwrap_or_default()
                .into_iter()
                .map(|p| crate::bind_blood_enums::blood_body_part(p as usize))
                .collect(),
        ))))
    });
    envd!(b, "updateWetness", |r, e, ctx, o, c| {
        let out = r
            .borrow_mut()
            .update_wetness_with(bool_arg(c, 1), o.as_ref(), ctx);
        e.outcome(&r, ItemOutcome::Condition(out));
        Ok(Value::Nil)
    });
    envd!(b, "flushWetness", |r, e, ctx, o, _c| {
        let out = r.borrow_mut().flush_wetness(o.as_ref(), ctx);
        e.outcome(&r, ItemOutcome::Condition(out));
        Ok(Value::Nil)
    });
    envd!(b, "drainGasMask", |r, e, ctx, _o, c| {
        let rate = if c.nargs() > 1 {
            num_arg(c, 1) as f32
        } else {
            1.0
        };
        prepare_mod_data_when(&r, |body| body.is_gas_mask())?;
        let result = r
            .try_borrow_mut()
            .map_err(|_| {
                pz_inventory::moddata::ModDataError::Borrowed("item ModData drain body")
                    .to_lua_error()
            })?
            .drain_gas_mask(rate, ctx);
        pz_inventory::shared::observe_item(&r);
        result.map_err(java_error)?;
        Ok(Value::Nil)
    });
    envd!(b, "drainSCBA", |r, e, ctx, _o, _c| {
        ensure_clothing_mod_data(&r)?;
        let result = r
            .try_borrow_mut()
            .map_err(|_| {
                pz_inventory::moddata::ModDataError::Borrowed("item ModData drain body")
                    .to_lua_error()
            })?
            .drain_scba(ctx);
        pz_inventory::shared::observe_item(&r);
        result.map_err(java_error)?;
        Ok(Value::Nil)
    });
    let a = expose_class(
        thread,
        "zombie.inventory.types.AlarmClockClothing",
        Some("zombie.inventory.types.Clothing"),
    );
    let _ = a;
}

fn food(i: &InventoryItem, g: fn(&pz_inventory::item::FoodData) -> f32) -> Value {
    match &i.kind {
        ItemKind::Food(x) => f(g(x)),
        _ => f(0.0),
    }
}

/// A weapon's script values (`FirearmStats`), `nil` for other items.
fn firearm(
    i: &InventoryItem,
    g: fn(&pz_characters::character::firearm::FirearmStats) -> Value,
) -> Value {
    let sm = crate::bind_registry::shared_script_manager();
    pz_characters::character::firearm::FirearmStats::of(&sm, i).map_or(Value::Nil, |f| g(&f))
}

/// Runs `f` with the character argument 1 (`checkJam(player, ...)`),
/// the scripts, the character statics and the simulation context.
fn with_shooter<R>(
    c: &NativeCall<'_>,
    f: impl FnOnce(
        &crate::bind_character_sim::LuaGameCharacter,
        &pz_scripts::ScriptManager,
        &pz_characters::Characters,
        &dyn pz_characters::SimContext,
    ) -> R,
) -> LuaResult<R> {
    let chr = match c.arg(1) {
        Value::Object(o) => o
            .as_any()
            .downcast_ref::<crate::bind_character_sim::CharacterObject>()
            .map(|o| o.0.clone()),
        _ => None,
    };
    let chr = chr.ok_or_else(|| LuaError::Runtime {
        message: String::new(),
        class: "java.lang.NullPointerException",
    })?;
    let sm = crate::bind_registry::shared_script_manager();
    let chars = crate::bind_characters::shared_characters();
    let ctx = crate::bind_character_sim::current_sim_context();
    let p = chr.borrow();
    let chars = chars.borrow();
    Ok(f(&p, &sm, &chars, &*ctx))
}

fn weapon(i: &InventoryItem, g: fn(&pz_inventory::item::WeaponData) -> Value) -> Value {
    match &i.kind {
        ItemKind::Weapon(x) => g(x),
        _ => Value::Nil,
    }
}

fn register_food(thread: &mut Thread) {
    let b = expose_class(
        thread,
        "zombie.inventory.types.Food",
        Some(INVENTORY_ITEM_CLASS),
    );
    get!(b, "canBeFrozen", |i| Value::from(matches!(&i.kind, ItemKind::Food(f) if f.can_be_frozen)));
    b.method("setCanBeFrozen", |c| {
        let item = this(c)?;
        if let ItemKind::Food(food) = &mut item.borrow_mut().kind { food.can_be_frozen = bool_arg(c, 1); }
        Ok(0)
    });
    get!(b, "getFreezingTime", |i| food(&i, |f| f.freezing_time));
    b.method("setFreezingTime", |c| {
        let item = this(c)?;
        if let ItemKind::Food(food) = &mut item.borrow_mut().kind { food.set_freezing_time(num_arg(c, 1) as f32); }
        Ok(0)
    });
    b.method("isFreezing", |c| {
        let item = this(c)?;
        let value = crate::bind_item_age::is_freezing(c.thread, &item)?;
        Ok(c.push(value))
    });
    b.method("isThawing", |c| {
        let item = this(c)?;
        let value = crate::bind_item_age::is_thawing(c.thread, &item)?;
        Ok(c.push(value))
    });
    get!(b, "getHungerChange", |i| f(i.get_hunger_change()));
    get!(b, "getHungChange", |i| f(i.get_hung_change()));
    get!(b, "getBaseHunger", |i| f(i.get_base_hunger()));
    crate::bind_character_sim::known_poison::register_food_fields(&b);
    get!(b, "isTainted", |i| Value::from(i.is_tainted()));
    get!(b, "isbDangerousUncooked", |i| Value::from(
        i.is_b_dangerous_uncooked()
    ));
    get!(b, "getOnEat", |i| opt_str(i.get_on_eat()));
    get!(b, "getThirstChange", |i| food(&i, |x| x.thirst_change));
    get!(b, "getCalories", |i| food(&i, |x| x.calories));
    get!(b, "getProteins", |i| food(&i, |x| x.proteins));
    get!(b, "getLipids", |i| food(&i, |x| x.lipids));
    get!(b, "getCarbohydrates", |i| food(&i, |x| x.carbohydrates));
    // `Food` setters for the fields above: plain stores.
    macro_rules! set_food {
        ($name:literal, $field:ident) => {
            b.method($name, |c| {
                let item = this(c)?;
                if let ItemKind::Food(food) = &mut item.borrow_mut().kind {
                    food.$field = num_arg(c, 1) as f32;
                }
                Ok(0)
            });
        };
    }
    set_food!("setCalories", calories);
    set_food!("setProteins", proteins);
    set_food!("setLipids", lipids);
    set_food!("setCarbohydrates", carbohydrates);
    set_food!("setHungChange", hung_change);
    set_food!("setBaseHunger", base_hunger);
    get!(b, "getHeat", |i| food(&i, |x| x.heat));
    get!(b, "getPainReduction", |i| food(&i, |x| x.pain_reduction));
    get!(b, "getEndChange", |i| food(&i, |x| x.end_change));
    get!(b, "getFluReduction", |i| Value::from(match &i.kind {
        ItemKind::Food(x) => x.flu_reduction,
        _ => 0,
    }));
    get!(b, "isFrozen", |i| Value::from(
        matches!(&i.kind, ItemKind::Food(x) if x.frozen)
    ));
    get!(b, "isPoison", |i| Value::from(
        matches!(&i.kind, ItemKind::Food(x) if x.poison)
    ));
}

fn register_weapon(thread: &mut Thread) {
    let b = expose_class(
        thread,
        "zombie.inventory.types.HandWeapon",
        Some(INVENTORY_ITEM_CLASS),
    );
    get!(b, "getMinDamage", |i| f(i.get_min_damage()));
    get!(b, "getMaxDamage", |i| f(i.get_max_damage()));
    get!(b, "isRanged", |i| Value::from(i.is_ranged()));
    get!(b, "isAimedFirearm", |i| Value::from(i.is_aimed_firearm()));
    get!(b, "haveChamber", |i| Value::from(i.template.have_chamber));
    get!(b, "getMagazineType", |i| opt_str(
        i.template.magazine_type.as_deref()
    ));
    get!(b, "isRoundChambered", |i| weapon(&i, |x| Value::from(
        x.round_chambered
    )));
    get!(b, "isContainsClip", |i| weapon(&i, |x| Value::from(
        x.contains_clip
    )));
    get!(b, "isJammed", |i| weapon(&i, |x| Value::from(x.is_jammed)));
    get!(b, "getClipSize", |i| weapon(&i, |x| Value::from(
        x.clip_size
    )));
    get!(b, "getMaxRange", |i| weapon(&i, |x| f(x.max_range)));
    get!(b, "getFireMode", |i| weapon(&i, |x| opt_str(
        x.fire_mode.as_deref()
    )));
    // The firearm state Lua's reload, rack and shoot actions use.
    get!(b, "isSpentRoundChambered", |i| Value::from(
        i.is_spent_round_chambered()
    ));
    get!(b, "getSpentRoundCount", |i| Value::from(
        i.get_spent_round_count()
    ));
    get!(b, "getAmmoPerShoot", |_i| Value::from(1));
    get!(b, "getJamGunChance", |i| firearm(&i, |w| f(
        w.jam_gun_chance
    )));
    get!(b, "isRackAfterShoot", |i| firearm(&i, |w| Value::from(
        w.rack_after_shoot
    )));
    get!(b, "isManuallyRemoveSpentRounds", |i| firearm(&i, |w| {
        Value::from(w.manually_remove_spent_rounds)
    }));
    get!(b, "getAimingTime", |i| firearm(&i, |w| Value::from(
        w.aiming_time
    )));
    get!(b, "getRecoilDelay", |i| firearm(&i, |w| Value::from(
        w.recoil_delay
    )));
    b.method("setRoundChambered", |c| {
        let r = this(c)?;
        let v = bool_arg(c, 1);
        let have = r.borrow().template.have_chamber;
        r.borrow_mut().set_round_chambered(v, have);
        Ok(0)
    });
    b.method("setSpentRoundChambered", |c| {
        let v = bool_arg(c, 1);
        this(c)?.borrow_mut().set_spent_round_chambered(v);
        Ok(0)
    });
    b.method("setSpentRoundCount", |c| {
        let r = this(c)?;
        let n = int_arg(c, 1);
        let max = firearm(&r.borrow(), |w| Value::from(w.max_ammo));
        let max = match max {
            Value::Num(m) => m as i32,
            _ => 0,
        };
        r.borrow_mut().set_spent_round_count(n, max);
        Ok(0)
    });
    b.method("setJammed", |c| {
        let v = bool_arg(c, 1);
        this(c)?.borrow_mut().set_jammed(v);
        Ok(0)
    });
    b.method("setContainsClip", |c| {
        let v = bool_arg(c, 1);
        this(c)?.borrow_mut().set_contains_clip(v);
        Ok(0)
    });
    b.method("checkJam", |c| {
        let r = this(c)?;
        let racking = bool_arg(c, 2);
        let v = with_shooter(c, |p, sm, chars, ctx| {
            p.check_jam_item(sm, chars, ctx, &mut r.borrow_mut(), racking)
        })?;
        Ok(c.push(v))
    });
    b.method("checkUnJam", |c| {
        let r = this(c)?;
        let v = with_shooter(c, |p, sm, chars, ctx| {
            p.check_unjam_item(sm, chars, ctx, &mut r.borrow_mut())
        })?;
        Ok(c.push(v))
    });
    b.method("isOfWeaponCategory", |c| {
        let r = this(c)?;
        let id = id_arg(c, 1);
        let has = id.is_some_and(|id| {
            r.borrow()
                .get_weapon_categories()
                .iter()
                .any(|k| k.eq_ignore_ascii_case(&id))
        });
        Ok(c.push(has))
    });
}

fn register_drainable(thread: &mut Thread) {
    let b = expose_class(
        thread,
        "zombie.inventory.types.DrainableComboItem",
        Some(INVENTORY_ITEM_CLASS),
    );
    get!(b, "getReplaceOnDeplete", |i| opt_str(
        i.get_replace_on_deplete()
    ));
    get!(b, "getReplaceOnDepleteFullType", |i| i
        .get_replace_on_deplete_full_type()
        .map(Value::from)
        .unwrap_or_default());
    get!(b, "getWeightEmpty", |i| f(i.template.weight_empty));
    // `DrainableComboItem.heat`, set to 1 by its constructors.
    get!(b, "getHeat", |i| i.drainable_heat.map(f).unwrap_or_default());
    get!(b, "getOnEat", |i| opt_str(i.get_on_eat()));
    get!(b, "isEmptyUses", |i| Value::from(
        i.get_current_uses_float() <= 0.0
    ));
    get!(b, "isFullUses", |i| Value::from(i.uses >= i.get_max_uses()));
    envd!(b, "updateWeight", |r, e, ctx, _o, _c| {
        r.borrow_mut().update_weight(Some(ctx));
        Ok(Value::Nil)
    });
    register_set_used_delta(&b);
}

/// `DrainableComboItem.setUsedDelta` and `WeaponPart.setUsedDelta`:
/// `setCurrentUsesFloat(delta)` (`Clothing.setUsedDelta` is the gas mask
/// filter in the mod data instead).
fn register_set_used_delta(b: &crate::expose::ClassBuilder) {
    envd!(b, "setUsedDelta", |r, e, ctx, _o, c| {
        r.borrow_mut()
            .set_current_uses_float(num_arg(c, 1) as f32, Some(ctx));
        Ok(Value::Nil)
    });
}

fn register_weapon_part(thread: &mut Thread) {
    let b = expose_class(
        thread,
        "zombie.inventory.types.WeaponPart",
        Some(INVENTORY_ITEM_CLASS),
    );
    register_set_used_delta(&b);
}

fn register_container(thread: &mut Thread) {
    let b = expose_class(
        thread,
        "zombie.inventory.types.InventoryContainer",
        Some(INVENTORY_ITEM_CLASS),
    );
    get!(b, "getWeightReduction", |i| Value::from(match &i.kind {
        ItemKind::Container(c) => c.weight_reduction,
        _ => 0,
    }));
    envd!(b, "getInventoryWeight", |r, e, ctx, o, _c| {
        // InventoryContainer.getInventoryWeight: the bag's items, equipped
        // weights when the bag is (fake-)equipped.
        let (equipped, inner) = {
            let i = r.borrow();
            (
                i.is_equipped(o.as_ref()) || i.is_fake_equipped(o.as_ref()),
                pz_inventory::shared::inventory_of(&i),
            )
        };
        let mut total = 0.0f32;
        if let Some(inner) = inner {
            let list = inner.borrow().items.clone();
            for it in &list {
                let io = e.owner(it);
                let i = it.borrow();
                total += if equipped {
                    i.get_equipped_weight(ctx, io.as_ref())
                } else {
                    i.get_unequipped_weight(ctx, io.as_ref())
                };
            }
        }
        Ok(f(total))
    });
}

/// Registers the item classes and `WeaponType`.
/// The `InventoryItem` methods the vehicle part Lua (`Vehicles.lua`, the
/// mechanics UI) calls on part items: capacities, the part stats from the
/// item script, `setConditionMax` and `setCurrentUsesFloat`.
fn register_vehicle_part_methods(thread: &mut Thread) {
    let b = expose_class(thread, INVENTORY_ITEM_CLASS, Some(GAME_ENTITY_CLASS));
    get!(b, "getMaxCapacity", |i| Value::from(i.max_capacity));
    get!(b, "getItemCapacity", |i| f(i.item_capacity));
    get!(b, "getConditionLowerNormal", |i| f(i
        .vehicle_part
        .condition_lower_normal));
    get!(b, "getConditionLowerOffroad", |i| f(i
        .vehicle_part
        .condition_lower_offroad));
    get!(b, "getBrakeForce", |i| f(i.vehicle_part.brake_force));
    get!(b, "getWheelFriction", |i| f(i.vehicle_part.wheel_friction));
    get!(b, "getChanceToSpawnDamaged", |i| Value::from(
        i.vehicle_part.chance_to_spawn_damaged
    ));
    with!(b, "setConditionMax", |i, c| {
        i.condition_max = int_arg(c, 1);
        Ok(Value::Nil)
    });
    with!(b, "setMaxCapacity", |i, c| {
        i.max_capacity = int_arg(c, 1);
        Ok(Value::Nil)
    });
    with!(b, "setItemCapacity", |i, c| {
        i.item_capacity = num_arg(c, 1) as f32;
        Ok(Value::Nil)
    });
    // `InventoryItem.setCurrentUsesFloat` (over `InventoryItem.useDelta`),
    // `WeaponPart`'s (its own `useDelta`) and `DrainableComboItem`'s
    // (which also runs the full `updateWeight`).
    envd!(b, "setCurrentUsesFloat", |r, e, ctx, _o, c| {
        r.borrow_mut()
            .set_current_uses_float(num_arg(c, 1) as f32, Some(ctx));
        Ok(Value::Nil)
    });
}

pub fn register(thread: &mut Thread) {
    register_inventory_item(thread);
    // `instanceItem(String)` / `instanceItem(String, float useDelta)` /
    // `instanceItem(ItemKey)` / `instanceItem(Item)`:
    // `InventoryItemFactory.CreateItem` (useDelta 1 by default).
    crate::expose::global(thread, "instanceItem", |c| {
        let full_type: Option<String> = match c.arg(0) {
            Value::Str(s) => Some(s.to_string()),
            Value::Object(ref o) => {
                if let Some(k) = o.as_any().downcast_ref::<crate::bind_registry::ItemKeyObject>() {
                    Some(k.to_lua_string())
                } else if o.class_name() == crate::bind_scripts::ITEM_CLASS {
                    let arg = c.arg(0);
                    let f = c.thread.table_get(&arg, &Value::str("getFullName"))?;
                    if f.is_nil() {
                        None
                    } else {
                        let res = c.thread.call1(&f, &[arg])?;
                        match res {
                            Value::Str(s) => Some(s.to_string()),
                            _ => None,
                        }
                    }
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some(t) = full_type else {
            return Err(LuaError::runtime(format!(
                "instanceItem: unsupported argument type {}",
                pz_kahlua::stdlib::java_class_name(&c.arg(0))
            )));
        };
        let delta = if c.nargs() > 1 {
            num_arg(c, 1) as f32
        } else {
            1.0
        };
        let v = match try_create_item(&t, delta)? {
            Some(item) => {
                initialise_item(c.thread, &item);
                item_value(&item)
            }
            None => Value::Nil,
        };
        Ok(c.push(v))
    });
    crate::item_tooltip::register(thread);
    register_vehicle_part_methods(thread);
    register_clothing(thread);
    register_food(thread);
    register_weapon(thread);
    register_drainable(thread);
    register_container(thread);
    register_weapon_part(thread);
    reading::register(thread);
    row_read_flags::register(thread);
    context_menu::register(thread);
    texture_fields::register(thread);
    for c in [
        "zombie.inventory.types.ComboItem",
        "zombie.inventory.types.AnimalInventoryItem",
        "zombie.inventory.types.Moveable",
        "zombie.inventory.types.MapItem",
        "zombie.inventory.types.AlarmClock",
        "zombie.inventory.types.Key",
        "zombie.inventory.types.KeyRing",
    ] {
        expose_class(thread, c, Some(INVENTORY_ITEM_CLASS));
    }
    expose_class(thread, "zombie.inventory.types.Key", Some(INVENTORY_ITEM_CLASS))
        .static_fn("setHighlightDoors", set_highlight_doors);
    // Declared on `InventoryItem`, so every item answers them.
    let map = expose_class(thread, INVENTORY_ITEM_CLASS, Some(GAME_ENTITY_CLASS));
    map.method("doBuildingStash", |c| {
        let item = this(c)?;
        let stash_name = item.borrow().stash_map.clone();
        if let Some(name) = stash_name {
            crate::bind_stash::prepare_building_stash(&name);
        }
        Ok(0)
    });
    map.method("getStashMap", |c| {
        let item = this(c)?;
        let v = item
            .borrow()
            .stash_map
            .as_deref()
            .map(Value::str)
            .unwrap_or(Value::Nil);
        Ok(c.push(v))
    });
    map.method("setStashMap", |c| {
        let item = this(c)?;
        item.borrow_mut().stash_map = str_arg(c, 1).map(|s| s.as_ref().to_owned());
        Ok(0)
    });
    // `getDeviceData` is `Radio`'s own method, so other items have none.
    let b = expose_class(
        thread,
        "zombie.inventory.types.Radio",
        Some("zombie.inventory.types.Moveable"),
    );
    b.method("getDeviceData", |c| {
        let item = with_this::<LuaInventoryItem, _>(c, |i| i.item.clone())?;
        let v = if matches!(item.borrow().kind, ItemKind::Radio(..)) {
            Value::Object(Rc::new(crate::bind_radio::LuaDeviceData(
                crate::bind_radio::DeviceOwner::Item(item.clone()),
            )))
        } else {
            Value::Nil
        };
        Ok(c.push(v))
    });
    let wt = expose_enum(thread, WEAPON_TYPE_CLASS, &WEAPON_TYPES);
    wt.static_fn("getWeaponType", |c| {
        // getWeaponType(HandWeapon).
        let v = match c.arg(0) {
            Value::Object(o) => match o.as_any().downcast_ref::<LuaInventoryItem>() {
                Some(l) => l.item.borrow().get_weapon_type(),
                None => None,
            },
            _ => None,
        };
        Ok(c.push(
            v.map(|n| enum_value(WEAPON_TYPE_CLASS, n))
                .unwrap_or_default(),
        ))
    });
    native_item_code_on_create::register(thread);
    recipe_code_on_test::register(thread);
    deeds::register(thread);
    from_script::register(thread);
    deeds::register_patch(thread);
}

#[cfg(test)]
#[path = "bind_items/moddata_tests.rs"]
mod moddata_tests;

#[cfg(test)]
#[path = "bind_items/pane_row_tests.rs"]
mod pane_row_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use pz_inventory::ItemTemplate;

    fn run(t: &mut Thread, src: &str) -> Vec<Value> {
        let f = pz_kahlua::stdlib::load_string(src, Some("test"), t.globals().clone())
            .expect("compile");
        t.pcall(&f, &[])
            .map_err(|(m, _)| pz_kahlua::exec::java_value_of(&m))
            .expect("run")
    }

    #[test]
    fn items_in_lua() {
        let mut thread = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut thread, None).unwrap();
        crate::bind_java_util::register(&mut thread);
        crate::bind_globals::register(&mut thread);
        register(&mut thread);
        let mut t = ItemTemplate::new(ItemClass::Clothing, "Base", "Tshirt");
        t.scratch_defense = 20.0;
        t.display_name = "T-shirt".into();
        t.actual_weight = 0.5;
        t.tags = vec!["base:spiked".into()];
        let item: ItemRef = Rc::new(RefCell::new(InventoryItem::create(Rc::new(t), 1)));
        thread.globals().set_str("item", item_value(&item));
        thread.globals().set_str("again", item_value(&item));
        let r = run(
            &mut thread,
            "item:setCondition(0)\n\
             return item:getFullType(), item:getScratchDefense(), item:getActualWeight(),\n\
             item:hasTag('base:spiked'), item == again, instanceof(item, 'InventoryItem'),\n\
             item:isBroken(), item:getCurrentCondition()",
        );
        assert_eq!(pz_kahlua::exec::java_value_of(&r[0]), "Base.Tshirt");
        assert!(matches!(r[1], Value::Num(n) if n == 0.0));
        assert!(matches!(r[2], Value::Num(n) if n == 0.5));
        assert!(matches!(r[3], Value::Bool(true)));
        assert!(matches!(r[4], Value::Bool(true)));
        assert!(matches!(r[5], Value::Bool(true)));
        assert!(matches!(r[6], Value::Bool(true)));
        assert_eq!(item.borrow().condition, 0);
    }

    #[test]
    fn ammo_type_from_lua() {
        let mut thread = item_thread();
        let ammo = Rc::new(pz_scripts::registry::RegistryKey {
            location: pz_scripts::registry::ResourceLocation::of("base:bullets_9mm").unwrap(),
            name: "BULLETS_9MM".into(),
            item_key: Some("Base.Bullets9mm".into()),
        });
        let gun = make(ItemClass::Weapon, "Pistol", |t| t.ammo_type = Some(ammo.clone()));
        let bat = make(ItemClass::Weapon, "Bat", |_| {});
        thread.globals().set_str("gun", item_value(&gun));
        thread.globals().set_str("bat", item_value(&bat));
        let r = run(&mut thread, "return gun:getAmmoType(), bat:getAmmoType(), gun:getAmmoType() == gun:getAmmoType()");
        let key = crate::bind_registry::key_value(crate::bind_registry::AMMO_TYPE_CLASS, Some(&ammo));
        assert!(matches!((&r[0], &key), (Value::Object(a), Value::Object(b)) if Rc::ptr_eq(a, b)));
        assert!(r[1].is_nil() && r[2].truthy());
    }

    #[test]
    fn world_static_model_from_lua() {
        let mut thread = item_thread();
        let gun = make(ItemClass::Weapon, "Pistol", |t| t.world_static_model = Some("PistolGround".into()));
        let indexed = make(ItemClass::Normal, "Mug", |t| t.world_static_model = Some("MugGround".into()));
        {
            let mut m = indexed.borrow_mut();
            m.world_static_models_by_index = Some(Rc::new(vec!["MugA".into(), "MugB".into()]));
            m.model_index = 1;
        }
        let plain = make(ItemClass::Normal, "Rock", |_| {});
        for (name, item) in [("gun", &gun), ("mug", &indexed), ("rock", &plain)] {
            thread.globals().set_str(name, item_value(item));
        }
        let r = run(
            &mut thread,
            "local before = gun:getWorldStaticItem()\n\
             gun:getModData().worldStaticModel = 'PistolOverride'\n\
             return before, gun:getWorldStaticModel(), mug:getWorldStaticItem(), rock:getWorldStaticItem()",
        );
        let shown: Vec<String> = r.iter().map(pz_kahlua::exec::java_value_of).collect();
        assert_eq!(shown[..3], ["PistolGround", "PistolOverride", "MugB"], "{shown:?}");
        assert!(r[3].is_nil(), "{shown:?}");
    }

    /// `ISInventoryPane.updateTooltip` calls `Key.setHighlightDoors` for
    /// whatever item is under the mouse, or nil.
    #[test]
    fn key_set_highlight_doors() {
        let mut thread = item_thread();
        let bat = make(ItemClass::Normal, "Bat", |_| {});
        let key = make(ItemClass::Key, "Key1", |_| {});
        let padlock = make(ItemClass::Key, "Padlock", |t| t.padlock = true);
        for (name, item) in [("bat", &bat), ("key", &key), ("padlock", &padlock)] {
            thread.globals().set_str(name, item_value(item));
        }
        run(&mut thread, "Key.setHighlightDoors(0, nil) Key.setHighlightDoors(1, bat) Key.setHighlightDoors(3, padlock)");
        let globals = thread.globals().clone();
        let f = |src: &str| pz_kahlua::stdlib::load_string(src, Some("test"), globals.clone()).unwrap();
        let err = |t: &mut Thread, src: &str| match t.pcall(&f(src), &[]) {
            Err((e, _)) => pz_kahlua::exec::java_value_of(&e),
            Ok(_) => String::new(),
        };
        assert!(err(&mut thread, "Key.setHighlightDoors(0, key)").contains("Key.setHighlightDoors"));
        assert!(err(&mut thread, "Key.setHighlightDoors(4, nil)").starts_with("Index 4 out of bounds for length 4"));
    }

    /// `ISEquippedItem.render` tints the hand icons with `getR/G/B/A`.
    #[test]
    fn item_tint_components() {
        let mut thread = item_thread();
        let item = make(ItemClass::Normal, "Bat", |_| {});
        item.borrow_mut().col = [0.25, 0.5, 0.75, 0.125];
        thread.globals().set_str("item", item_value(&item));
        let r = run(&mut thread, "return item:getR(), item:getG(), item:getB(), item:getA()");
        let n: Vec<f64> = r.iter().map(|v| match v { Value::Num(n) => *n, _ => f64::NAN }).collect();
        assert_eq!(n, [0.25, 0.5, 0.75, 0.125]);
    }

    #[test]
    fn item_heat_and_job_progress_for_the_inventory_pane() {
        let mut thread = item_thread();
        let item = make(ItemClass::Normal, "Apple", |_| {});
        thread.globals().set_str("item", item_value(&item));
        // ISInventoryPane:renderdetails reads these for every row.
        let r = run(
            &mut thread,
            "local a, b, c, d = item:getItemHeat(), item:getInvHeat(), item:getJobDelta(), item:getJobType()\n\
             item:setItemHeat(1.5) item:setJobDelta(0.25) item:setJobType('Eating')\n\
             return a, b, c, d, item:getItemHeat(), item:getInvHeat(), item:getJobDelta(), item:getJobType()",
        );
        let n = |v: &Value| v.as_num().unwrap();
        assert_eq!((n(&r[0]), n(&r[1]), n(&r[2])), (1.0, 0.0, 0.0));
        assert!(r[3].is_nil());
        assert_eq!((n(&r[4]), n(&r[5]), n(&r[6])), (1.5, -0.5, 0.25));
        assert_eq!(pz_kahlua::exec::java_value_of(&r[7]), "Eating");
        // setItemHeat clamps to [0, 3].
        run(&mut thread, "item:setItemHeat(9)");
        assert_eq!(item.borrow().item_heat, 3.0);
    }

    #[test]
    fn favourite_recipe_input_is_false_without_recipes() {
        let mut thread = item_thread();
        let item = make(ItemClass::Normal, "Apple", |_| {});
        thread.globals().set_str("item", item_value(&item));
        // No script item, or a script used in no recipe: false whatever
        // the player is.
        let r = run(&mut thread, "return item:isFavouriteRecipeInput(nil), item:isFavouriteRecipeInput({})");
        assert!(matches!((&r[0], &r[1]), (Value::Bool(false), Value::Bool(false))));
    }

    /// A Lua thread with the item bindings.
    fn item_thread() -> Thread {
        let mut thread = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut thread, None).unwrap();
        crate::bind_java_util::register(&mut thread);
        crate::bind_globals::register(&mut thread);
        register(&mut thread);
        thread
    }

    fn make(class: ItemClass, name: &str, edit: impl FnOnce(&mut ItemTemplate)) -> ItemRef {
        let mut t = ItemTemplate::new(class, "Base", name);
        t.display_name = name.into();
        edit(&mut t);
        Rc::new(RefCell::new(InventoryItem::create(Rc::new(t), 1)))
    }

    #[test]
    fn inventory_classification_uses_live_instance_type_and_category_override() {
        use crate::bind_registry::{key_value, ITEM_TAG_CLASS, ITEM_TYPE_CLASS};
        use pz_scripts::registry::{RegistryKey, ResourceLocation};
        let key = |name: &str| {
            Rc::new(RegistryKey {
                location: ResourceLocation::of(name).unwrap(),
                name: name.into(),
                item_key: None,
            })
        };
        let container = key("test:container");
        let other = key("test:normal");
        // Equal spelling does not make two separately allocated Java
        // registry objects identical to the itemType field.
        let duplicate = key("test:container");
        let mut thread = item_thread();
        for (name, value) in [
            (
                "containerType",
                key_value(ITEM_TYPE_CLASS, Some(&container)),
            ),
            ("otherType", key_value(ITEM_TYPE_CLASS, Some(&other))),
            (
                "duplicateType",
                key_value(ITEM_TYPE_CLASS, Some(&duplicate)),
            ),
            (
                "wrongKind",
                key_value(ITEM_TAG_CLASS, Some(&key("test:tag"))),
            ),
        ] {
            thread.globals().set_str(name, value);
        }
        let item = make(ItemClass::Container, "AuthoredBag", |t| {
            t.item_type = Some(container.clone())
        });
        thread.globals().set_str("item", item_value(&item));
        let values = run(&mut thread, r#"
            return item:getCategory() == "Container",
                item:getItemType() == containerType,
                item:isItemType(containerType), not item:isItemType(otherType),
                not item:isItemType(duplicateType), not item:isItemType(nil)
        "#,
        );
        assert_eq!(values.len(), 6);
        assert!(values.iter().all(|v| matches!(v, Value::Bool(true))));
        let values = run(&mut thread, r#"
            item:setItemType(otherType)
            return item:getItemType() == otherType, item:isItemType(otherType),
                not item:isItemType(containerType), item:getCategory() == "Container"
        "#,
        );
        assert!(values.iter().all(|v| matches!(v, Value::Bool(true))));
        item.borrow_mut().main_category = Some("Custom category".into());
        assert_eq!(run(&mut thread, "return item:getCategory()")[0].as_str(), Some("Custom category"));
        item.borrow_mut().main_category = Some(String::new());
        assert_eq!(run(&mut thread, "return item:getCategory()")[0].as_str(), Some(""));
        item.borrow_mut().main_category = None;
        assert_eq!(run(&mut thread, "return item:getCategory()")[0].as_str(), Some("Container"));
        run(&mut thread, "item:setItemType(nil)");
        let nil = run(&mut thread, "return item:getItemType()");
        assert_eq!(nil.len(), 1);
        assert!(nil[0].is_nil());
        assert!(matches!(run(&mut thread, "return item:isItemType(nil)")[0], Value::Bool(true)));
        let rejected = run(&mut thread, r#"
            local first = pcall(function() item:setItemType(wrongKind) end)
            local second, message = pcall(function() item:isItemType('test:normal') end)
            return first, second, message
        "#,
        );
        assert_eq!(rejected.len(), 3);
        assert!(matches!(rejected[0], Value::Bool(false)));
        assert!(matches!(rejected[1], Value::Bool(false)));
        assert!(pz_kahlua::exec::java_value_of(&rejected[2]).contains("ClassCastException"));
        assert!(item.borrow().item_type.is_none(), "invalid type changed the field");
        let animal = make(ItemClass::Animal, "AuthoredAnimal", |_| {});
        animal.borrow_mut().main_category = Some("Custom category".into());
        thread.globals().set_str("animal", item_value(&animal));
        assert_eq!(run(&mut thread, "return animal:getCategory()")[0].as_str(), Some("Animal"));
    }

    fn num(v: &Value) -> f64 {
        match v {
            Value::Num(n) => *n,
            other => panic!("not a number: {}", pz_kahlua::exec::java_value_of(other)),
        }
    }

    #[test]
    fn initialise_item_marks_actual_owner_before_protected_creation_callback_once() {
        let mut thread = item_thread();
        let script = Rc::new(RefCell::new(pz_scripts::objects::items::Item::new()));
        script.borrow_mut().lua_create = Some("Fixture.Create".into());
        let item = make(ItemClass::Normal, "InitialiseFixture", |t| {
            t.script = Some(pz_inventory::template::ScriptItemRef(script));
        });
        let weak = Rc::downgrade(&item);
        crate::expose::global(&mut thread, "checkActualOwner", move |call| {
            let actual = weak.upgrade().unwrap();
            assert!(Rc::ptr_eq(&actual, &item_arg(call, 0)?));
            assert!(actual.borrow().is_initialised);
            // Reentrant initialization sees the already-published flag.
            initialise_item(call.thread, &actual);
            Ok(call.push(Value::Bool(true)))
        });
        run(&mut thread, r#"
            Fixture = {}
            calls = 0
            function Fixture.Create(item)
                calls = calls + 1
                checkActualOwner(item)
                item:setName('created')
                error('protected fixture failure')
            end
        "#,
        );
        initialise_item(&mut thread, &item);
        initialise_item(&mut thread, &item);
        assert!(item.borrow().is_initialised);
        assert_eq!(run(&mut thread, "return calls")[0].as_num(), Some(1.0));
        assert_eq!(item.borrow().name, "created");
    }

    #[test]
    fn hidden_query_reads_retained_live_script_instead_of_type_lookup() {
        let mut thread = item_thread();
        let script = Rc::new(RefCell::new(pz_scripts::objects::items::Item::new()));
        let first = make(ItemClass::Normal, "SameType", |t| {
            t.script = Some(pz_inventory::template::ScriptItemRef(script.clone()));
        });
        let other_script = Rc::new(RefCell::new(pz_scripts::objects::items::Item::new()));
        other_script.borrow_mut().hidden = true;
        let second = make(ItemClass::Normal, "SameType", |t| {
            t.script = Some(pz_inventory::template::ScriptItemRef(other_script));
        });
        let missing_script = make(ItemClass::Normal, "MissingScript", |_| {});
        thread.globals().set_str("first", item_value(&first));
        thread.globals().set_str("second", item_value(&second));
        thread.globals().set_str("missing", item_value(&missing_script));
        let values = run(&mut thread, "return first:isHidden(), second:isHidden()");
        assert!(matches!(values.as_slice(), [Value::Bool(false), Value::Bool(true)]));
        script.borrow_mut().hidden = true;
        assert!(matches!(run(&mut thread, "return first:isHidden()")[0], Value::Bool(true)));
        script.borrow_mut().hidden = false;
        assert!(matches!(run(&mut thread, "return first:isHidden()")[0], Value::Bool(false)));
        let values = run(&mut thread, r#"
            local ok, message = pcall(function() return missing:isHidden() end)
            return ok, message
        "#,
        );
        assert!(matches!(values[0], Value::Bool(false)));
        assert!(pz_kahlua::exec::java_value_of(&values[1]).contains("NullPointerException"));
    }

    /// `DrainableComboItem.setUsedDelta(d)` is `setCurrentUsesFloat(d)`
    /// (uses, not `Clothing`'s mod-data filter level), and `isFullUses`
    /// compares the uses with `getMaxUses()`.
    #[test]
    fn battery_set_used_delta_sets_uses() {
        let mut t = item_thread();
        let battery = make(ItemClass::Drainable, "Battery", |t| t.use_delta = 0.1);
        battery.borrow_mut().uses = 10;
        t.globals().set_str("item", item_value(&battery));
        let r = run(
            &mut t,
            "local full = item:isFullUses()\n\
             item:setUsedDelta(0.37)\n\
             return full, item:getCurrentUses(), item:getCurrentUsesFloat(), item:isFullUses(),\n\
             item:getUseDelta(), item.getUsedDelta == nil, item.getDeviceData == nil",
        );
        assert!(matches!(r[0], Value::Bool(true)));
        assert_eq!(num(&r[1]), 4.0);
        assert_eq!(num(&r[2]) as f32, 4.0 * 0.1f32);
        assert!(matches!(r[3], Value::Bool(false)));
        assert_eq!(num(&r[4]) as f32, 0.1);
        assert!(matches!(r[5], Value::Bool(true)));
        assert!(matches!(r[6], Value::Bool(true)));
        assert!(battery.borrow().mod_data_slot().is_none(), "no usedDelta mod data");
    }

    /// A gas can's `setCurrentUsesFloat` / `setUsedDelta` run the
    /// drainable `updateWeight` (`WeightEmpty`).
    #[test]
    fn gas_can_set_current_uses_float_updates_weight() {
        let mut t = item_thread();
        let can = make(ItemClass::Drainable, "PetrolCan", |t| {
            t.use_delta = 0.125;
            t.actual_weight = 5.0;
            t.weight_empty = 1.0;
        });
        t.globals().set_str("item", item_value(&can));
        let r = run(
            &mut t,
            "item:setCurrentUsesFloat(0.5)\n\
             local a, w = item:getCurrentUses(), item:getActualWeight()\n\
             item:setUsedDelta(2)\n\
             return a, w, item:getCurrentUses(), item:getActualWeight(), item:isCustomWeight()",
        );
        assert_eq!(num(&r[0]), 4.0);
        assert_eq!(num(&r[1]) as f32, 3.0);
        assert_eq!(num(&r[2]), 8.0);
        assert_eq!(num(&r[3]) as f32, 5.0);
        assert!(matches!(r[4], Value::Bool(true)));
    }

    /// `WeaponPart` has its own `useDelta` for its uses methods, but
    /// `getUseDelta` is `InventoryItem`'s (0.03125).
    #[test]
    fn weapon_part_uses_its_own_use_delta() {
        let mut t = item_thread();
        let part = make(ItemClass::WeaponPart, "GunLight", |t| t.use_delta = 0.25);
        part.borrow_mut().uses = 4;
        t.globals().set_str("item", item_value(&part));
        let r = run(
            &mut t,
            "local before = item:getCurrentUsesFloat()\n\
             item:setUsedDelta(0.5)\n\
             return before, item:getCurrentUses(), item:getCurrentUsesFloat(), item:getMaxUses(),\n\
             item:getUseDelta(), item.getUsedDelta == nil",
        );
        assert_eq!(num(&r[0]), 1.0);
        assert_eq!(num(&r[1]), 2.0);
        assert_eq!(num(&r[2]), 0.5);
        assert_eq!(num(&r[3]), 4.0);
        assert_eq!(num(&r[4]) as f32, 0.03125);
        assert!(matches!(r[5], Value::Bool(true)));
    }

    /// `Clothing.setUsedDelta` keeps the filter level in the mod data
    /// (clamped at 0) and leaves the uses; `getUseDelta` is the script's.
    #[test]
    fn clothing_set_used_delta_is_mod_data() {
        let mut t = item_thread();
        let mask = make(ItemClass::Clothing, "Hat_GasMask", |t| t.use_delta = 0.2);
        let uses = mask.borrow().uses;
        t.globals().set_str("item", item_value(&mask));
        let r = run(
            &mut t,
            "item:setUsedDelta(0.75)\n\
             local a = item:getUsedDelta()\n\
             item:setUsedDelta(-2)\n\
             return a, item:getUsedDelta(), item:getCurrentUses(), item:getUseDelta()",
        );
        assert_eq!(num(&r[0]), 0.75);
        assert_eq!(num(&r[1]), 0.0);
        assert_eq!(num(&r[2]), uses as f64);
        assert_eq!(num(&r[3]) as f32, 0.2);
    }

    /// A plain item has no `setUsedDelta` or `getDeviceData`, and
    /// `InventoryItem.setCurrentUsesFloat` divides by
    /// `InventoryItem.useDelta`, not the script's.
    #[test]
    fn combo_item_uses_the_base_use_delta() {
        let mut t = item_thread();
        let item = make(ItemClass::Normal, "Tire", |t| t.use_delta = 0.5);
        t.globals().set_str("item", item_value(&item));
        let r = run(
            &mut t,
            "item:setCurrentUsesFloat(0.5)\n\
             return item.setUsedDelta == nil, item.getDeviceData == nil, item:getCurrentUses(),\n\
             item:getUseDelta(), item:getCurrentUsesFloat()",
        );
        assert!(matches!(r[0], Value::Bool(true)));
        assert!(matches!(r[1], Value::Bool(true)));
        assert_eq!(num(&r[2]), 16.0);
        assert_eq!(num(&r[3]) as f32, 0.03125);
        assert_eq!(num(&r[4]), 16.0);
    }

    /// `Radio.getCurrentUsesFloat` is the device power, and only a radio
    /// has `getDeviceData`.
    #[test]
    fn radio_uses_float_is_device_power() {
        let mut t = item_thread();
        let radio = make(ItemClass::Radio, "RadioRed", |_| {});
        if let ItemKind::Radio(_, d) = &mut radio.borrow_mut().kind {
            d.power_delta = 0.625;
        }
        t.globals().set_str("item", item_value(&radio));
        let r = run(
            &mut t,
            "return item:getCurrentUsesFloat(), item:getDeviceData() ~= nil",
        );
        assert_eq!(num(&r[0]), 0.625);
        assert!(matches!(r[1], Value::Bool(true)));
    }

    /// `getName` dispatches per class: the broken prefix for a plain item,
    /// food state for food; `getDisplayName` stays the name field.
    #[test]
    fn get_name_dispatches_per_class() {
        let mut t = item_thread();
        let plain = make(ItemClass::Normal, "Plank", |_| {});
        let food = make(ItemClass::Food, "Apple", |t| t.days_fresh = 5);
        t.globals().set_str("plain", item_value(&plain));
        t.globals().set_str("food", item_value(&food));
        let r = run(
            &mut t,
            "local a = plain:getName()\n\
             plain:setCondition(0)\n\
             return a, plain:getName(), plain:getDisplayName(), food:getName(), food:getDisplayName()",
        );
        let s = |v: &Value| pz_kahlua::exec::java_value_of(v);
        assert_eq!(s(&r[0]), "Plank");
        // Without a translator `getText` gives the key.
        assert_eq!(s(&r[1]), "IGUI_ClothingNaming");
        assert_eq!(s(&r[2]), "Plank");
        assert_eq!(s(&r[3]), "IGUI_FoodNaming");
        assert_eq!(s(&r[4]), "Apple");
    }

    /// `HandWeapon.setActivated` switches its light part too.
    #[test]
    fn weapon_set_activated_switches_its_light() {
        let mut t = item_thread();
        let gun = make(ItemClass::Weapon, "Pistol", |_| {});
        let mut light = InventoryItem::create(
            Rc::new({
                let mut t = ItemTemplate::new(ItemClass::WeaponPart, "Base", "GunLight");
                t.torch_cone = true;
                t
            }),
            1,
        );
        light.torch_cone = true;
        if let ItemKind::Weapon(w) = &mut gun.borrow_mut().kind {
            w.attachments.push(light);
        }
        t.globals().set_str("item", item_value(&gun));
        run(&mut t, "item:setActivated(true)");
        let g = gun.borrow();
        let ItemKind::Weapon(w) = &g.kind else {
            unreachable!()
        };
        assert!(g.activated && w.attachments[0].activated);
    }

    /// `Food.getBoredomChange` / `getUnhappyChange` add the state
    /// penalties one at a time, so a `-0.0` change stays `-0.0`.
    #[test]
    fn food_negative_zero_changes_stay_negative() {
        let mut t = item_thread();
        let food = make(ItemClass::Food, "Gum", |_| {});
        if let ItemKind::Food(f) = &mut food.borrow_mut().kind {
            f.boredom_change = -0.0;
            f.unhappy_change = -0.0;
        }
        t.globals().set_str("item", item_value(&food));
        let r = run(
            &mut t,
            "return item:getBoredomChange(), item:getUnhappyChange()",
        );
        assert!(num(&r[0]) == 0.0 && num(&r[0]).is_sign_negative());
        assert!(num(&r[1]) == 0.0 && num(&r[1]).is_sign_negative());
    }

    #[test]
    fn fish_on_create_calls_are_bound() {
        let mut t = item_thread();
        let fish = make(ItemClass::Food, "FlatheadCatfish", |_| {});
        let small = make(ItemClass::Food, "BaitFish", |_| {});
        let other = make(ItemClass::Normal, "Rope", |_| {});
        t.globals().set_str("fish", item_value(&fish));
        t.globals().set_str("small", item_value(&small));
        t.globals().set_str("other", item_value(&other));
        let r = run(
            &mut t,
            "fish:setCalories(10) fish:setLipids(2) fish:setCarbohydrates(3) fish:setProteins(4)
             fish:setBaseHunger(-0.25) fish:setHungChange(fish:getBaseHunger())
             fish:setWorldScale(0.5) fish:setActualWeight(3) fish:setCustomWeight(true)
             small:setActualWeight(0.5) small:setCustomWeight(true)
             fish:setTooltip('Tooltip_Fishing_TooSmallForSlicing')
             return fish:getCalories(), fish:getLipids(), fish:getCarbohydrates(), fish:getProteins(),
                 fish:getHungChange(), fish:getModData().Tooltip,
                 RecipeCodeOnTest.cutFish(fish, nil), RecipeCodeOnTest.cutFish(small, nil),
                 RecipeCodeOnTest.cutFish(other, nil), RecipeCodeOnTest.cutFish(nil, nil)",
        );
        let nums: Vec<f64> = r[..5].iter().map(num).collect();
        assert_eq!(nums, [10.0, 2.0, 3.0, 4.0, -0.25]);
        assert_eq!(pz_kahlua::exec::java_value_of(&r[5]), "Tooltip_Fishing_TooSmallForSlicing");
        assert_eq!(fish.borrow().world_scale, 0.5);
        let cut: Vec<bool> = r[6..].iter().map(|v| matches!(v, Value::Bool(true))).collect();
        assert_eq!(cut, [true, false, true, true]);
    }

    #[test]
    fn item_rotation_attachment_age_and_light_methods() {
        let mut t = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_java_util::register(&mut t);
        crate::bind_globals::register(&mut t);
        register(&mut t);
        let torch = make(ItemClass::Normal, "Torch", |tpl| {
            tpl.light_distance = 10;
            tpl.light_strength = 0.9;
            tpl.torch_cone = true;
            tpl.torch_dot = 0.65;
        });
        let food = make(ItemClass::Food, "Apple", |_| {});
        t.globals().set_str("it", item_value(&torch));
        t.globals().set_str("food", item_value(&food));
        let r = run(
            &mut t,
            "food:setAge(4.5)
             it:setWorldZRotation(90.0)
             it:setAttachedSlot(2)
             it:setAttachedSlotType('Belt')
             it:setAttachedToModel('BeltLeft')
             it:playActivateDeactivateSound()
             it:syncItemFields()
             return food:getAge(), it:getWorldZRotation(), it:getAttachedSlot(),
                 it:getAttachedSlotType(), it:getAttachedToModel(),
                 it:isHumanCorpse(), it:canEmitLight(), it:getLightStrength(),
                 it:getLightDistance(), it:isTorchCone(), it:getTorchDot()",
        );
        assert_eq!(num(&r[0]), 4.5);
        assert_eq!(num(&r[1]), 90.0);
        assert_eq!(num(&r[2]), 2.0);
        assert_eq!(r[3].as_str(), Some("Belt"));
        assert_eq!(r[4].as_str(), Some("BeltLeft"));
        assert!(!r[5].truthy());
        assert!(r[6].truthy());
        assert!((num(&r[7]) - 0.9).abs() < 1e-5);
        assert_eq!(num(&r[8]), 10.0);
        assert!(r[9].truthy());
        assert!((num(&r[10]) - 0.65).abs() < 1e-5);
    }
}
