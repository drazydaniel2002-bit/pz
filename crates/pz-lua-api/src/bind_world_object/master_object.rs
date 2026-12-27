//! Things of several tiles: `IsoObject.getMasterObject()`, which the world
//! context menu reads for each clicked object (`ISContextEntity.createMenu`),
//! `getSpriteConfig()`, and which of an object's containers a click is on.

use super::{borrowed, object_from_value, runtime_error, ISO_OBJECT};
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use std::any::Any;
use std::rc::Rc;

const SPRITE_CONFIG: &str = "zombie.entity.components.spriteconfig.SpriteConfig";

/// The `SpriteConfig` of an object.
struct SpriteConfig(Value);

impl LuaObject for SpriteConfig {
    fn class_name(&self) -> &str {
        SPRITE_CONFIG
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn has_config(this: &Value) -> LuaResult<bool> {
    let world = object_from_value(this).ok_or_else(|| LuaError::runtime("expected IsoObject receiver"))?;
    let object = world.object.try_borrow().map_err(|_| borrowed("IsoObject body"))?;
    let config = object.components.get_ref(pz_entity::ComponentType::SpriteConfig).map_err(runtime_error)?;
    Ok(config.is_some())
}

/// `obj.name(args)`, as Lua would call it.
fn call(t: &mut Thread, obj: &Value, name: &str, args: &[Value]) -> LuaResult<Value> {
    crate::item_tooltip::chr::call_or(t, obj, name, args, Value::Nil)
}

/// `SpriteConfig.getMultiSquareMaster()`: the object of the tile that stands
/// for the whole, on its own square.
fn master(t: &mut Thread, this: &Value) -> LuaResult<Value> {
    let Value::Str(sprite) = call(t, this, "getSpriteName", &[])? else { return Ok(this.clone()) };
    let Some(([dx, dy, dz], name)) = crate::bind_scripts::sprite_config::master_tile(&sprite)? else {
        return Ok(this.clone());
    };
    let square = call(t, this, "getSquare", &[])?;
    let Some((x, y, z)) = crate::bind_world::square_coords(&square) else { return Ok(this.clone()) };
    let square = crate::bind_world::square_value(x + dx, y + dy, z + dz);
    if square.is_nil() {
        return Ok(Value::Nil);
    }
    let objects = call(t, &square, "getObjects", &[])?;
    let n = call(t, &objects, "size", &[])?.as_num().unwrap_or(0.0) as i32;
    for i in 0..n {
        let object = call(t, &objects, "get", &[Value::from(i)])?;
        if matches!(call(t, &object, "getSpriteName", &[])?, Value::Str(s) if *s == *name) {
            return Ok(object);
        }
    }
    Ok(Value::Nil)
}

/// The object a `SpriteConfig` is of.
fn owner(c: &NativeCall<'_>) -> LuaResult<Value> {
    let Value::Object(o) = c.arg(0) else { return Err(LuaError::runtime("expected SpriteConfig receiver")) };
    let config = o.as_any().downcast_ref::<SpriteConfig>();
    Ok(config.ok_or_else(|| LuaError::runtime("expected SpriteConfig receiver"))?.0.clone())
}

pub(super) fn register(thread: &mut Thread) {
    let object = crate::expose::expose_class(thread, ISO_OBJECT, None);
    // `getSpriteConfig()`, then `SpriteConfig.getMultiSquareMaster()`; an
    // object without a sprite config is its own master.
    object.method("getMasterObject", |c| {
        let this = c.arg(0);
        let v = if has_config(&this)? { master(c.thread, &this)? } else { this };
        Ok(c.push(v))
    });
    object.method("getSpriteConfig", |c| {
        let this = c.arg(0);
        let v = if has_config(&this)? { Value::Object(Rc::new(SpriteConfig(this))) } else { Value::Nil };
        Ok(c.push(v))
    });
    // `getContainerClickedOn(x, y)`: a fridge has two, and the freezer is the
    // part of its picture at the top. (How the original tells them apart is
    // not public.)
    object.method("getContainerClickedOn", |c| {
        let this = c.arg(0);
        let main = call(c.thread, &this, "getContainer", &[])?;
        let freezer = call(c.thread, &this, "getContainerByType", &[Value::str("freezer")])?;
        let high = c.arg(2).as_num().is_some_and(|y| {
            let scale = if crate::bind_core::shared_core().try_borrow().is_ok_and(|core| core.tile_scale == 2) { 2.0 } else { 1.0 };
            y < 52.0 * scale
        });
        Ok(c.push(if high && !freezer.is_nil() { freezer } else { main }))
    });
    let config = crate::expose::expose_class(thread, SPRITE_CONFIG, None);
    config.method("getMultiSquareMaster", |c| {
        let this = owner(c)?;
        let v = master(c.thread, &this)?;
        Ok(c.push(v))
    });
    config.method("isMultiSquareMaster", |c| {
        let this = owner(c)?;
        let Value::Str(sprite) = call(c.thread, &this, "getSpriteName", &[])? else { return Ok(c.push(true)) };
        let v = crate::bind_scripts::sprite_config::master_tile(&sprite)?.is_none_or(|(at, _)| at == [0; 3]);
        Ok(c.push(v))
    });
}

#[cfg(test)]
mod tests {
    use pz_entity::{Component, Components};
    use pz_inventory::item_components::ItemComponents;
    use pz_kahlua::{stdlib, TableRef, Thread, Value};
    use pz_world::objects::ObjectKind;
    use pz_world::{IsoObject, ObjectSlot};

    #[test]
    fn an_object_without_a_sprite_config_is_its_own_master() {
        let plain = ObjectSlot::new(IsoObject::new(1, ObjectKind::Object, None)).ref_handle();
        let mut configured = IsoObject::new(2, ObjectKind::Object, None);
        configured.components = ItemComponents::from_values_unowned(Components {
            list: vec![Component::SpriteConfig(Default::default())],
        })
        .unwrap();
        let configured = ObjectSlot::new(configured).ref_handle();
        let mut t = Thread::new(TableRef::new());
        stdlib::install(&mut t, None).unwrap();
        super::super::register_classes(&mut t);
        for (name, o) in [("plain", &plain), ("configured", &configured)] {
            super::super::ensure_class(o, super::ISO_OBJECT).unwrap();
            t.globals().set_str(name, super::super::object_value(o).unwrap());
        }
        // A config whose object has no sprite: there is no other tile.
        let src = "return rawequal(plain:getMasterObject(), plain), configured:getMasterObject() == configured,
            plain:getSpriteConfig() == nil, configured:getSpriteConfig():getMultiSquareMaster() == configured";
        let f = stdlib::load_string(src, Some("t"), t.globals().clone()).unwrap();
        let r = t.pcall(&f, &[]).unwrap_or_else(|(e, _)| panic!("{}", pz_kahlua::exec::java_value_of(&e)));
        assert!(r.len() == 4 && r.iter().all(Value::truthy), "{r:?}");
        drop((plain, configured));
        pz_inventory::component_host::drain_retired_components();
    }
}
