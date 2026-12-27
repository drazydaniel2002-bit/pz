//! GameEntityFactory.CreateIsoObjectEntity for scripted map furniture.
use super::*;
use crate::bind_scripts::{handle_arg, ScriptHandle};
use pz_entity::factory::{create_from_script, EntityKind, FactoryInput, FactoryRng};
use pz_entity::{ComponentType, RuntimeEntryView};
use pz_scripts::objects::entity::GameEntityScript;
use pz_kahlua::NativeCall;
use pz_scripts::ScriptType;
use pz_world::objects::ObjectSprite;

struct StandardRandom;
impl FactoryRng for StandardRandom {
    fn next_int(&mut self, max: i32) -> i32 {
        pz_core::random::next(max)
    }
    fn next_float(&mut self, min: f32, max: f32) -> f32 {
        pz_core::random::next_float(min, max)
    }
}

fn create(obj: &IsoObjectRef, handle: ScriptHandle) -> LuaResult<()> {
    let script = handle
        .root
        .downcast::<GameEntityScript>()
        .ok_or_else(|| unsupported("non-map entity script"))?;
    create_with(obj, script)
}

/// `CreateIsoEntityFromCellLoading(object)`: what the map's own furniture
/// carries by its sprite's entity script (the water of a well or a dispenser,
/// what a workbench can do). Nothing when it already has it.
pub fn create_from_sprite(obj: &IsoObjectRef) -> LuaResult<()> {
    let Some(script) = script_of_sprite(obj)? else { return Ok(()) };
    create_with(obj, script)
}

/// The same for a piece of the map as it loads, only when it holds or does
/// something: thousands of gravel floors and walls only say how to build one.
pub fn furnish_map_object(obj: &IsoObjectRef) -> LuaResult<()> {
    let Some(script) = script_of_sprite(obj)? else { return Ok(()) };
    let does_something = script
        .try_borrow()
        .map_err(|_| borrowed("GameEntityScript"))?
        .component_scripts()
        .iter()
        .any(|part| {
            !matches!(
                part.component_type(),
                ComponentType::SpriteConfig
                    | ComponentType::CraftRecipe
                    | ComponentType::UiConfig
                    | ComponentType::SpriteOverlayConfig
                    | ComponentType::WallCoveringConfig
                    | ComponentType::Script
            )
        });
    if does_something { create_with(obj, script) } else { Ok(()) }
}

/// The entity script of an object's sprite, while it has no components.
fn script_of_sprite(obj: &IsoObjectRef) -> LuaResult<Option<Rc<RefCell<GameEntityScript>>>> {
    let name = {
        let body = obj.try_borrow().map_err(|_| borrowed("map entity"))?;
        if !body.components.is_empty() {
            return Ok(None);
        }
        let manager = crate::bind_sprites::manager()?;
        let sprites = manager.try_borrow().map_err(|_| borrowed("map sprites"))?;
        let ObjectSprite::Tile(tile) = &body.sprite else { return Ok(None) };
        let sprite = &sprites.sprites[*tile];
        if !sprite.properties.has(sprites.tables.flag.EntityScript) {
            return Ok(None);
        }
        sprites.prop(sprite, "EntityScriptName").map(str::to_string)
    };
    let scripts = crate::bind_registry::shared_script_manager();
    Ok(name.and_then(|name| scripts.get::<GameEntityScript>(ScriptType::Entity, &name)))
}

/// Whose components `TransferComponents` moves.
enum Holder {
    Object(IsoObjectRef),
    Item(crate::bind_items::ItemRef),
}
impl Holder {
    fn of(c: &NativeCall<'_>, i: usize) -> LuaResult<Option<Holder>> {
        let v = c.arg(i);
        if v.is_nil() {
            return Ok(None);
        }
        Ok(Some(match object_from_value(&v) {
            Some(o) => Holder::Object(o.object.clone()),
            None => Holder::Item(crate::bind_items::item_arg(c, i)?),
        }))
    }
    fn owner(&self) -> EntityOwner {
        match self {
            Holder::Object(o) => EntityOwner::from_ref(o),
            Holder::Item(i) => EntityOwner::from_ref(i),
        }
    }
    fn with<R>(&self, f: impl FnOnce(&mut pz_inventory::item_components::ItemComponents) -> R) -> LuaResult<R> {
        Ok(match self {
            Holder::Object(o) => {
                let mut body = o.try_borrow_mut().map_err(|_| borrowed("IsoObject"))?;
                let r = f(&mut body.components);
                body.has_components = !body.components.is_empty();
                r
            }
            Holder::Item(i) => f(&mut i.try_borrow_mut().map_err(|_| borrowed("InventoryItem"))?.components),
        })
    }
}

/// `TransferComponents(from, to)`: what a piece of furniture holds goes with
/// it when it is picked up, and back when it is put down. An item only takes
/// the liquid; the rest of the furniture is made again from its sprite.
fn transfer(from: &Holder, to: &Holder) -> LuaResult<()> {
    let liquid = ComponentType::FluidContainer;
    let moved = from.with(|own| own.runtime_mut().remove_type_unordered(liquid))?.map_err(runtime_error)?;
    let Some(moved) = moved else { return Ok(()) };
    if let Holder::Object(object) = to {
        create_from_sprite(object)?;
    }
    let mut retired = pz_entity::RetiredComponents::new();
    let old = to.with(|own| own.runtime_mut().remove_type_unordered(liquid))?.map_err(runtime_error)?;
    if let Some(old) = old {
        retired.push_component(old);
    }
    {
        let mut body = moved.try_borrow_mut().map_err(|_| borrowed("FluidContainer"))?;
        drop(body.replace_owner(Some(&to.owner())));
    }
    to.with(|own| {
        own.mark_bound();
        own.runtime_mut().push_ref_if_absent(moved)
    })?
    .map_err(|e| runtime_error(e.error))?;
    pz_inventory::component_host::retire_components(retired);
    Ok(())
}

fn create_with(obj: &IsoObjectRef, script: Rc<RefCell<GameEntityScript>>) -> LuaResult<()> {
    let entity = script
        .try_borrow()
        .map_err(|_| borrowed("GameEntityScript"))?;
    let full = entity
        .full_name()
        .map_err(|e| LuaError::runtime(e.to_string()))?;
    let env = crate::bind_items::item_env();
    let ctx = env
        .entity()
        .ok_or_else(|| unsupported("map entity registries"))?;
    let master = {
        let body = obj.try_borrow().map_err(|_| borrowed("map entity"))?;
        if !body.components.is_empty() {
            return Err(LuaError::runtime(
                "Calling CreateEntity on entity that already has components",
            ));
        }
        let manager = crate::bind_sprites::manager()?;
        let sprites = manager.try_borrow().map_err(|_| borrowed("map sprites"))?;
        let sprite = body.sprite.try_read(&sprites).map_err(host_error)?;
        sprites.is_multi_square_master(
            entity.base.script_object_name(),
            sprite.as_ref().and_then(|s| s.name.as_deref()),
        )
    };
    // The furniture component classes have inherited empty onFirstCreation.
    // Classes with additional owner, connection or initialization effects
    // need their actual hooks before reaching this path.
    for entry in entity.component_scripts() {
        if !matches!(
            entry.component_type(),
            ComponentType::SpriteConfig
                | ComponentType::FluidContainer
                | ComponentType::ContextMenuConfig
                | ComponentType::CraftRecipe
                | ComponentType::UiConfig
                | ComponentType::CraftBench
                | ComponentType::CraftBenchSounds
                | ComponentType::SpriteOverlayConfig
                | ComponentType::WallCoveringConfig
                | ComponentType::Resources
                | ComponentType::DryingCraftLogic
        ) {
            return Err(unsupported(format!(
                "map factory lifecycle for {:?}",
                entry.component_type()
            )));
        }
    }
    let dictionary = crate::bind_world::try_with_world_read(|w| Ok(w.script_dictionary.clone()))
        .map_err(host_error)?;
    let lookup = |reg, name: &str| {
        let id = dictionary.id_of(reg, name)?;
        Some((id, dictionary.get(reg, id)?.script_version))
    };
    let values = create_from_script(
        &entity,
        &full,
        EntityKind::IsoObject {
            multi_square_master: master,
        },
        &mut FactoryInput {
            ctx,
            rng: &mut StandardRandom,
            dictionary: &lookup,
        },
    );
    drop(entity);
    let mut components = pz_inventory::item_components::ItemComponents::from_values_unowned(values)
        .map_err(|e| runtime_error(e.error))?;
    let owner = EntityOwner::from_ref(obj);
    let script_owner = EntityOwner::from_ref(&script);
    crate::component_gc::register_entity_script(&script)
        .map_err(|e| LuaError::runtime(format!("map entity script: {e:?}")))?;
    for entry in components.entry_slots() {
        let RuntimeEntryView::Live { kind, component } = entry else {
            unreachable!("factory produced an encoded component")
        };
        let mut body = component.borrow_mut();
        match kind {
            ComponentType::Script => {
                drop(
                    body.set_original_script_actual(false, full.clone(), &script_owner)
                        .map_err(runtime_error)?,
                );
            }
            ComponentType::FluidContainer => {
                body.initialize_fluid_data(ctx).map_err(runtime_error)?
            }
            _ => {}
        }
        drop(body.replace_owner(Some(&owner)));
    }
    components.mark_bound();
    {
        let mut body = obj
            .try_borrow_mut()
            .map_err(|_| borrowed("map entity components"))?;
        body.has_components = !components.is_empty();
        body.components = components;
    }
    pz_world::object_slot::observe_object(obj, class_of(obj)?);
    Ok(())
}

pub(super) fn register(thread: &mut Thread) {
    let class = crate::expose::expose_class(
        thread,
        "zombie.entity.GameEntityFactory",
        Some("java.lang.Object"),
    );
    class.static_fn("CreateIsoObjectEntity", |c| {
        let target = c.arg(0);
        let object = object_from_value(&target).ok_or_else(|| unsupported("expected IsoObject"))?;
        let script = handle_arg(c, 1)?.ok_or_else(|| unsupported("expected entity script"))?;
        create(&object.object, script)?;
        Ok(0)
    });
    class.static_fn("CreateIsoEntityFromCellLoading", |c| {
        let target = c.arg(0);
        let object = object_from_value(&target).ok_or_else(|| unsupported("expected IsoObject"))?;
        create_from_sprite(&object.object)?;
        Ok(0)
    });
    class.static_fn("TransferComponents", |c| {
        if let (Some(from), Some(to)) = (Holder::of(c, 0)?, Holder::of(c, 1)?) {
            transfer(&from, &to)?;
        }
        Ok(0)
    });
    let item = crate::expose::expose_class(thread, "zombie.inventory.InventoryItem", None);
    item.method("hasComponents", |c| {
        let item = crate::bind_items::item_arg(c, 0)?;
        let any = !item.try_borrow().map_err(|_| borrowed("InventoryItem"))?.components.is_empty();
        Ok(c.push(any))
    });
    let object = crate::expose::expose_class(thread, ISO_OBJECT, None);
    object.method("hasComponents", |c| {
        let any = !receiver_object(c)?.try_borrow().map_err(|_| borrowed("IsoObject"))?.components.is_empty();
        Ok(c.push(any))
    });
}

/// The chunk archive retains component blocks until their object has a
/// canonical square, sprite manager and the registries of the loaded save.
pub fn restore_components(
    obj: &IsoObjectRef,
    ctx: Option<&dyn pz_entity::EntityContext>,
) -> LuaResult<()> {
    let kinds = {
        let body = obj
            .try_borrow()
            .map_err(|_| borrowed("map furniture components"))?;
        body.components
            .entry_slots()
            .filter_map(|entry| {
                let RuntimeEntryView::Encoded(block) = entry else {
                    return None;
                };
                let kind = ComponentType::from_id(block.type_id());
                matches!(
                    kind,
                    ComponentType::SpriteConfig
                        | ComponentType::FluidContainer
                        | ComponentType::ContextMenuConfig
                        | ComponentType::CraftRecipe
                        | ComponentType::UiConfig
                        | ComponentType::CraftBench
                        | ComponentType::CraftBenchSounds
                        | ComponentType::SpriteOverlayConfig
                        | ComponentType::WallCoveringConfig
                        | ComponentType::Script
                )
                .then_some(kind)
            })
            .collect::<Vec<_>>()
    };
    if kinds.is_empty() {
        return Ok(());
    }
    let ctx = ctx.ok_or_else(|| unsupported("save entity registries"))?;
    let owner = EntityOwner::from_ref(obj);
    let mut retired = pz_entity::RetiredComponents::new();
    let result = (|| {
        for kind in kinds {
            let mut p = obj
                .try_borrow_mut()
                .map_err(|_| borrowed("saved furniture"))?
                .components
                .runtime_mut()
                .promote_encoded(kind, ctx)
                .map_err(runtime_error)?;
            if p.promoted {
                let mut component = p.component.borrow_mut();
                if let Some(old) = component.replace_owner(Some(&owner)) {
                    retired.push_owner(old);
                }
                if let Some(info) = component.script_info() {
                    if let Some(full) = info
                        .original_script
                        .clone()
                        .filter(|_| !info.original_is_item)
                    {
                        let sm = crate::bind_registry::shared_script_manager();
                        if let Some(script) =
                            sm.get::<GameEntityScript>(pz_scripts::ScriptType::Entity, &full)
                        {
                            let actual = EntityOwner::from_ref(&script);
                            if let Some(old) = component
                                .set_original_script_actual(false, full, &actual)
                                .map_err(runtime_error)?
                            {
                                retired.push_owner(old);
                            }
                        }
                    }
                }
            }
            retired.append(std::mem::take(&mut p.retired));
        }
        Ok(())
    })();
    pz_world::object_slot::observe_object(obj, class_of(obj)?);
    retired.push_owner(owner);
    pz_inventory::component_host::retire_components(retired);
    result
}
