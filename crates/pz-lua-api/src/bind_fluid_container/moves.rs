//! Filling, pouring, drinking and asking what a `FluidContainer` holds, and
//! the small objects those give to Lua: a `FluidConsume` (what was drunk), a
//! `FluidSample` (a mixture without a container) and the fluid properties.

use super::*;
use crate::bind_character_sim::{character_value, chr_of, with_ctx, ISO_GAME_CHARACTER_CLASS};
use crate::bind_fluid_barricade_regions::{fluid_category, fluid_of_ref, fluid_ref_of};
use crate::expose::{bool_arg, int_arg, num_arg, str_arg, ClassBuilder};
use pz_entity::context::EntityContext;
use pz_entity::fluids::{FluidConsume, FluidInstance, FluidRef, SealedFluidProperties};
use pz_entity::{BasicContext, Component, FluidContainer, Lookup, RuntimeComponent};
use pz_scripts::objects::definitions::{FluidCategory, FluidType, PoisonEffect};

const CONSUME_CLASS: &str = "zombie.entity.components.fluids.FluidConsume";
const SAMPLE_CLASS: &str = "zombie.entity.components.fluids.FluidSample";
const PROPERTIES_CLASS: &str = "zombie.entity.components.fluids.SealedFluidProperties";
const POISON_CLASS: &str = "zombie.entity.components.fluids.PoisonEffect";

fn in_use() -> LuaError {
    LuaError::runtime("FluidContainer is in use")
}

fn with_entities<R>(f: impl FnOnce(&dyn EntityContext) -> R) -> R {
    let env = crate::bind_items::item_env();
    let fallback = BasicContext::default();
    f(env.entity().unwrap_or(&fallback))
}

/// `f` on the container as it is.
pub(crate) fn look<R>(component: &ComponentRef, f: impl FnOnce(&FluidContainer, &dyn EntityContext) -> R) -> LuaResult<R> {
    let body = component.try_borrow().map_err(|_| in_use())?;
    let fluid = body.fluid().ok_or_else(|| LuaError::runtime("not a FluidContainer"))?;
    Ok(with_entities(|ctx| f(fluid, ctx)))
}

/// `f` changes the container; then its owner (the bottle, the barrel) hears
/// about it.
pub(crate) fn change<R>(
    component: &ComponentRef,
    f: impl FnOnce(&mut FluidContainer, &dyn EntityContext) -> R,
) -> LuaResult<R> {
    let out = {
        let mut body = component.try_borrow_mut().map_err(|_| in_use())?;
        let fluid = body.fluid_mut().ok_or_else(|| LuaError::runtime("not a FluidContainer"))?;
        with_entities(|ctx| f(fluid, ctx))
    };
    amount(component)?;
    Ok(out)
}

/// `Transfer(source, target, amount, keepSource)`.
pub(crate) fn pour(from: &ComponentRef, to: &ComponentRef, litres: Option<f32>, keep: bool) -> LuaResult<f32> {
    if Rc::ptr_eq(from, to) {
        return Ok(0.0);
    }
    let moved = {
        let mut from = from.try_borrow_mut().map_err(|_| in_use())?;
        let mut to = to.try_borrow_mut().map_err(|_| in_use())?;
        let (Some(from), Some(to)) = (from.fluid_mut(), to.fluid_mut()) else { return Ok(0.0) };
        let litres = litres.unwrap_or_else(|| from.amount());
        with_entities(|ctx| from.pour_into(to, litres, keep, ctx))
    };
    amount(from)?;
    amount(to)?;
    Ok(moved)
}

/// A container of its own, not of an item or an object.
pub(crate) fn loose(fluid: FluidContainer) -> LuaResult<ComponentRef> {
    let component = RuntimeComponent::new_unowned(Component::FluidContainer(fluid))
        .map_err(|_| LuaError::runtime("FluidContainer.CreateContainer"))?;
    with_entities(|ctx| component.borrow_mut().initialize_fluid_data(ctx)).map_err(runtime)?;
    Ok(component)
}

pub(crate) fn component_of(v: &Value) -> Option<ComponentRef> {
    match v {
        Value::Object(o) => o.as_any().downcast_ref::<LuaFluidContainer>().map(|f| Rc::clone(&f.component)),
        _ => None,
    }
}

// ---- poison ----

/// How much a fluid of the mixture poisons: its script's strongest effect
/// from its minimum amount on, weaker when it is diluted.
fn poison_level(fluid: &FluidRef, litres: f32, total: f32) -> i32 {
    let Some(script) = crate::bind_item_name::fluid_script(fluid) else { return 0 };
    let script = script.borrow();
    let strongest = script.poison_max_effect();
    if strongest == PoisonEffect::None || litres <= 0.0 || litres < script.poison_min_amount() {
        return 0;
    }
    let ratio = if total > 0.0 { litres / total } else { 1.0 };
    let pure_from = script.poison_dilute_ratio();
    if ratio >= pure_from || pure_from <= 0.0 {
        return strongest.level();
    }
    ((strongest.level().min(4) as f32 * ratio / pure_from).ceil() as i32).max(1)
}

fn strongest_poison(fluids: &[FluidInstance]) -> i32 {
    let total = fluids.iter().map(|f| f.amount).sum();
    let levels = fluids.iter().filter_map(|f| Some(poison_level(f.fluid.as_ref()?, f.amount, total)));
    levels.max().unwrap_or(0)
}

fn is_poisonous(fluid: &FluidRef) -> bool {
    crate::bind_item_name::fluid_script(fluid).is_some_and(|s| s.borrow().poison_max_effect() != PoisonEffect::None)
}

fn poison_value(c: &NativeCall<'_>, level: i32) -> Value {
    let effect = PoisonEffect::ALL.iter().copied().find(|e| e.level() == level).unwrap_or(PoisonEffect::None);
    let class = c.thread.globals().get_str("PoisonEffect");
    match class.as_table().map(|t| t.get_str(effect.name())) {
        Some(v) if !v.is_nil() => v,
        _ => Value::Object(Rc::new(crate::expose::JavaEnum {
            class: POISON_CLASS,
            name: effect.name(),
            ordinal: effect as i32,
        })),
    }
}

/// Takes the litres out and says what they do to whoever drinks them.
fn drink_from(component: &ComponentRef, litres: f32) -> LuaResult<FluidConsume> {
    change(component, |fluid, ctx| {
        let level = strongest_poison(&fluid.fluids);
        let mut out = fluid.consume(litres, ctx);
        out.poison_level = level;
        out
    })
}

// ---- the objects ----

macro_rules! lua_object {
    ($name:ident, $body:ty, $class:expr) => {
        pub(crate) struct $name(pub(crate) RefCell<$body>);
        impl LuaObject for $name {
            fn class_name(&self) -> &str {
                $class
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
        impl $name {
            fn value(body: $body) -> Value {
                Value::Object(Rc::new($name(RefCell::new(body))))
            }
        }
    };
}

lua_object!(LuaConsume, FluidConsume, CONSUME_CLASS);
lua_object!(LuaSample, Vec<FluidInstance>, SAMPLE_CLASS);
lua_object!(LuaProperties, SealedFluidProperties, PROPERTIES_CLASS);

fn of<T: 'static, R>(v: &Value, f: impl FnOnce(&T) -> R) -> LuaResult<R> {
    match v {
        Value::Object(o) => o.as_any().downcast_ref::<T>().map(f),
        _ => None,
    }
    .ok_or_else(|| LuaError::runtime("wrong fluid object"))
}

fn properties_of(v: &Value) -> SealedFluidProperties {
    if let Ok(p) = of::<LuaConsume, _>(v, |f| f.0.borrow().properties.clone()) {
        return p;
    }
    of::<LuaProperties, _>(v, |f| f.0.borrow().clone()).unwrap_or_default()
}

type Read = fn(&SealedFluidProperties) -> f32;
type Write = fn(&mut SealedFluidProperties) -> &mut f32;

const PROPERTIES: [(&str, Read, Write); 14] = [
    ("FatigueChange", |p| p.fatigue_change, |p| &mut p.fatigue_change),
    ("HungerChange", |p| p.hunger_change, |p| &mut p.hunger_change),
    ("StressChange", |p| p.stress_change, |p| &mut p.stress_change),
    ("ThirstChange", |p| p.thirst_change, |p| &mut p.thirst_change),
    ("UnhappyChange", |p| p.unhappy_change, |p| &mut p.unhappy_change),
    ("Calories", |p| p.calories, |p| &mut p.calories),
    ("Carbohydrates", |p| p.carbohydrates, |p| &mut p.carbohydrates),
    ("Lipids", |p| p.lipids, |p| &mut p.lipids),
    ("Proteins", |p| p.proteins, |p| &mut p.proteins),
    ("Alcohol", |p| p.alcohol, |p| &mut p.alcohol),
    ("FluReduction", |p| p.flu_reduction, |p| &mut p.flu_reduction),
    ("PainReduction", |p| p.pain_reduction, |p| &mut p.pain_reduction),
    ("EnduranceChange", |p| p.endurance_change, |p| &mut p.endurance_change),
    ("Poison", |p| p.poison, |p| &mut p.poison),
];

fn register_properties(thread: &mut Thread) {
    let b = expose_class(thread, PROPERTIES_CLASS, None);
    for (name, read, _) in PROPERTIES {
        let method: &'static str = Box::leak(format!("get{name}").into_boxed_str());
        b.method(method, move |c| Ok(c.push(f64::from(read(&properties_of(&c.arg(0)))))));
    }
    b.method("getFoodSicknessChange", |c| Ok(c.push(properties_of(&c.arg(0)).food_sickness_change)));
    b.method("hasProperties", |c| {
        let p = properties_of(&c.arg(0));
        Ok(c.push(p != SealedFluidProperties::default()))
    });

    let b = expose_class(thread, CONSUME_CLASS, Some(PROPERTIES_CLASS));
    b.method("getAmount", |c| {
        let n = of::<LuaConsume, _>(&c.arg(0), |f| f.0.borrow().amount)?;
        Ok(c.push(f64::from(n)))
    });
    b.method("getPoisonEffect", |c| {
        let level = of::<LuaConsume, _>(&c.arg(0), |f| f.0.borrow().poison_level)?;
        let v = poison_value(c, level);
        Ok(c.push(v))
    });
    b.method("combineWith", |c| {
        let other = of::<LuaConsume, _>(&c.arg(1), |f| f.0.borrow().clone())?;
        of::<LuaConsume, _>(&c.arg(0), |f| f.0.borrow_mut().combine(&other))?;
        let this = c.arg(0);
        Ok(c.push(this))
    });
    for name in ["clear", "release"] {
        b.method(name, |c| {
            of::<LuaConsume, _>(&c.arg(0), |f| *f.0.borrow_mut() = FluidConsume::default())?;
            Ok(0)
        });
    }
}

fn mixture<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut Vec<FluidInstance>) -> R) -> LuaResult<R> {
    of::<LuaSample, _>(&c.arg(0), |s| f(&mut s.0.borrow_mut()))
}

fn sum(fluids: &[FluidInstance]) -> f32 {
    fluids.iter().map(|f| f.amount).sum()
}

fn register_sample(thread: &mut Thread) {
    let b = expose_class(thread, SAMPLE_CLASS, None);
    b.method("getAmount", |c| {
        let n = mixture(c, |f| sum(f))?;
        Ok(c.push(f64::from(n)))
    });
    b.method("size", |c| {
        let n = mixture(c, |f| f.len())?;
        Ok(c.push(n as f64))
    });
    b.method("isEmpty", |c| {
        let v = mixture(c, |f| f.is_empty())?;
        Ok(c.push(v))
    });
    b.method("isPureFluid", |c| {
        let v = mixture(c, |f| f.len() == 1)?;
        Ok(c.push(v))
    });
    b.method("getFluid", |c| {
        let i = int_arg(c, 1).max(0) as usize;
        let fluid = mixture(c, |f| f.get(i).and_then(|f| f.fluid.clone()))?;
        Ok(c.push(fluid.map_or(Value::Nil, |f| fluid_of_ref(&f))))
    });
    b.method("getPercentage", |c| {
        let i = int_arg(c, 1).max(0) as usize;
        let n = mixture(c, |f| f.get(i).map_or(0.0, |one| one.amount / sum(f)))?;
        Ok(c.push(f64::from(n)))
    });
    b.method("getPrimaryFluid", |c| {
        let fluid = mixture(c, |f| FluidContainer { fluids: f.clone(), ..Default::default() }.primary().cloned())?;
        Ok(c.push(fluid.and_then(|f| f.fluid).map_or(Value::Nil, |f| fluid_of_ref(&f))))
    });
    b.method("getColor", |c| {
        let fluids = mixture(c, |f| f.clone())?;
        let held = loose(FluidContainer { capacity: sum(&fluids).max(1.0), fluids, ..Default::default() })?;
        let v = cached_color(&held)?;
        Ok(c.push(v))
    });
    b.method("copy", |c| {
        let v = LuaSample::value(mixture(c, |f| f.clone())?);
        Ok(c.push(v))
    });
    b.method("scaleToAmount", |c| {
        let want = num_arg(c, 1) as f32;
        mixture(c, |f| {
            let total = sum(f);
            if total > 0.0 {
                f.iter_mut().for_each(|one| one.amount *= want / total);
            }
        })?;
        Ok(0)
    });
    b.method("combineWith", |c| {
        let other = of::<LuaSample, _>(&c.arg(1), |s| s.0.borrow().clone())?;
        mixture(c, |f| {
            for one in other {
                match f.iter_mut().find(|x| x.fluid == one.fluid) {
                    Some(same) => same.amount += one.amount,
                    None => f.push(one),
                }
            }
        })?;
        let this = c.arg(0);
        Ok(c.push(this))
    });
    for name in ["clear", "release"] {
        b.method(name, |c| {
            mixture(c, |f| f.clear())?;
            Ok(0)
        });
    }
}

// ---- the container ----

fn ask<R>(c: &NativeCall<'_>, f: impl FnOnce(&FluidContainer, &dyn EntityContext) -> R) -> LuaResult<R> {
    look(&component(c)?, f)
}

fn yes(b: &ClassBuilder, name: &'static str, f: fn(&FluidContainer, &dyn EntityContext) -> bool) {
    b.method(name, move |c| {
        let v = ask(c, f)?;
        Ok(c.push(v))
    });
}

fn holds(fluid: &FluidContainer, kind: FluidType) -> bool {
    fluid.amount_of(&FluidRef::of(kind)) > 0.0
}

fn category_arg(c: &NativeCall<'_>, i: usize) -> Option<FluidCategory> {
    fluid_category(&c.arg(i))
}

/// Whether the fluid named or given at `i` answers `f`.
fn about(b: &ClassBuilder, name: &'static str, f: fn(&FluidContainer, &FluidRef, &dyn EntityContext) -> bool) {
    b.method(name, move |c| {
        let v = match fluid_ref_of(&c.arg(1)) {
            Some(fluid) => ask(c, |held, ctx| f(held, &fluid, ctx))?,
            None => false,
        };
        Ok(c.push(v))
    });
}

fn is_primary(held: &FluidContainer, fluid: &FluidRef, _: &dyn EntityContext) -> bool {
    held.primary().is_some_and(|f| f.fluid.as_ref() == Some(fluid))
}

/// `removeFluid([litres,] createFluidConsume [, into])`.
fn remove(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    let held = component(c)?;
    let (litres, wanted) = match c.arg(1) {
        Value::Num(n) => (n as f32, bool_arg(c, 2)),
        Value::Bool(b) => (f32::MAX, b),
        _ => (f32::MAX, false),
    };
    let drunk = drink_from(&held, litres)?;
    if !wanted {
        return Ok(0);
    }
    if let Ok(()) = of::<LuaConsume, _>(&c.arg(3), |f| *f.0.borrow_mut() = drunk.clone()) {
        let into = c.arg(3);
        return Ok(c.push(into));
    }
    Ok(c.push(LuaConsume::value(drunk)))
}

/// `getUiName()`: the container and what it holds.
fn ui_name(held: &ComponentRef) -> LuaResult<String> {
    let omit_empty = held
        .try_borrow()
        .map_err(|_| in_use())?
        .owner_slot()
        .and_then(|o| o.try_handle::<pz_inventory::InventoryItem>())
        .is_some_and(|i| i.try_borrow().is_ok_and(|i| i.has_tag("base:omitemptyfromname")));
    look(held, |f, _| crate::bind_item_name::fluid_ui_name(f, omit_empty))
}

pub(super) fn register(thread: &mut Thread, b: &ClassBuilder) {
    register_properties(thread);
    register_sample(thread);

    // ---- what it holds ----
    b.method("getPrimaryFluid", |c| {
        let fluid = ask(c, |f, _| f.primary().and_then(|f| f.fluid.clone()))?;
        Ok(c.push(fluid.map_or(Value::Nil, |f| fluid_of_ref(&f))))
    });
    b.method("getPrimaryFluidAmount", |c| {
        let n = ask(c, |f, _| f.primary().map_or(0.0, |f| f.amount))?;
        Ok(c.push(f64::from(n)))
    });
    for (name, ratio) in [("getSpecificFluidAmount", false), ("getRatioForFluid", true)] {
        b.method(name, move |c| {
            let fluid = fluid_ref_of(&c.arg(1));
            let n = ask(c, |f, _| {
                let n = fluid.map_or(0.0, |x| f.amount_of(&x));
                if ratio && n > 0.0 { n / f.amount() } else { n }
            })?;
            Ok(c.push(f64::from(n)))
        });
    }
    about(b, "contains", |f, x, _| f.amount_of(x) > 0.0);
    about(b, "isPerceivedFluidToPlayer", |f, x, _| f.amount_of(x) > 0.0);
    about(b, "isPrimaryFluid", is_primary);
    about(b, "isPrimaryFluidType", is_primary);
    about(b, "isPureFluid", |f, x, _| f.fluids.len() == 1 && f.amount_of(x) > 0.0);
    about(b, "canAddFluid", |f, x, ctx| f.can_add_fluid(x, ctx));
    yes(b, "isMixture", |f, _| f.fluids.len() > 1);
    yes(b, "isTainted", |f, _| holds(f, FluidType::TaintedWater));
    yes(b, "isPoisonous", |f, _| f.fluids.iter().filter_map(|f| f.fluid.as_ref()).any(is_poisonous));
    yes(b, "isWaterSource", |f, ctx| f.all_of(FluidCategory::Water, ctx));
    yes(b, "isWaterOnlySource", |f, _| f.fluids.len() == 1 && holds(f, FluidType::Water));
    yes(b, "isFilledWithCleanWater", |f, _| f.fills_with_clean_water);
    yes(b, "isInputLocked", |f, _| f.input_locked);
    yes(b, "canPlayerEmpty", |f, _| f.can_player_empty);
    yes(b, "isHiddenAmount", |f, _| f.hidden_amount);
    // Any character may tell tainted water apart (`EnableTaintedWaterText`).
    yes(b, "isTaintedStatusKnown", |_, _| true);
    b.method("isCategory", |c| {
        let category = category_arg(c, 1);
        let v = ask(c, |f, ctx| category.is_some_and(|k| f.any_of(k, ctx)))?;
        Ok(c.push(v))
    });
    b.method("isAllCategory", |c| {
        let category = category_arg(c, 1);
        let v = ask(c, |f, ctx| category.is_some_and(|k| f.all_of(k, ctx)))?;
        Ok(c.push(v))
    });
    b.method("getPoisonEffect", |c| {
        let level = ask(c, |f, _| strongest_poison(&f.fluids))?;
        let v = poison_value(c, level);
        Ok(c.push(v))
    });
    b.method("getPoisonRatio", |c| {
        let n = ask(c, |f, _| {
            let poison: f32 =
                f.fluids.iter().filter(|x| x.fluid.as_ref().is_some_and(is_poisonous)).map(|x| x.amount).sum();
            if poison > 0.0 { poison / f.amount() } else { 0.0 }
        })?;
        Ok(c.push(f64::from(n)))
    });
    b.method("getProperties", |c| {
        let held = component(c)?;
        amount(&held)?;
        let body = held.try_borrow().map_err(|_| in_use())?;
        let p = body.fluid_properties_slot().map(|p| p.borrow().clone()).unwrap_or_default();
        drop(body);
        Ok(c.push(LuaProperties::value(p)))
    });
    b.method("getContainerName", |c| {
        let name = ask(c, |f, _| f.container_name.clone())?;
        Ok(c.push(name))
    });
    b.method("getTranslatedContainerName", |c| {
        let name = ask(c, |f, _| f.container_name.clone())?;
        Ok(c.push(crate::bind_item_name::fluid_text(&format!("Fluid_Container_{name}"))))
    });
    b.method("getUiName", |c| {
        let name = ui_name(&component(c)?)?;
        Ok(c.push(name))
    });
    b.method("getCustomDrinkSound", |c| {
        let name = ask(c, |f, _| f.custom_drink_sound.clone())?;
        Ok(c.push(name.map_or(Value::Nil, |n| Value::str(&n))))
    });
    b.method("getRainCatcher", |c| {
        let n = ask(c, |f, _| f.rain_catcher)?;
        Ok(c.push(f64::from(n)))
    });
    b.method("createFluidSample", |c| {
        let litres = [c.arg(1), c.arg(2)].iter().find_map(Value::as_num);
        let fluids = ask(c, |f, _| f.clone().take(litres.map_or(f32::MAX, |n| n as f32)))?;
        if let Ok(()) = of::<LuaSample, _>(&c.arg(1), |s| *s.0.borrow_mut() = fluids.clone()) {
            let into = c.arg(1);
            return Ok(c.push(into));
        }
        Ok(c.push(LuaSample::value(fluids)))
    });
    b.method("copy", |c| {
        let v = fluid_value(&loose(ask(c, |f, _| f.clone())?)?)?;
        Ok(c.push(v))
    });

    // ---- changing it ----
    b.method("addFluid", |c| {
        let held = component(c)?;
        if let Some(fluid) = fluid_ref_of(&c.arg(1)) {
            let litres = num_arg(c, 2) as f32;
            change(&held, |f, ctx| f.add_fluid(fluid, None, litres, ctx))?;
        }
        Ok(0)
    });
    b.method("removeFluid", remove);
    b.method("Empty", |c| {
        change(&component(c)?, |f, _| f.fluids.clear())?;
        Ok(0)
    });
    b.method("adjustAmount", |c| {
        let n = num_arg(c, 1) as f32;
        change(&component(c)?, |f, _| f.adjust_amount(n))?;
        Ok(0)
    });
    b.method("adjustSpecificFluidAmount", |c| {
        let (fluid, n) = (fluid_ref_of(&c.arg(1)), num_arg(c, 2) as f32);
        if let Some(fluid) = fluid {
            change(&component(c)?, |f, _| f.adjust_amount_of(&fluid, n))?;
        }
        Ok(0)
    });
    b.method("setCapacity", |c| {
        let n = num_arg(c, 1) as f32;
        change(&component(c)?, |f, _| f.set_capacity(n))?;
        Ok(0)
    });
    b.method("setContainerName", |c| {
        let name = str_arg(c, 1).unwrap_or_default().to_string();
        change(&component(c)?, |f, _| f.container_name = name)?;
        Ok(0)
    });
    b.method("setRainCatcher", |c| {
        let n = num_arg(c, 1) as f32;
        change(&component(c)?, |f, _| f.rain_catcher = n)?;
        Ok(0)
    });
    for (name, set) in [
        ("setInputLocked", (|f, v| f.input_locked = v) as fn(&mut FluidContainer, bool)),
        ("setCanPlayerEmpty", |f, v| f.can_player_empty = v),
    ] {
        b.method(name, move |c| {
            let v = bool_arg(c, 1);
            change(&component(c)?, |f, _| set(f, v))?;
            Ok(0)
        });
    }
    b.method("unseal", |c| {
        change(&component(c)?, |f, _| f.can_player_empty = true)?;
        Ok(0)
    });
    b.method("unsealIfNotFull", |c| {
        change(&component(c)?, |f, _| f.can_player_empty |= !f.is_full())?;
        Ok(0)
    });
    b.method("copyFluidsFrom", |c| {
        let Some(other) = component_of(&c.arg(1)) else { return Ok(0) };
        let fluids = look(&other, |f, _| f.fluids.clone())?;
        change(&component(c)?, |f, _| {
            f.fluids = fluids;
            f.adjust_amount(f.amount());
        })?;
        Ok(0)
    });
    for (name, into) in [("transferTo", true), ("transferFrom", false)] {
        b.method(name, move |c| {
            let Some(other) = component_of(&c.arg(1)) else { return Ok(0) };
            let (own, litres) = (component(c)?, c.arg(2).as_num().map(|n| n as f32));
            if into { pour(&own, &other, litres, false) } else { pour(&other, &own, litres, false) }?;
            Ok(0)
        });
    }
    b.static_fn("Transfer", |c| {
        if let (Some(from), Some(to)) = (component_of(&c.arg(0)), component_of(&c.arg(1))) {
            pour(&from, &to, c.arg(2).as_num().map(|n| n as f32), bool_arg(c, 3))?;
        }
        Ok(0)
    });
    b.static_fn("CanTransfer", |c| {
        let (Some(from), Some(to)) = (component_of(&c.arg(0)), component_of(&c.arg(1))) else {
            return Ok(c.push(false));
        };
        let can = !Rc::ptr_eq(&from, &to) && {
            let from = look(&from, |f, _| f.clone())?;
            look(&to, |to, ctx| from.can_pour_into(to, ctx))?
        };
        Ok(c.push(can))
    });
    b.static_fn("CreateContainer", |c| {
        let v = fluid_value(&loose(FluidContainer::default())?)?;
        Ok(c.push(v))
    });
    b.static_fn("DisposeContainer", |_| Ok(0));

    // ---- drinking it ----
    let chars = crate::bind_characters::shared_characters();
    let sm = crate::bind_registry::shared_script_manager();
    let people = expose_class(thread, ISO_GAME_CHARACTER_CLASS, None);
    people.method("DrinkFluid", move |c| {
        let chr = chr_of(c)?;
        // An item (its container), a container, or what is already drunk.
        let what = c.arg(1);
        let drunk = if let Ok(d) = of::<LuaConsume, _>(&what, |f| f.0.borrow().clone()) {
            d
        } else {
            let held = match component_of(&what) {
                Some(held) => held,
                None => {
                    let of_item = c.thread.table_get(&what, &Value::str("getFluidContainer"))?;
                    let held = c.thread.call1(&of_item, &[what])?;
                    let Some(held) = component_of(&held) else { return Ok(c.push(false)) };
                    held
                }
            };
            let part = if c.nargs() > 2 { num_arg(c, 2) as f32 } else { 1.0 };
            let litres = amount(&held)? * part.clamp(0.0, 1.0);
            drink_from(&held, litres)?
        };
        if drunk.amount <= 0.0 {
            return Ok(c.push(false));
        }
        let v = character_value(&chr);
        let chars = chars.borrow();
        with_ctx(c, &v, |ctx| chr.borrow_mut().drink_fluid(&sm, &chars, ctx, &drunk))?;
        Ok(c.push(true))
    });
}

/// Whether the fluid is registered; a context without a registry takes any.
pub(crate) fn is_registered(name: &str) -> bool {
    with_entities(|ctx| !matches!(ctx.fluid_by_name(name), Lookup::Missing))
}
