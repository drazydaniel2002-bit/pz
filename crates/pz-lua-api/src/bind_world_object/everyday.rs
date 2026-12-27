//! The small questions and changes the menus and the timed actions make to
//! any object: what it is by its sprite, its key, its name, its colours, how
//! it is highlighted, and taking it off the map.

use super::*;
use crate::bind_misc_classes::Vector2;
use crate::bind_world::everyday_squares::{is_bush, is_grass, is_ore, is_stump};
use crate::expose::{bool_arg, int_arg, num_arg, str_arg, ClassBuilder};
use pz_kahlua::NativeCall;
use pz_world::objects::{IsoSpriteInstance, ObjectName, ObjectOutlineState, OverlaySprite, SpriteName};
use pz_world::square::EdgeFacing;
use pz_world::IsoObject;
use pz_world_states::StatesWorldAdapter;

type World<'a> = StatesWorldAdapter<'a>;

fn body<R>(c: &NativeCall<'_>, f: impl FnOnce(&mut IsoObject) -> R) -> LuaResult<R> {
    let object = receiver_object(c)?;
    let mut object = object.try_borrow_mut().map_err(|_| borrowed("IsoObject"))?;
    Ok(f(&mut object))
}

fn ask<R>(c: &NativeCall<'_>, f: impl FnOnce(&World<'_>, &IsoObject) -> R) -> LuaResult<R> {
    let object = receiver_object(c)?;
    crate::bind_climb::with_query_world(|w| {
        let object = object.try_borrow().map_err(|_| borrowed("IsoObject"))?;
        Ok(f(w, &object))
    })
}

fn yes(b: &ClassBuilder, name: &'static str, f: fn(&World<'_>, &IsoObject) -> bool) {
    b.method(name, move |c| {
        let v = ask(c, f)?;
        Ok(c.push(v))
    });
}

/// The square of the object and whether it still is one of its objects.
fn place(c: &NativeCall<'_>) -> LuaResult<Option<((i32, i32, i32), bool)>> {
    let this = c.arg(0);
    let object = object_from_value(&this).ok_or_else(|| LuaError::runtime("expected IsoObject receiver"))?;
    let Some((x, y, z)) = crate::bind_world::square_coords(&object_square(object)?) else { return Ok(None) };
    let there = crate::bind_world::with_cell_square(x, y, z, |sq| {
        sq.objects.iter().any(|o| o.ptr_eq_ref(&object.object))
    });
    Ok(Some(((x, y, z), there.unwrap_or(false))))
}

/// A change of how the object looks: it is kept and drawn again.
fn redrawn(c: &mut NativeCall<'_>) -> LuaResult<()> {
    let object = receiver_object(c)?;
    let Some((pos, true)) = place(c)? else { return Ok(()) };
    pz_world::square_mutation::try_flag_object_for_hot_save(&object).map_err(host_error)?;
    crate::world_actions::act(c.thread, None, |w| w.square_refreshed(pos))?;
    Ok(())
}

fn sprite_index(name: &str) -> LuaResult<Option<usize>> {
    let sprites = crate::bind_sprites::manager()?;
    let sprites = sprites.try_borrow().map_err(|_| borrowed("IsoSpriteManager"))?;
    Ok(sprites.named_map.get(name).copied())
}

fn color_info([r, g, b, a]: [f32; 4]) -> Value {
    Value::Object(crate::bind_core::LuaColorInfo::new(pz_core::core::ColorInfo::new(r, g, b, a)))
}

fn has_any(w: &World<'_>, o: &IsoObject, names: &[&str]) -> bool {
    names.iter().any(|n| w.env().obj_has_flag(o, n) || w.env().obj_has_prop(o, n))
}

fn is_type(w: &World<'_>, o: &IsoObject, names: &[&str]) -> bool {
    let t = &w.sprites.tables;
    w.env().metadata(o).is_some_and(|m| names.iter().any(|n| m.tile_type == t.object_type_from_string(n)))
}

const STAIRS_NORTH: [&str; 3] = ["stairsTN", "stairsMN", "stairsBN"];
const STAIRS_WEST: [&str; 3] = ["stairsTW", "stairsMW", "stairsBW"];
const NORTH: [&str; 7] = ["WallN", "DoorWallN", "WindowN", "windowN", "doorN", "HoppableN", "collideN"];
const WEST: [&str; 7] = ["WallW", "DoorWallW", "WindowW", "windowW", "doorW", "HoppableW", "collideW"];

/// `Surface` of the sprite, the height of its top in pixels.
fn surface(w: &World<'_>, o: &IsoObject) -> f32 {
    w.env().obj_prop(o, "Surface").and_then(|v| v.parse().ok()).unwrap_or(0.0)
}

/// The middle of the edge or of the square the object takes up.
fn facing_position(w: &World<'_>, o: &IsoObject) -> (f32, f32) {
    let (north, west) = (has_any(w, o, &NORTH), has_any(w, o, &WEST));
    match (north, west) {
        (true, false) => (0.5, 0.0),
        (false, true) => (0.0, 0.5),
        (true, true) => (0.0, 0.0),
        _ => (0.5, 0.5),
    }
}

/// `[player,] value...`: with a player when there is one more number than
/// the values need.
fn player_and(c: &NativeCall<'_>, values: usize) -> (Option<usize>, usize) {
    if matches!(c.arg(1), Value::Num(_)) && c.nargs() > values + 1 {
        (Some((int_arg(c, 1) & 3) as usize), 2)
    } else {
        (None, 1)
    }
}

fn painted(c: &NativeCall<'_>, f: impl FnOnce(&mut ObjectOutlineState)) -> LuaResult<()> {
    let object = receiver_object(c)?;
    f(&mut object.try_borrow_mut().map_err(|_| borrowed("IsoObject"))?.outline);
    pz_world::object_slot::outline_changed(&object);
    Ok(())
}

fn register_highlight(b: &ClassBuilder) {
    b.method("setHighlighted", |c| {
        // (on), (on, once), (player, on), (player, on, once)
        let numbered = matches!(c.arg(1), Value::Num(_));
        let (player, i) = if numbered { (Some((int_arg(c, 1) & 3) as usize), 2) } else { (None, 1) };
        // Without the second flag the original paints it for one frame.
        let (on, once) = (bool_arg(c, i), c.nargs() <= i + 1 || bool_arg(c, i + 1));
        painted(c, |o| o.set_painted(player, on, once))?;
        Ok(0)
    });
    b.method("isHighlighted", |c| {
        let player = c.arg(1).as_num().map(|n| n as usize & 3);
        let v = body(c, |o| player.map_or(o.outline.painted != 0, |p| o.outline.is_painted(p)))?;
        Ok(c.push(v))
    });
    b.method("setHighlightRenderOnce", |c| {
        let (player, i) = player_and(c, 1);
        let once = bool_arg(c, i);
        painted(c, |o| {
            let bits = player.map_or(0xFF, |p| 1 << p);
            o.painted_once = if once { o.painted_once | (bits & o.painted) } else { o.painted_once & !bits };
        })?;
        Ok(0)
    });
    b.method("setHighlightColor", |c| {
        let info = match (c.arg(1), c.arg(2)) {
            (Value::Object(_), _) => Some((None, crate::bind_characters::color_info_arg(c, 1)?)),
            (_, Value::Object(_)) => {
                Some((Some((int_arg(c, 1) & 3) as usize), crate::bind_characters::color_info_arg(c, 2)?))
            }
            _ => None,
        };
        let (player, rgba) = match info {
            Some((player, k)) => (player, [k.r, k.g, k.b, k.a]),
            None => {
                let (player, i) = player_and(c, 4);
                (player, [0, 1, 2, 3].map(|n| num_arg(c, i + n) as f32))
            }
        };
        let colour = ObjectOutlineState::color_to_abgr(rgba[0], rgba[1], rgba[2], rgba[3]);
        painted(c, |o| match player {
            Some(p) => o.paint[p] = colour,
            None => o.paint = [colour; 4],
        })?;
        Ok(0)
    });
    // Nothing fades here: the cutaway decides what is seen through.
    for name in ["getAlpha", "getTargetAlpha"] {
        b.method(name, |c| Ok(c.push(1.0)));
    }
    for name in ["setAlpha", "setTargetAlpha", "setAlphaAndTarget", "setAlphaToTarget", "setBlink", "setNoPicking"] {
        b.method(name, |_| Ok(0));
    }
}

fn register_sprite_questions(b: &ClassBuilder) {
    yes(b, "isFloor", |w, o| w.env().obj_has_flag(o, "solidfloor"));
    yes(b, "isStairsNorth", |w, o| is_type(w, o, &STAIRS_NORTH));
    yes(b, "isStairsWest", |w, o| is_type(w, o, &STAIRS_WEST));
    yes(b, "isStairsObject", |w, o| is_type(w, o, &STAIRS_NORTH) || is_type(w, o, &STAIRS_WEST));
    yes(b, "isWallN", |w, o| has_any(w, o, &["WallN", "WallNW"]));
    yes(b, "isWallW", |w, o| has_any(w, o, &["WallW", "WallNW"]));
    yes(b, "isWallSE", |w, o| has_any(w, o, &["WallSE"]));
    yes(b, "isWall", |w, o| has_any(w, o, &["WallN", "WallW", "WallNW", "WallSE"]));
    b.method("isHoppable", |c| {
        let side = crate::bind_edge_facing::name_of(&c.arg(1)).map(|n| {
            if n == "NORTH_SOUTH" { EdgeFacing::NorthSouth } else { EdgeFacing::EastWest }
        });
        let v = ask(c, |w, o| {
            let is = o.get_hoppable_direction(w.sprites);
            is.is_some() && (side.is_none() || is == side)
        })?;
        Ok(c.push(v))
    });
    yes(b, "isNorthHoppable", |w, o| o.get_hoppable_direction(w.sprites) == Some(EdgeFacing::NorthSouth));
    yes(b, "isWindowFrame", |w, o| o.get_window_frame_direction(w.sprites).is_some());
    yes(b, "isBush", is_bush);
    yes(b, "isGrass", is_grass);
    yes(b, "isGrassLike", is_grass);
    yes(b, "isStump", is_stump);
    yes(b, "isOre", is_ore);
    yes(b, "isOres", is_ore);
    yes(b, "isTent", |w, o| {
        w.env().sprite_name(o).is_some_and(|n| n.starts_with("camping_") || n.starts_with("TileIsoTent"))
    });
    yes(b, "isTableSurface", |w, o| w.env().obj_has_prop(o, "IsTable"));
    yes(b, "isTableTopObject", |w, o| w.env().obj_has_prop(o, "IsTableTop"));
    yes(b, "isMovedThumpable", |_, o| o.moved_thumpable);
    yes(b, "hasOverlaySprite", |_, o| o.overlay_sprite.is_some());
    yes(b, "hasAttachedAnimSprites", |_, o| o.attached_anim_sprite.as_ref().is_some_and(|a| !a.is_empty()));
    yes(b, "hasSpriteGrid", |w, o| w.env().metadata(o).is_some_and(|m| m.sprite_grid.is_some()));
    yes(b, "haveSheetRope", |_, o| o.sheet_rope);
    b.method("hasProperty", |c| {
        let name = str_arg(c, 1).unwrap_or_default();
        let v = ask(c, |w, o| has_any(w, o, &[&name]))?;
        Ok(c.push(v))
    });
    for (name, any_case) in [("propertyEquals", false), ("propertyEqualsIgnoreCase", true)] {
        b.method(name, move |c| {
            let (name, want) = (str_arg(c, 1).unwrap_or_default(), str_arg(c, 2).unwrap_or_default());
            let v = ask(c, |w, o| {
                w.env().obj_prop(o, &name).is_some_and(|v| {
                    if any_case { v.eq_ignore_ascii_case(&want) } else { v == *want }
                })
            })?;
            Ok(c.push(v))
        });
    }
    for (name, table) in [("getSurfaceOffset", true), ("getSurfaceNormalOffset", true), ("getSurfaceOffsetNoTable", false)] {
        b.method(name, move |c| {
            let n = ask(c, |w, o| if table || !w.env().obj_has_prop(o, "IsTable") { surface(w, o) } else { 0.0 })?;
            Ok(c.push(f64::from(n)))
        });
    }
    for name in ["getFacing", "getDir"] {
        b.method(name, |c| {
            let facing = ask(c, |w, o| w.env().obj_prop(o, "Facing"))?;
            let v = facing.map_or(Value::Nil, |d| crate::expose::enum_value(crate::bind_iso_enums::ISO_DIRECTIONS, &d));
            Ok(c.push(v))
        });
    }
    for name in ["getFacingPosition", "getFacingPositionAlt"] {
        b.method(name, |c| {
            let (dx, dy) = ask(c, facing_position)?;
            let (x, y) = place(c)?.map_or((0, 0), |((x, y, _), _)| (x, y));
            let v = Vector2::out(&c.arg(1), x as f32 + dx, y as f32 + dy);
            Ok(c.push(v))
        });
    }
    b.method("getHoppableDirection", |c| {
        let side = ask(c, |w, o| o.get_hoppable_direction(w.sprites))?;
        let v = side.map_or(Value::Nil, |s| crate::bind_edge_facing::value_of(c.thread, s == EdgeFacing::NorthSouth));
        Ok(c.push(v))
    });
    for name in ["getTextureName", "getTile"] {
        b.method(name, |c| {
            let v = ask(c, |w, o| w.env().sprite_name(o))?;
            Ok(c.push(v.map_or(Value::Nil, |n| Value::str(&n))))
        });
    }
    b.method("getSpriteGrid", |c| {
        let this = c.arg(0);
        let sprite = c.thread.table_get(&this, &Value::str("getSprite"))?;
        let sprite = c.thread.call1(&sprite, &[this])?;
        if sprite.is_nil() {
            return Ok(c.push(Value::Nil));
        }
        let grid = c.thread.table_get(&sprite, &Value::str("getSpriteGrid"))?;
        let grid = c.thread.call1(&grid, &[sprite])?;
        Ok(c.push(grid))
    });
}

fn register_fields(b: &ClassBuilder) {
    // `isType(IsoObjectType)`.
    b.method("isType", |c| {
        let wanted = match c.arg(1) {
            Value::Object(o) => o.as_any().downcast_ref::<crate::expose::JavaEnum>().map(|e| e.name.to_string()),
            _ => None,
        };
        let v = match wanted {
            Some(name) => ask(c, |w, o| is_type(w, o, &[&name]))?,
            None => false,
        };
        Ok(c.push(v))
    });
    // A composter tells the others of itself: nobody to tell.
    b.method("syncCompost", |_| Ok(0));
    b.method("getObjectName", |c| {
        let name = body(c, |o| match &o.kind {
            ObjectKind::Object => "IsoObject",
            kind => kind.native_class_name().rsplit('.').next().unwrap_or("IsoObject").trim_start_matches("Iso"),
        })?;
        Ok(c.push(name))
    });
    b.method("getKeyId", |c| {
        let v = body(c, |o| o.key_id)?;
        Ok(c.push(v))
    });
    b.method("setKeyId", |c| {
        let id = int_arg(c, 1);
        body(c, |o| o.key_id = id)?;
        Ok(0)
    });
    b.method("setMovedThumpable", |c| {
        let v = bool_arg(c, 1);
        body(c, |o| o.moved_thumpable = v)?;
        Ok(0)
    });
    b.method("SetName", |c| {
        let name = str_arg(c, 1).map(|n| ObjectName::Str(n.to_string()));
        body(c, |o| o.name = name)?;
        Ok(0)
    });
    b.method("getRenderYOffset", |c| {
        let v = body(c, |o| o.render_y_offset)?;
        Ok(c.push(f64::from(v)))
    });
    b.method("setRenderYOffset", |c| {
        let v = num_arg(c, 1) as f32;
        body(c, |o| o.render_y_offset = v)?;
        redrawn(c)?;
        Ok(0)
    });
    b.method("setCustomColor", |c| {
        let colour = match c.arg(1) {
            Value::Nil => None,
            Value::Object(_) => {
                let k = crate::bind_characters::color_info_arg(c, 1)?;
                Some([k.r, k.g, k.b])
            }
            _ => Some([1, 2, 3].map(|i| num_arg(c, i) as f32)),
        };
        body(c, |o| o.custom_color = colour)?;
        redrawn(c)?;
        Ok(0)
    });
    b.method("getCustomColor", |c| {
        let v = body(c, |o| o.custom_color)?;
        Ok(c.push(v.map_or(Value::Nil, |[r, g, b]| color_info([r, g, b, 1.0]))))
    });
    b.method("setOverlaySprite", |c| {
        let name = str_arg(c, 1).filter(|n| !n.is_empty());
        let color = matches!(c.arg(2), Value::Num(_)).then(|| [2, 3, 4, 5].map(|i| num_arg(c, i) as f32));
        let new = name.map(|n| OverlaySprite { name: SpriteName::Str(n.to_string()), color });
        let changed = body(c, |o| {
            let changed = o.overlay_sprite != new;
            o.overlay_sprite = new;
            changed
        })?;
        if changed {
            redrawn(c)?;
        }
        Ok(c.push(changed))
    });
    b.method("setOverlaySpriteColor", |c| {
        let color = [1, 2, 3, 4].map(|i| num_arg(c, i) as f32);
        body(c, |o| {
            if let Some(overlay) = &mut o.overlay_sprite {
                overlay.color = Some(color);
            }
        })?;
        redrawn(c)?;
        Ok(0)
    });
    b.method("getOverlaySpriteColor", |c| {
        let v = body(c, |o| o.overlay_sprite.as_ref().and_then(|s| s.color))?;
        Ok(c.push(v.map_or(Value::Nil, color_info)))
    });
    b.method("getAttachedAnimSpriteCount", |c| {
        let n = body(c, |o| o.attached_anim_sprite.as_ref().map_or(0, Vec::len))?;
        Ok(c.push(n as f64))
    });
    for name in ["RemoveAttachedAnims", "clearAttachedAnimSprite"] {
        b.method(name, |c| {
            body(c, |o| o.attached_anim_sprite = None)?;
            redrawn(c)?;
            Ok(0)
        });
    }
    b.method("RemoveAttachedAnim", |c| {
        let i = int_arg(c, 1);
        body(c, |o| {
            if let Some(list) = &mut o.attached_anim_sprite {
                if usize::try_from(i).is_ok_and(|i| i < list.len()) {
                    list.remove(i as usize);
                }
            }
        })?;
        redrawn(c)?;
        Ok(0)
    });
    b.method("addAttachedAnimSpriteByName", |c| {
        if let Some(sprite) = str_arg(c, 1).map_or(Ok(None), |n| sprite_index(&n))? {
            body(c, |o| o.attached_anim_sprite.get_or_insert_default().push(IsoSpriteInstance::new(sprite)))?;
            redrawn(c)?;
        }
        Ok(0)
    });
    b.method("cleanWallBlood", |c| {
        body(c, |o| o.wall_blood_splats = None)?;
        redrawn(c)?;
        Ok(0)
    });
}

/// Every container of the object.
fn containers(c: &NativeCall<'_>) -> LuaResult<Vec<pz_inventory::shared::ContainerRef>> {
    let object = receiver_object(c)?;
    if object.try_borrow().map_err(|_| borrowed("IsoObject"))?.container_count() == 0 {
        return Ok(Vec::new());
    }
    let (main, others) = object_containers(&c.arg(0), &object)?;
    Ok(main.into_iter().chain(others).collect())
}

fn register_containers(b: &ClassBuilder) {
    b.method("setExplored", |c| {
        let v = bool_arg(c, 1);
        for held in containers(c)? {
            held.borrow_mut().explored = v;
        }
        Ok(0)
    });
    b.method("isObjectNoContainerOrEmpty", |c| {
        let v = containers(c)?.iter().all(|held| held.borrow().items.is_empty());
        Ok(c.push(v))
    });
    b.method("isFridgeOrFreezer", |c| {
        let v = containers(c)?.iter().any(|held| {
            let kind = &held.borrow().kind;
            kind == "fridge" || kind == "freezer"
        });
        Ok(c.push(v))
    });
    // `(item or type [, random rotation])`: on the table, not on the floor.
    for name in ["addItemToObjectSurface", "spawnItemToObjectSurface"] {
        b.method(name, |c| {
            let Some(((x, y, z), _)) = place(c)? else { return Ok(c.push(Value::Nil)) };
            let height = f64::from(ask(c, surface)?) / 96.0;
            let square = crate::bind_world::square_value(x, y, z);
            let add = c.thread.table_get(&square, &Value::str("AddWorldInventoryItem"))?;
            let args = [square, c.arg(1), Value::Num(0.5), Value::Num(0.5), Value::Num(height)];
            let item = c.thread.call1(&add, &args)?;
            Ok(c.push(item))
        });
    }
}

pub(super) fn register(b: &ClassBuilder) {
    register_highlight(b);
    register_sprite_questions(b);
    register_fields(b);
    register_containers(b);

    // ---- on the map ----
    b.method("isExistInTheWorld", |c| {
        let v = place(c)?.is_some_and(|(_, there)| there);
        Ok(c.push(v))
    });
    b.method("removeFromSquare", |c| {
        if let Some((pos, true)) = place(c)? {
            let object = receiver_object(c)?;
            let gone = crate::bind_map_objects::PlacedTile::Remove { object, transmit: false, safe: Some(false) };
            crate::bind_map_objects::apply_tile(c.thread, pos, gone)?;
        }
        Ok(0)
    });
    // The object leaves the lists of the world when it leaves its square;
    // it comes back to them when a square takes it.
    for name in ["removeFromWorld", "removeFromWorldToMeta", "addToWorld"] {
        b.method(name, |_| Ok(0));
    }
    b.method("getSpecialObjectIndex", |c| {
        let id = body(c, |o| o.id)?;
        let n = match place(c)? {
            Some(((x, y, z), true)) => crate::bind_world::with_cell_square(x, y, z, |sq| {
                sq.special_objects.iter().position(|&i| i == id)
            })
            .flatten(),
            _ => None,
        };
        Ok(c.push(n.map_or(-1.0, |n| n as f64)))
    });
    for name in ["getMovingObjectIndex", "getStaticMovingObjectIndex"] {
        b.method(name, |c| Ok(c.push(-1)));
    }
    // One machine plays: what the original sends to the others is only kept.
    for name in [
        "transmitUpdatedSprite",
        "transmitUpdatedSpriteToServer",
        "transmitCustomColorToClients",
        "sync",
        "syncIsoObject",
        "sendObjectChange",
        "flagForHotSave",
        "invalidateVispolyChunkLevel",
    ] {
        b.method(name, |c| {
            redrawn(c)?;
            Ok(0)
        });
    }
}
