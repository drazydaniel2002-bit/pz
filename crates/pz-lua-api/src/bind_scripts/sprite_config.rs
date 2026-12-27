//! What a thing that is built looks like: `SpriteConfigManager.ObjectInfo`
//! with its faces and their tiles, and the `SpriteConfigScript` they come
//! from. An `ObjectInfo` retains the script used to parse its faces.
use super::*;
use crate::expose::int_arg;
use pz_scripts::objects::entity::components::spriteconfig::{get_face_id_for_string, FaceScript, SpriteConfigScript};
use pz_world::sprite::SpriteConfigInfo;
use std::collections::HashMap;
use std::rc::Weak;

const MANAGER: &str = "zombie.entity.components.spriteconfig.SpriteConfigManager";
const INFO: &str = "zombie.entity.components.spriteconfig.SpriteConfigManager$ObjectInfo";
const FACE_INFO: &str = "zombie.entity.components.spriteconfig.SpriteConfigManager$FaceInfo";
const TILE_INFO: &str = "zombie.entity.components.spriteconfig.SpriteConfigManager$TileInfo";
const SCRIPT: &str = "zombie.scripting.entity.components.spriteconfig.SpriteConfigScript";
const FACE_SCRIPT: &str = "zombie.scripting.entity.components.spriteconfig.SpriteConfigScript$FaceScript";

struct ObjectInfo {
    info: Rc<SpriteConfigInfo>,
    parent: ScriptHandle,
    component_index: usize,
    /// Its faces, by number, as Lua has been given them: Lua compares them.
    faces: RefCell<HashMap<i32, Value>>,
}

/// One way it can be turned. Scripts do not change once the game has them, so
/// it is a copy.
struct Face {
    class: &'static str,
    name: String,
    size: [i32; 3],
    light: [i32; 3],
    /// By level, row and column; `None` where the row has no such column.
    tiles: Vec<Option<Value>>,
}

#[derive(Clone)]
struct Tile {
    sprite: Option<String>,
    empty: bool,
    blocks: bool,
    at: [i32; 3],
}

macro_rules! lua_object {
    ($t:ty, |$s:ident| $class:expr) => {
        impl LuaObject for $t {
            fn class_name(&self) -> &str {
                let $s = self;
                $class
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
    };
}
lua_object!(ObjectInfo, |_s| INFO);
lua_object!(Face, |s| s.class);
lua_object!(Tile, |_s| TILE_INFO);

fn face_value(face: &FaceScript, class: &'static str) -> Value {
    let size = [face.total_width(), face.total_height(), face.z_layers() as i32];
    let mut tiles = Vec::new();
    for z in 0..size[2] {
        for y in 0..size[1] {
            for x in 0..size[0] {
                let tile = face.layer(z as usize).and_then(|l| l.row(y as usize)).and_then(|r| r.tile(x as usize));
                tiles.push(tile.map(|t| {
                    Value::Object(Rc::new(Tile {
                        sprite: t.tile_name().filter(|n| !n.is_empty()).map(str::to_string),
                        empty: t.is_empty_space(),
                        blocks: t.is_blocks_square(),
                        at: [x, y, z],
                    }))
                }));
            }
        }
    }
    let light = [face.lightsource_offset_x(), face.lightsource_offset_y(), face.lightsource_offset_z()];
    Value::Object(Rc::new(Face { class, name: face.face_name(), size, light, tiles }))
}

/// A face by its number, or by its name (`"n"`, `"w_open"`).
fn face_id(c: &NativeCall<'_>) -> i32 {
    match c.arg(1) {
        Value::Str(s) => get_face_id_for_string(&s),
        _ => int_arg(c, 1),
    }
}

fn on<T: 'static, R>(c: &NativeCall<'_>, f: impl FnOnce(&T) -> LuaResult<R>) -> LuaResult<R> {
    let receiver = c.arg(0);
    let Value::Object(receiver) = &receiver else { return Err(npe()) };
    f(receiver.as_any().downcast_ref::<T>().ok_or_else(npe)?)
}

/// Where a component sits in its entity.
fn component_index(entity: &ScriptHandle, wanted: ComponentType) -> LuaResult<Option<usize>> {
    entity.read(|s: &GameEntityScript| s.component_scripts().iter().position(|c| c.component_type() == wanted))
}

type Handles = Rc<RefCell<HashMap<usize, Weak<ObjectInfo>>>>;

/// The one `ObjectInfo` Lua knows for a thing that can be built.
fn info_value(sm: &ScriptManager, handles: &Handles, info: Rc<SpriteConfigInfo>) -> LuaResult<Value> {
    let key = Rc::as_ptr(&info) as usize;
    if let Some(handle) = handles.borrow().get(&key).and_then(Weak::upgrade) {
        return Ok(Value::Object(handle));
    }
    let script = sm.get_script(ScriptType::Entity, &info.entity_name).ok_or_else(gone)?;
    let parent = ScriptHandle::new(script, GAME_ENTITY_SCRIPT_CLASS);
    let component_index = component_index(&parent, ComponentType::SpriteConfig)?.ok_or_else(gone)?;
    let handle = Rc::new(ObjectInfo { info, parent, component_index, faces: RefCell::default() });
    handles.borrow_mut().insert(key, Rc::downgrade(&handle));
    Ok(Value::Object(handle))
}

thread_local! {
    static HANDLES: Handles = Handles::default();
}

/// The `ObjectInfo` of the entity whose own recipe this is.
pub(crate) fn info_of_recipe(sm: &ScriptManager, recipe: &ScriptRef) -> LuaResult<Value> {
    let Some(entity) = entity_of_recipe(sm, recipe) else { return Ok(Value::Nil) };
    let sprites = crate::bind_sprites::manager()?;
    let info = {
        let sprites = sprites.try_borrow().map_err(|_| busy())?;
        let of_it = |i: &&Rc<SpriteConfigInfo>| {
            sm.get_script(ScriptType::Entity, &i.entity_name).is_some_and(|s| s.ptr_eq(&entity))
        };
        sprites.sprite_configs.values().find(of_it).cloned()
    };
    match info {
        Some(info) => HANDLES.with(|h| info_value(sm, h, info)),
        None => Ok(Value::Nil),
    }
}

/// The entity a recipe of the building window makes.
pub(crate) fn entity_of_recipe(sm: &ScriptManager, recipe: &ScriptRef) -> Option<ScriptRef> {
    buildable_recipes(sm).into_iter().map(|(entity, _)| entity).find(|e| entity_recipe(e).is_some_and(|r| r.ptr_eq(recipe)))
}

/// Where the tile that stands for the whole of a thing of several tiles is,
/// seen from the tile `sprite`, and its sprite. `None` when the sprite is of no
/// such thing.
pub(crate) fn master_tile(sprite: &str) -> LuaResult<Option<([i32; 3], String)>> {
    let sprites = crate::bind_sprites::manager()?;
    let info = sprites.try_borrow().map_err(|_| busy())?.sprite_configs.get(sprite).cloned();
    let Some(info) = info else { return Ok(None) };
    let Some(entity) = crate::bind_registry::shared_script_manager().get_script(ScriptType::Entity, &info.entity_name)
    else {
        return Ok(None);
    };
    let entity = entity.downcast::<GameEntityScript>().ok_or_else(gone)?;
    let entity = entity.borrow();
    let Some(script) = entity.component::<SpriteConfigScript>(ComponentType::SpriteConfig) else { return Ok(None) };
    for face in (0..16).filter_map(|id| script.face(id)) {
        let (mut here, mut master) = (None, None);
        for z in 0..face.z_layers() {
            for y in 0..face.total_height() {
                for x in 0..face.total_width() {
                    let tile = face.layer(z).and_then(|l| l.row(y as usize)).and_then(|r| r.tile(x as usize));
                    let Some(name) = tile.and_then(|t| t.tile_name()).filter(|n| !n.is_empty()) else { continue };
                    let at = [x, y, z as i32];
                    if name == sprite {
                        here = Some(at);
                    }
                    if info.tile_is_master(name) == Some(true) && master.is_none() {
                        master = Some((at, name.to_string()));
                    }
                }
            }
        }
        if let (Some(here), Some((at, name))) = (here, master) {
            return Ok(Some(([at[0] - here[0], at[1] - here[1], at[2] - here[2]], name)));
        }
    }
    Ok(None)
}

pub(super) fn register(thread: &mut Thread, sm: &Rc<ScriptManager>) {
    let manager = expose_class(thread, MANAGER, Some("java.lang.Object"));
    HANDLES.with(|h| h.borrow_mut().clear());
    for (method, by_sprite) in [("GetObjectInfo", false), ("getObjectInfoFromSprite", true)] {
        let sm = sm.clone();
        manager.static_fn(method, move |c| {
            let Some(name) = str_arg(c, 0) else {
                return Ok(c.push(Value::Nil));
            };
            let sprites = crate::bind_sprites::manager()?;
            let info = {
                let sprites = sprites.try_borrow().map_err(|_| busy())?;
                let infos = if by_sprite { &sprites.sprite_config_for_tile } else { &sprites.sprite_configs };
                infos.get(name.as_ref()).cloned()
            };
            let v = match info {
                Some(info) => HANDLES.with(|h| info_value(&sm, h, info))?,
                None => Value::Nil,
            };
            Ok(c.push(v))
        });
    }
    {
        let sm = sm.clone();
        manager.static_fn("GetObjectInfoList", move |c| {
            let sprites = crate::bind_sprites::manager()?;
            let mut infos: Vec<_> = {
                let sprites = sprites.try_borrow().map_err(|_| busy())?;
                sprites.sprite_configs.iter().map(|(n, i)| (n.to_string(), i.clone())).collect()
            };
            infos.sort_by(|a, b| a.0.cmp(&b.0));
            let list: LuaResult<Vec<_>> =
                infos.into_iter().map(|(_, i)| HANDLES.with(|h| info_value(&sm, h, i))).collect();
            Ok(c.push(crate::bind_java_util::list_value(list?)))
        });
    }
    let info = expose_class(thread, INFO, Some("java.lang.Object"));
    info.method("getScript", |c| {
        let v = on(c, |i: &ObjectInfo| component_value(&i.parent, i.component_index))?;
        Ok(c.push(v))
    });
    // The component that holds the recipe; nil for a thing nobody builds.
    info.method("getRecipe", |c| {
        let v = on(c, |i: &ObjectInfo| {
            let index = component_index(&i.parent, ComponentType::CraftRecipe)?;
            index.map_or(Ok(Value::Nil), |n| component_value(&i.parent, n))
        })?;
        Ok(c.push(v))
    });
    info.method("getName", |c| {
        let v = on(c, |i: &ObjectInfo| {
            Ok(Value::str(&i.parent.root.name()))
        })?;
        Ok(c.push(v))
    });
    info.method("getFace", |c| {
        let id = face_id(c);
        let v = on(c, |i: &ObjectInfo| {
            if let Some(v) = i.faces.borrow().get(&id) {
                return Ok(v.clone());
            }
            let index = i.component_index;
            let v = i.parent.read(|e: &GameEntityScript| {
                let script = e.component_scripts().get(index)?.as_any().downcast_ref::<SpriteConfigScript>()?;
                let face = usize::try_from(id).ok().and_then(|id| script.face(id))?;
                Some(face_value(face, FACE_INFO))
            })?;
            let v = v.unwrap_or(Value::Nil);
            i.faces.borrow_mut().insert(id, v.clone());
            Ok(v)
        })?;
        Ok(c.push(v))
    });
    for class in [FACE_INFO, FACE_SCRIPT] {
        faces(&expose_class(thread, class, Some("java.lang.Object")));
    }
    let tile = expose_class(thread, TILE_INFO, Some("java.lang.Object"));
    tile.method("getSpriteName", |c| {
        let v = on(c, |t: &Tile| Ok(t.sprite.as_deref().map_or(Value::Nil, Value::str)))?;
        Ok(c.push(v))
    });
    tile.method("isBlocking", |c| {
        let v = on(c, |t: &Tile| Ok(t.blocks))?;
        Ok(c.push(v))
    });
    tile.method("isEmpty", |c| {
        let v = on(c, |t: &Tile| Ok(t.empty))?;
        Ok(c.push(v))
    });
    for (i, name) in ["getX", "getY", "getZ"].into_iter().enumerate() {
        tile.method(name, move |c| {
            let v = on(c, |t: &Tile| Ok(t.at[i]))?;
            Ok(c.push(v))
        });
    }
    script(thread);
}

fn faces(b: &ClassBuilder) {
    b.method("getFaceName", |c| {
        let v = on(c, |f: &Face| Ok(Value::str(&f.name)))?;
        Ok(c.push(v))
    });
    for (i, names) in [["getWidth", "getTotalWidth"], ["getHeight", "getTotalHeight"], ["getzLayers", "getZLayers"]]
        .into_iter()
        .enumerate()
    {
        for name in names {
            b.method(name, move |c| {
                let v = on(c, |f: &Face| Ok(f.size[i]))?;
                Ok(c.push(v))
            });
        }
    }
    for (i, name) in ["getLightsourceOffsetX", "getLightsourceOffsetY", "getLightsourceOffsetZ"].into_iter().enumerate() {
        b.method(name, move |c| {
            let v = on(c, |f: &Face| Ok(f.light[i]))?;
            Ok(c.push(v))
        });
    }
    b.method("getTileInfo", |c| {
        let at = [int_arg(c, 1), int_arg(c, 2), int_arg(c, 3)];
        let v = on(c, |f: &Face| {
            let inside = (0..3).all(|i| at[i] >= 0 && at[i] < f.size[i]);
            let i = (at[2] * f.size[1] + at[1]) * f.size[0] + at[0];
            Ok(if inside { f.tiles[i as usize].clone() } else { None })
        })?;
        Ok(c.push(v.unwrap_or(Value::Nil)))
    });
}

fn script(thread: &mut Thread) {
    type S = SpriteConfigScript;
    let b = &expose_class(thread, SCRIPT, Some("java.lang.Object"));
    let text = |v: Option<&str>| v.filter(|v| !v.is_empty()).map(str::to_string);
    get(b, "getName", |_: &S| "SpriteConfig");
    get(b, "getHealth", |s: &S| s.health());
    get(b, "getSkillBaseHealth", |s: &S| s.skill_base_health());
    get(b, "getBonusHealth", |s: &S| s.bonus_health());
    get(b, "getLightRadius", |s: &S| s.light_radius());
    get(b, "isProp", |s: &S| s.is_prop());
    get(b, "isPole", |s: &S| s.is_pole());
    get(b, "isValid", |s: &S| s.is_valid());
    get(b, "isSingleFace", |s: &S| s.is_single_face());
    get(b, "isMultiTile", |s: &S| s.is_multi_tile());
    get(b, "getIsThumpable", |s: &S| s.is_thumpable());
    get(b, "getDontNeedFrame", |s: &S| s.dont_need_frame());
    get(b, "getNeedWindowFrame", |s: &S| s.need_window_frame());
    get(b, "getNeedToBeAgainstWall", |s: &S| s.need_to_be_against_wall());
    get(b, "getCanBePadlocked", |s: &S| s.can_be_padlocked());
    get(b, "getBreakSound", |s: &S| s.break_sound().to_string());
    get(b, "getCornerSprite", move |s: &S| text(s.corner_sprite()));
    get(b, "getLightsourceItem", move |s: &S| text(s.lightsource_item()));
    get(b, "getLightsourceFuel", move |s: &S| text(s.lightsource_fuel()));
    get(b, "getDebugItem", move |s: &S| text(s.debug_item()));
    get(b, "getOnCreate", move |s: &S| text(s.on_create()));
    get(b, "getOnIsValid", move |s: &S| text(s.on_is_valid()));
    get(b, "getTimedActionOnIsValid", move |s: &S| text(s.timed_action_on_is_valid()));
    let names = |v: &[String]| crate::bind_java_util::list_value(v.iter().map(|s| Value::str(s)).collect());
    get(b, "getPreviousStages", move |s: &S| names(s.previous_stages()));
    get(b, "getAllTileNames", move |s: &S| names(s.all_tile_names()));
    get(b, "getLightsourceTagItem", move |s: &S| s.lightsource_tag_item().map_or(Value::Nil, names));
    b.method("getFace", |c| {
        let id = face_id(c);
        let v = this_handle(c)?.read(|s: &S| {
            usize::try_from(id).ok().and_then(|id| s.face(id)).map(|f| face_value(f, FACE_SCRIPT))
        })?;
        Ok(c.push(v.unwrap_or(Value::Nil)))
    });
    // The entity's script, whatever part of it one has.
    for class in [SCRIPT, CRAFT_RECIPE_COMPONENT_CLASS] {
        expose_class(thread, class, None).method("getParent", |c| {
            let v = script_value(Some(&this_handle(c)?.root));
            Ok(c.push(v))
        });
    }
}
