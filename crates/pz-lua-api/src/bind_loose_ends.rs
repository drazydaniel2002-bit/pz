//! Members that the game's timed actions and windows call and no other
//! module had: car battery chargers, the shore for the fishing rod, what a
//! lamp or a radio takes along when it is carried, the lid of a barrel, the
//! window of a piece of furniture.
//!
//! The public API gives the signatures. What the numbers are based on is
//! said where there is one.

use crate::bind_items::{item_arg, item_value, ItemRef};
use crate::bind_world_object::{borrowed, object_from_value, runtime_error};
use crate::expose::{expose_class, int_arg, str_arg, this};
use crate::item_tooltip::chr::call_or;
use pz_inventory::item::{ItemKind, MoveableLight};
use pz_kahlua::{LuaError, LuaObject, LuaResult, NativeCall, Thread, Value};
use pz_scripts::objects::entity::components::ui::UiConfigScript;
use pz_scripts::objects::entity::{ComponentType, GameEntityScript};
use pz_world::objects::{IsoCarBatteryCharger, IsoLightSwitch, IsoObject, IsoSpriteInstance, ObjectKind};
use pz_world::save::items::ItemBlob;
use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

mod benches;
mod map_things;
pub(crate) use benches::{bench_makes, part_value};

const OBJECT: &str = "zombie.iso.IsoObject";
const SQUARE: &str = "zombie.iso.IsoGridSquare";

fn num(v: f32) -> Value {
    Value::Num(f64::from(v))
}

/// `this` as an object of the map.
fn object<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoObject) -> R) -> LuaResult<R> {
    let this = c.arg(0);
    let object = object_from_value(&this).ok_or_else(|| LuaError::runtime("expected IsoObject receiver"))?;
    let mut object = object.object.try_borrow_mut().map_err(|_| borrowed("IsoObject"))?;
    Ok(f(&mut object))
}

/// Has the square drawn again, and saved, after a change to its object.
fn touched(c: &mut NativeCall<'_>) -> LuaResult<()> {
    let this = c.arg(0);
    call_or(c.thread, &this, "invalidateRenderChunkLevel", &[Value::Num(2048.0)], Value::Nil)?;
    Ok(())
}

// ---- the car battery charger ----

fn charger<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoCarBatteryCharger) -> R) -> LuaResult<R> {
    object(c, |o| match &mut o.kind {
        ObjectKind::CarBatteryCharger(ch) => Ok(f(ch)),
        _ => Err(LuaError::runtime("expected IsoCarBatteryCharger")),
    })?
}

fn item_of(saved: Option<&ItemBlob>) -> Value {
    match saved {
        Some(ItemBlob::Item(item)) => item_value(&Rc::new(RefCell::new(pz_inventory::InventoryItem::clone(item)))),
        _ => Value::Nil,
    }
}

fn saved_of(c: &NativeCall<'_>, i: usize) -> LuaResult<Option<ItemBlob>> {
    if c.arg(i).is_nil() {
        return Ok(None);
    }
    let item = item_arg(c, i)?;
    let item = item.try_borrow().map_err(|_| borrowed("InventoryItem"))?;
    Ok(Some(ItemBlob::Item(Box::new(pz_inventory::InventoryItem::clone(&item)))))
}

fn age_hours(t: &mut Thread) -> LuaResult<f32> {
    let get = t.globals().get_str("getGameTime");
    if get.is_nil() {
        return Ok(0.0);
    }
    let time = t.call1(&get, &[])?;
    Ok(call_or(t, &time, "getWorldAgeHours", &[], Value::Num(0.0))?.as_num().unwrap_or(0.0) as f32)
}

/// The charge the battery took since the last look: `chargeRate` of a full
/// one per hour while it is on and has power.
fn charge(c: &mut NativeCall<'_>) -> LuaResult<()> {
    let this = c.arg(0);
    let now = age_hours(c.thread)?;
    let square = call_or(c.thread, &this, "getSquare", &[], Value::Nil)?;
    let power = call_or(c.thread, &square, "haveElectricity", &[], Value::Bool(false))?.truthy();
    let gain = charger(c, |ch| {
        let since = if ch.last_update < 0.0 { now } else { ch.last_update };
        ch.last_update = now;
        if ch.activated && power { ch.charge_rate * (now - since).max(0.0) } else { 0.0 }
    })?;
    if gain <= 0.0 {
        return Ok(());
    }
    let battery = charger(c, |ch| item_of(ch.battery.as_ref()))?;
    if battery.is_nil() {
        return Ok(());
    }
    let full = call_or(c.thread, &battery, "getCurrentUsesFloat", &[], Value::Num(1.0))?.as_num().unwrap_or(1.0);
    let charged = (full + f64::from(gain)).min(1.0);
    call_or(c.thread, &battery, "setUsedDelta", &[Value::Num(charged)], Value::Nil)?;
    let Value::Object(o) = &battery else { return Ok(()) };
    let Some(item) = o.as_any().downcast_ref::<crate::bind_items::LuaInventoryItem>() else { return Ok(()) };
    let item = pz_inventory::InventoryItem::clone(&item.item.borrow());
    charger(c, |ch| ch.battery = Some(ItemBlob::Item(Box::new(item))))
}

fn car_battery_charger(t: &mut Thread) {
    let b = &expose_class(t, "zombie.iso.objects.IsoCarBatteryCharger", None);
    b.method("getBattery", |c| {
        charge(c)?;
        let v = charger(c, |ch| item_of(ch.battery.as_ref()))?;
        Ok(c.push(v))
    });
    b.method("getItem", |c| {
        let v = charger(c, |ch| item_of(ch.item.as_ref()))?;
        Ok(c.push(v))
    });
    b.method("setBattery", |c| {
        let battery = saved_of(c, 1)?;
        let now = age_hours(c.thread)?;
        charger(c, |ch| {
            ch.battery = battery;
            ch.last_update = now;
        })?;
        touched(c)?;
        Ok(0)
    });
}

// ---- the shore ----

/// `IsoWaterGeometry` of a square.
struct Water {
    at: (i32, i32),
    water: bool,
    shore: bool,
}

impl LuaObject for Water {
    fn class_name(&self) -> &str {
        "zombie.iso.IsoWaterGeometry"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn water(t: &mut Thread) {
    let b = &expose_class(t, "zombie.iso.IsoWaterGeometry", None);
    for (name, get) in [
        ("hasWater", (|w| w.water) as fn(&Water) -> bool),
        ("isActualShore", |w| w.shore),
        ("isbShore", |w| w.shore),
        ("isShore", |w| w.shore),
        ("isValid", |w| w.water || w.shore),
    ] {
        b.method(name, move |c| {
            let v = this::<Water>(c)?.as_any().downcast_ref::<Water>().is_some_and(get);
            Ok(c.push(v))
        });
    }
    // The flow at the first corner of the square: its angle and its speed.
    for (name, speed) in [("getFlow", false), ("getSpeed", true)] {
        b.method(name, move |c| {
            let at = this::<Water>(c)?.as_any().downcast_ref::<Water>().map_or((0, 0), |w| w.at);
            let flow = crate::bind_world::lua_world::shared_water_flow();
            let flow = flow.try_borrow().map_err(|_| borrowed("IsoWaterFlow"))?;
            let (angle, fast) = flow.get_flow(at.0, at.1, 0, 0, |_, _| true);
            Ok(c.push(num(if speed { fast } else { angle })))
        });
    }
    // `getWater()`: water, or the natural ground beside it; else nothing.
    let b = &expose_class(t, SQUARE, None);
    b.method("getWater", |c| {
        let this = c.arg(0);
        let mut at = [0.0; 3];
        for (v, get) in at.iter_mut().zip(["getX", "getY", "getZ"]) {
            *v = call_or(c.thread, &this, get, &[], Value::Num(0.0))?.as_num().unwrap_or(0.0);
        }
        let cell = call_or(c.thread, &this, "getCell", &[], Value::Nil)?;
        let wet = |t: &mut Thread, square: &Value| -> LuaResult<bool> {
            if square.is_nil() {
                return Ok(false);
            }
            let floor = call_or(t, square, "getFloor", &[], Value::Nil)?;
            let sprite = call_or(t, &floor, "getSprite", &[], Value::Nil)?;
            let props = call_or(t, &sprite, "getProperties", &[], Value::Nil)?;
            let Value::Table(flags) = t.globals().get_str("IsoFlagType") else { return Ok(false) };
            Ok(call_or(t, &props, "has", &[flags.get_str("water")], Value::Bool(false))?.truthy())
        };
        let water = wet(c.thread, &this)?;
        let mut shore = false;
        if !water {
            let floor = call_or(c.thread, &this, "getFloor", &[], Value::Nil)?;
            let sprite = call_or(c.thread, &floor, "getSprite", &[], Value::Nil)?;
            let name = call_or(c.thread, &sprite, "getName", &[], Value::Nil)?;
            if !name.as_str().is_some_and(|n| n.starts_with("blends_natural")) {
                return Ok(c.push(Value::Nil));
            }
            for (dx, dy) in pz_iso_render::water::WATER_NEIGHBOURS {
                let next = [Value::Num(at[0] + f64::from(dx)), Value::Num(at[1] + f64::from(dy)), Value::Num(at[2])];
                let next = call_or(c.thread, &cell, "getGridSquare", &next, Value::Nil)?;
                if wet(c.thread, &next)? {
                    shore = true;
                    break;
                }
            }
            if !shore {
                return Ok(c.push(Value::Nil));
            }
        }
        Ok(c.push(Value::Object(Rc::new(Water { at: (at[0] as i32, at[1] as i32), water, shore }))))
    });
}

// ---- what furniture takes along ----

fn lamp<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoLightSwitch) -> R) -> LuaResult<R> {
    object(c, |o| match &mut o.kind {
        ObjectKind::LightSwitch(l) => Ok(f(l)),
        _ => Err(LuaError::runtime("expected IsoLightSwitch")),
    })?
}

fn carried_light(item: &mut ItemKind) -> Option<&mut Option<MoveableLight>> {
    match item {
        ItemKind::Moveable(m) | ItemKind::Radio(m, _) => Some(&mut m.light),
        _ => None,
    }
}

fn carried(t: &mut Thread) {
    let b = &expose_class(t, "zombie.iso.objects.IsoLightSwitch", None);
    // `setCustomSettingsToItem(item)`, `getCustomSettingsFromItem(item)`:
    // the bulb, the battery and the colour of a lamp that can be changed.
    b.method("setCustomSettingsToItem", |c| {
        let light = lamp(c, |l| {
            l.can_be_modified.then(|| MoveableLight {
                use_battery: l.use_battery,
                has_battery: l.has_battery,
                bulb_item: l.bulb_item.clone(),
                power: l.power,
                delta: l.delta,
                r: l.primary_r,
                g: l.primary_g,
                b: l.primary_b,
            })
        })?;
        let item: ItemRef = item_arg(c, 1)?;
        let mut item = item.try_borrow_mut().map_err(|_| borrowed("InventoryItem"))?;
        if let (Some(light), Some(own)) = (light, carried_light(&mut item.kind)) {
            *own = Some(light);
        }
        Ok(0)
    });
    b.method("getCustomSettingsFromItem", |c| {
        let item: ItemRef = item_arg(c, 1)?;
        let light = {
            let mut item = item.try_borrow_mut().map_err(|_| borrowed("InventoryItem"))?;
            carried_light(&mut item.kind).and_then(|own| own.clone())
        };
        if let Some(light) = light {
            lamp(c, |l| {
                l.use_battery = light.use_battery;
                l.has_battery = light.has_battery;
                l.bulb_item = light.bulb_item;
                l.power = light.power;
                l.delta = light.delta;
                l.primary_r = light.r;
                l.primary_g = light.g;
                l.primary_b = light.b;
            })?;
        }
        Ok(0)
    });
    // `setDeviceData(data)`: a copy of the settings, not the same radio.
    let b = &expose_class(t, "zombie.inventory.types.Radio", None);
    b.method("setDeviceData", |c| {
        let data = device(&c.arg(1))?;
        let item: ItemRef = item_arg(c, 0)?;
        let mut item = item.try_borrow_mut().map_err(|_| borrowed("Radio"))?;
        if let (Some(data), ItemKind::Radio(_, own)) = (data, &mut item.kind) {
            **own = data;
        }
        Ok(0)
    });
    let b = &expose_class(t, "zombie.iso.objects.IsoWaveSignal", None);
    b.method("setDeviceData", |c| {
        let data = device(&c.arg(1))?;
        object(c, |o| {
            if let (Some(data), ObjectKind::Radio(own) | ObjectKind::Television(own)) = (data, &mut o.kind) {
                *own = data;
            }
        })?;
        Ok(0)
    });
    // `haveFuel()` of a lamp somebody built.
    let b = &expose_class(t, "zombie.iso.objects.IsoThumpable", None);
    b.method("haveFuel", |c| {
        let v = object(c, |o| matches!(&o.kind, ObjectKind::Thumpable(t) if t.have_fuel))?;
        Ok(c.push(v))
    });
    // `isSatChair()`: somebody sits on it.
    let b = &expose_class(t, OBJECT, None);
    b.method("isSatChair", |c| {
        let this = c.arg(0);
        for n in 0..4 {
            let get = c.thread.globals().get_str("getSpecificPlayer");
            if get.is_nil() {
                break;
            }
            let player = c.thread.call1(&get, &[Value::from(n)])?;
            if player.is_nil() {
                continue;
            }
            let seat = call_or(c.thread, &player, "getSitOnFurnitureObject", &[], Value::Nil)?;
            if let (Some(a), Some(b)) = (object_from_value(&seat), object_from_value(&this)) {
                if Rc::ptr_eq(&a.object, &b.object) {
                    return Ok(c.push(true));
                }
            }
        }
        Ok(c.push(false))
    });
    // `AttachExistingAnim(sprite, …)`: one more sprite over the object.
    b.method("AttachExistingAnim", |c| {
        let sprite = c.arg(1);
        let name = call_or(c.thread, &sprite, "getName", &[], Value::Nil)?;
        let Some(name) = name.as_str().map(str::to_owned) else { return Ok(0) };
        let index = {
            let sprites = crate::bind_sprites::manager()?;
            let sprites = sprites.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
            sprites.named_map.get(&*name).copied()
        };
        if let Some(index) = index {
            let mut sprite = IsoSpriteInstance::new(index);
            sprite.off_x = int_arg(c, 2) as f32;
            sprite.off_y = int_arg(c, 3) as f32;
            object(c, |o| o.attached_anim_sprite.get_or_insert_default().push(sprite))?;
            touched(c)?;
        }
        Ok(0)
    });
}

/// The settings of a radio or a television, whoever has it.
fn device(value: &Value) -> LuaResult<Option<pz_inventory::device::DeviceData>> {
    use crate::bind_radio::{DeviceOwner, LuaDeviceData};
    let Value::Object(o) = value else { return Ok(None) };
    let Some(data) = o.as_any().downcast_ref::<LuaDeviceData>() else { return Ok(None) };
    Ok(match &data.0 {
        DeviceOwner::Item(item) => {
            let item = item.try_borrow().map_err(|_| borrowed("Radio"))?;
            match &item.kind {
                ItemKind::Radio(_, data) => Some((**data).clone()),
                _ => None,
            }
        }
        DeviceOwner::Part(part) => part.st().device_data.clone(),
        DeviceOwner::World(device) => {
            let mut copy = None;
            device.with_device(&mut |data| copy = Some(data.clone()));
            copy
        }
    })
}

// ---- the window and the script of an entity ----

fn script_name(owner: &Value) -> LuaResult<Option<String>> {
    let Some(world) = object_from_value(owner) else { return Ok(None) };
    let body = world.object.try_borrow().map_err(|_| borrowed("script of a world object"))?;
    let kind = pz_entity::ComponentType::Script;
    let Some(script) = body.components.runtime().get_ref(kind).map_err(runtime_error)? else { return Ok(None) };
    let name = script.borrow().script_info().and_then(|i| i.original_script.clone());
    Ok(name)
}

fn script_of(owner: &Value) -> LuaResult<Option<Rc<RefCell<GameEntityScript>>>> {
    let Some(name) = script_name(owner)? else { return Ok(None) };
    Ok(crate::bind_registry::shared_script_manager().get::<GameEntityScript>(pz_scripts::ScriptType::Entity, &name))
}

/// The script as Lua sees it.
fn script_named(t: &mut Thread, name: &str) -> LuaResult<Value> {
    let get = t.globals().get_str("getScriptManager");
    let manager = t.call1(&get, &[])?;
    call_or(t, &manager, "getGameEntityScript", &[Value::str(name)], Value::Nil)
}

/// `UiConfig`.
struct UiConfig {
    enabled: bool,
    style: Option<String>,
    skin: Option<String>,
    owner: Value,
}

impl LuaObject for UiConfig {
    fn class_name(&self) -> &str {
        "zombie.entity.components.ui.UiConfig"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// `getComponent(ComponentType.UiConfig)`: null without the component.
pub(crate) fn ui_config_value(owner: &Value) -> LuaResult<Value> {
    let Some(script) = script_of(owner)? else { return Ok(Value::Nil) };
    let script = script.try_borrow().map_err(|_| borrowed("GameEntityScript"))?;
    let Some(ui) = script.component::<UiConfigScript>(ComponentType::UiConfig) else { return Ok(Value::Nil) };
    Ok(Value::Object(Rc::new(UiConfig {
        enabled: ui.is_ui_enabled(),
        style: ui.entity_style().map(str::to_owned),
        skin: ui.xui_skin_name().map(str::to_owned),
        owner: owner.clone(),
    })))
}

thread_local! {
    /// Who works at each piece of furniture (`GameEntity.usingPlayer`).
    static AT_WORK: RefCell<Vec<(Value, Value)>> = const { RefCell::new(Vec::new()) };
}

fn same(a: &Value, b: &Value) -> bool {
    match (object_from_value(a), object_from_value(b)) {
        (Some(a), Some(b)) => Rc::ptr_eq(&a.object, &b.object),
        _ => a.raw_equals(b),
    }
}

fn entities(t: &mut Thread) {
    let b = &expose_class(t, "zombie.entity.components.ui.UiConfig", Some("zombie.entity.Component"));
    fn on<R>(c: &NativeCall<'_>, f: impl FnOnce(&UiConfig) -> R) -> LuaResult<R> {
        let this = this::<UiConfig>(c)?;
        this.as_any().downcast_ref::<UiConfig>().map(f).ok_or_else(|| LuaError::runtime("expected UiConfig"))
    }
    b.method("isUiEnabled", |c| {
        let v = on(c, |u| u.enabled)?;
        Ok(c.push(v))
    });
    b.method("isValid", |c| Ok(c.push(true)));
    b.method("getGameEntity", |c| {
        let v = on(c, |u| u.owner.clone())?;
        Ok(c.push(v))
    });
    b.method("getEntityUiStyle", |c| {
        let (skin, style) = on(c, |u| (u.skin.clone(), u.style.clone()))?;
        Ok(c.push(crate::bind_xui::entity_style_named(skin.as_deref(), style.as_deref())))
    });
    b.method("getSkinOrDefault", |c| {
        let name = on(c, |u| u.skin.clone())?;
        let v = crate::bind_xui::skin_named(name.as_deref());
        Ok(c.push(v))
    });

    let b = &expose_class(t, crate::bind_items::GAME_ENTITY_CLASS, None);
    b.method("getEntityScript", |c| {
        let Some(name) = script_name(&c.arg(0))? else { return Ok(c.push(Value::Nil)) };
        let v = script_named(c.thread, &name)?;
        Ok(c.push(v))
    });
    b.method("getUsingPlayer", |c| {
        let this = c.arg(0);
        let v = AT_WORK.with(|w| w.borrow().iter().find(|(e, _)| same(e, &this)).map(|(_, p)| p.clone()));
        Ok(c.push(v.unwrap_or_default()))
    });
    b.method("isUsingPlayer", |c| {
        let (this, player) = (c.arg(0), c.arg(1));
        let v = AT_WORK.with(|w| w.borrow().iter().any(|(e, p)| same(e, &this) && p.raw_equals(&player)));
        Ok(c.push(v))
    });
    b.method("setUsingPlayer", |c| {
        let (this, player) = (c.arg(0), c.arg(1));
        AT_WORK.with(|w| {
            let mut w = w.borrow_mut();
            w.retain(|(e, _)| !same(e, &this));
            if !player.is_nil() {
                w.push((this, player));
            }
        });
        Ok(0)
    });

    // `addWorkstationEntity(script, sprite)`: the furniture of a script on
    // the square (the barrel with its lid, for the one without).
    let b = &expose_class(t, SQUARE, None);
    b.method("addWorkstationEntity", |c| {
        let (this, mut script, sprite) = (c.arg(0), c.arg(1), c.arg(2));
        if let Some(name) = str_arg(c, 1) {
            script = script_named(c.thread, &name)?;
        }
        if script.is_nil() {
            return Ok(c.push(Value::Nil));
        }
        let sprite = match call_or(c.thread, &sprite, "getName", &[], Value::Nil)? {
            Value::Nil => sprite,
            name => name,
        };
        let cell = call_or(c.thread, &this, "getCell", &[], Value::Nil)?;
        let globals = c.thread.globals().clone();
        let part = |class: &str, name: &str| match globals.get_str(class) {
            Value::Table(t) => t.get_str(name),
            _ => Value::Nil,
        };
        let new = part("IsoThumpable", "new");
        let built = c.thread.call1(&new, &[cell, this.clone(), sprite, Value::Bool(false)])?;
        let make = part("GameEntityFactory", "CreateIsoObjectEntity");
        c.thread.call1(&make, &[built.clone(), script, Value::Bool(true)])?;
        call_or(c.thread, &this, "AddSpecialObject", &[built.clone()], Value::Nil)?;
        Ok(c.push(built))
    });
}

// ---- the rest ----

fn others(t: &mut Thread) {
    let b = &expose_class(t, "zombie.inventory.types.Food", None);
    b.method("isRotten", |c| {
        let v = item_arg(c, 0)?.borrow().is_rotten();
        Ok(c.push(v))
    });
    // How fast it pours, as its script says.
    let b = &expose_class(t, crate::bind_fluid_container::FLUID_CONTAINER_CLASS, None);
    b.method("getTransferRate", |c| {
        let this = c.arg(0);
        let owner = call_or(c.thread, &this, "getOwner", &[], Value::Nil)?;
        let rate = match &owner {
            Value::Object(o) => o.as_any().downcast_ref::<crate::bind_items::LuaInventoryItem>().and_then(|i| {
                let item = i.item.try_borrow().ok()?;
                let script = item.template.script.as_ref()?.0.borrow();
                fluid_rate(&script.entity)
            }),
            _ => None,
        };
        let rate = match rate {
            Some(rate) => rate,
            None => script_of(&owner)?.and_then(|s| fluid_rate(&s.borrow())).unwrap_or(1.0),
        };
        Ok(c.push(num(rate)))
    });
    // The generator's window: litres of petrol in an hour.
    let b = &expose_class(t, "zombie.iso.objects.IsoGenerator", None);
    b.method("getBasePowerConsumptionString", |c| Ok(c.push(Value::str(&per_hour(0.02)))));
    b.method("getTotalPowerUsingString", |c| {
        let this = c.arg(0);
        let v = call_or(c.thread, &this, "getTotalPowerUsing", &[], Value::Num(0.0))?;
        Ok(c.push(Value::str(&per_hour(v.as_num().unwrap_or(0.0)))))
    });
    // `StopBurning()`.
    let b = &expose_class(t, "zombie.characters.IsoGameCharacter", None);
    b.method("StopBurning", |c| {
        let this = c.arg(0);
        call_or(c.thread, &this, "setOnFire", &[Value::Bool(false)], Value::Nil)?;
        Ok(0)
    });
    // `setFocusingUp()`, `setFocusingDown()`: the headlights' narrowness.
    let b = &expose_class(t, "zombie.vehicles.VehicleLight", None);
    b.method("canFocusingUp", |c| Ok(c.push(false)));
    b.method("canFocusingDown", |c| Ok(c.push(false)));
    b.method("setFocusingUp", |_| Ok(0));
    b.method("setFocusingDown", |_| Ok(0));
}

fn fluid_rate(script: &GameEntityScript) -> Option<f32> {
    use pz_scripts::objects::entity::components::fluids::FluidContainerScript;
    script.component::<FluidContainerScript>(ComponentType::FluidContainer).map(|f| f.transfer_rate())
}

fn per_hour(litres: f64) -> String {
    format!("{litres:.3} L/h")
}

pub(crate) fn register(t: &mut Thread) {
    car_battery_charger(t);
    water(t);
    carried(t);
    entities(t);
    benches::register(t);
    map_things::register(t);
    others(t);
}
