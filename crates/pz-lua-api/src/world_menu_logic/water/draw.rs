//! Taking water from an object and pouring into it: a tap while there is
//! mains water, the reserve a tap or a toilet keeps afterwards, a barrel, the
//! barrel a sink is piped to, a river or a puddle.

use super::*;
use crate::bind_fluid_barricade_regions::{fluid_of_ref, fluid_ref_of};
use crate::bind_fluid_container::moves::{change, component_of, look, loose, pour};
use crate::expose::{num_arg, ClassBuilder};
use pz_entity::fluids::{FluidContainer, FluidInstance, FluidRef};
use pz_entity::ComponentRef;
use pz_kahlua::NativeCall;
use pz_scripts::objects::definitions::FluidType;

enum Source {
    /// Mains water, a river, a puddle: as much as is asked.
    Endless(FluidType),
    Held(ComponentRef),
    /// `waterAmount` of the object's mod data.
    Reserve { data: TableRef, litres: f32, fluid: FluidType },
}

fn sprite_flag(this: &Value, name: &str) -> LuaResult<bool> {
    with_sprite(receiver(this)?, |m, s| {
        s.is_some_and(|s| m.tables.flag_from_string(name).is_some_and(|f| s.properties.has(f)))
    })
}

fn container(cx: &mut Cx<'_>, this: &Value) -> LuaResult<Option<ComponentRef>> {
    Ok(component_of(&cx.call(this, "getFluidContainer", &[])?))
}

/// Where the water of the object comes from, `None` when there is none.
fn source(cx: &mut Cx<'_>, this: &Value, deep: u8) -> LuaResult<Option<Source>> {
    let piped_to = receiver(this)?.object.try_borrow().map_err(|_| borrowed("IsoObject"))?.uses_external_water_source;
    if piped_to {
        let barrel = match cached_source(this)? {
            Some(barrel) => Some(barrel),
            None => find_and_cache(cx, this, &mut Vec::new())?,
        };
        return match barrel {
            Some(barrel) if deep > 0 => source(cx, &barrel, deep - 1),
            _ => Ok(None),
        };
    }
    let litres = quantity(cx, this, Measure::Amount, &mut Vec::new())?;
    let tainted = sprite_flag(this, "taintedWater")?;
    let kind = if tainted { FluidType::TaintedWater } else { FluidType::Water };
    if litres >= 9999.0 {
        return Ok(Some(Source::Endless(kind)));
    }
    if let Some(held) = container(cx, this)? {
        if look(&held, |f, _| f.amount() > 0.0)? {
            return Ok(Some(Source::Held(held)));
        }
    }
    if puddle(cx, this)? > 0.0 {
        return Ok(Some(Source::Endless(FluidType::TaintedWater)));
    }
    if litres <= 0.0 {
        return Ok(None);
    }
    let data = cx.call(this, "getModData", &[])?;
    let Some(data) = data.as_table().cloned() else { return Ok(None) };
    let fluid = if tainted || matches!(data.get_str("taintedWater"), Value::Bool(true)) {
        FluidType::TaintedWater
    } else {
        FluidType::Water
    };
    Ok(Some(Source::Reserve { data, litres, fluid }))
}

/// Up to `litres` out of the object, in a container of its own.
fn draw(cx: &mut Cx<'_>, this: &Value, litres: f32) -> LuaResult<Option<ComponentRef>> {
    let litres = litres.max(0.0);
    let fluids = match source(cx, this, 2)? {
        None => return Ok(None),
        Some(Source::Endless(kind)) => vec![FluidInstance::new(FluidRef::of(kind), litres)],
        Some(Source::Held(held)) => {
            let out = change(&held, |f, _| f.take(litres))?;
            keep(this)?;
            out
        }
        Some(Source::Reserve { data, litres: left, fluid }) => {
            let taken = litres.min(left);
            data.set_str("waterAmount", f64::from((left - taken).max(0.0)));
            keep(this)?;
            vec![FluidInstance::new(FluidRef::of(fluid), taken)]
        }
    };
    let held: f32 = fluids.iter().map(|f| f.amount).sum();
    if held <= 0.0 {
        return Ok(None);
    }
    loose(FluidContainer { capacity: litres.max(held), fluids, ..Default::default() }).map(Some)
}

/// The chunk has to be saved with the change.
fn keep(this: &Value) -> LuaResult<()> {
    pz_world::square_mutation::try_flag_object_for_hot_save(&receiver(this)?.object)
        .map(|_| ())
        .map_err(crate::bind_world_object::host_error)
}

fn litres_in(held: &ComponentRef) -> LuaResult<f32> {
    look(held, |f, _| f.amount())
}

/// `transferFluidTo(container, litres)`: what went over.
fn fill(cx: &mut Cx<'_>, this: &Value, target: &ComponentRef, litres: f32) -> LuaResult<f32> {
    let Some(kinds) = kinds(cx, this)? else { return Ok(0.0) };
    let room = look(target, |f, ctx| {
        let takes = kinds.iter().all(|k| f.can_add_fluid(k, ctx));
        if takes { f.capacity - f.amount() } else { 0.0 }
    })?;
    if room <= 0.0 {
        return Ok(0.0);
    }
    match draw(cx, this, litres.min(room))? {
        Some(drawn) => pour(&drawn, target, None, false),
        None => Ok(0.0),
    }
}

/// The fluids of the object's water.
fn kinds(cx: &mut Cx<'_>, this: &Value) -> LuaResult<Option<Vec<FluidRef>>> {
    Ok(match source(cx, this, 2)? {
        None => None,
        Some(Source::Endless(kind) | Source::Reserve { fluid: kind, .. }) => Some(vec![FluidRef::of(kind)]),
        Some(Source::Held(held)) => {
            Some(look(&held, |f, _| f.fluids.iter().filter_map(|f| f.fluid.clone()).collect())?)
        }
    })
}

fn target(c: &NativeCall<'_>) -> Option<ComponentRef> {
    component_of(&c.arg(1))
}

pub(super) fn register(object: &ClassBuilder) {
    object.method("useFluid", |c| {
        let (this, litres) = (c.arg(0), num_arg(c, 1) as f32);
        let drawn = draw(&mut Cx { t: c.thread }, &this, litres)?;
        let n = drawn.map_or(Ok(0.0), |d| litres_in(&d))?;
        Ok(c.push(f64::from(n)))
    });
    object.method("moveFluidToTemporaryContainer", |c| {
        let (this, litres) = (c.arg(0), num_arg(c, 1) as f32);
        let drawn = match draw(&mut Cx { t: c.thread }, &this, litres)? {
            Some(drawn) => drawn,
            None => loose(FluidContainer::default())?,
        };
        let v = crate::bind_fluid_container::fluid_value(&drawn)?;
        Ok(c.push(v))
    });
    object.method("transferFluidTo", |c| {
        let (this, litres) = (c.arg(0), num_arg(c, 2) as f32);
        let n = match target(c) {
            Some(into) => fill(&mut Cx { t: c.thread }, &this, &into, litres)?,
            None => 0.0,
        };
        Ok(c.push(f64::from(n)))
    });
    object.method("canTransferFluidTo", |c| {
        let this = c.arg(0);
        let can = match (target(c), kinds(&mut Cx { t: c.thread }, &this)?) {
            (Some(into), Some(kinds)) => {
                look(&into, |f, ctx| !f.is_full() && kinds.iter().all(|k| f.can_add_fluid(k, ctx)))?
            }
            _ => false,
        };
        Ok(c.push(can))
    });
    object.method("transferFluidFrom", |c| {
        let (this, litres) = (c.arg(0), num_arg(c, 2) as f32);
        let own = container(&mut Cx { t: c.thread }, &this)?;
        let n = match (target(c), own) {
            (Some(from), Some(own)) => pour(&from, &own, Some(litres), false)?,
            _ => 0.0,
        };
        if n > 0.0 {
            keep(&this)?;
        }
        Ok(c.push(f64::from(n)))
    });
    object.method("canTransferFluidFrom", |c| {
        let this = c.arg(0);
        let own = container(&mut Cx { t: c.thread }, &this)?;
        let can = match (target(c), own) {
            (Some(from), Some(own)) => {
                let from = look(&from, |f, _| f.clone())?;
                look(&own, |own, ctx| from.can_pour_into(own, ctx))?
            }
            _ => false,
        };
        Ok(c.push(can))
    });
    object.method("addFluid", |c| {
        let (this, fluid, litres) = (c.arg(0), fluid_ref_of(&c.arg(1)), num_arg(c, 2) as f32);
        if let (Some(own), Some(fluid)) = (container(&mut Cx { t: c.thread }, &this)?, fluid) {
            change(&own, |f, ctx| f.add_fluid(fluid, None, litres, ctx))?;
            keep(&this)?;
        }
        Ok(0)
    });
    object.method("emptyFluid", |c| {
        let this = c.arg(0);
        if let Some(own) = container(&mut Cx { t: c.thread }, &this)? {
            change(&own, |f, _| f.fluids.clear())?;
        } else if let Some(data) = (Cx { t: c.thread }).call(&this, "getModData", &[])?.as_table() {
            if !data.get_str("waterAmount").is_nil() {
                data.set_str("waterAmount", 0.0);
            }
        }
        keep(&this)?;
        Ok(0)
    });
    object.method("getPrimaryFluid", |c| {
        let this = c.arg(0);
        let v = match source(&mut Cx { t: c.thread }, &this, 2)? {
            None => Value::Nil,
            Some(Source::Endless(kind) | Source::Reserve { fluid: kind, .. }) => fluid_of_ref(&FluidRef::of(kind)),
            Some(Source::Held(held)) => {
                let fluid = look(&held, |f, _| f.primary().and_then(|f| f.fluid.clone()))?;
                fluid.map_or(Value::Nil, |f| fluid_of_ref(&f))
            }
        };
        Ok(c.push(v))
    });
    object.method("isTaintedWater", |c| {
        let this = c.arg(0);
        let tainted = FluidRef::of(FluidType::TaintedWater);
        let v = kinds(&mut Cx { t: c.thread }, &this)?.is_some_and(|k| k.contains(&tainted));
        Ok(c.push(v))
    });
    object.method("hasWater", |c| {
        let this = c.arg(0);
        let water = [FluidType::Water, FluidType::TaintedWater].map(FluidRef::of);
        let v = kinds(&mut Cx { t: c.thread }, &this)?.is_some_and(|k| k.iter().any(|k| water.contains(k)));
        Ok(c.push(v))
    });
    object.method("isFluidInputLocked", |c| {
        let this = c.arg(0);
        let v = match container(&mut Cx { t: c.thread }, &this)? {
            Some(own) => look(&own, |f, _| f.input_locked)?,
            None => true,
        };
        Ok(c.push(v))
    });
    object.method("getFluidUiName", |c| {
        let this = c.arg(0);
        let mut cx = Cx { t: c.thread };
        let v = match container(&mut cx, &this)? {
            Some(own) => Value::str(&look(&own, |f, _| crate::bind_item_name::fluid_ui_name(f, false))?),
            None => cx.call(&this, "getTileName", &[]).unwrap_or(Value::Nil),
        };
        Ok(c.push(v))
    });
}
