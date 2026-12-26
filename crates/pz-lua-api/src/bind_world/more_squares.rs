//! The questions about a square that the drawing editor, the corpse menus
//! and the timed actions ask: its visibility numbers, its matrices, what it
//! hides, what stands against it, and laying a corpse on it.

use super::*;
use pz_world::objects::ObjectKind;
use pz_world::square::{get_matrix_bit, IsoDirections};
use pz_world::IsoGridSquare;

use crate::item_tooltip::chr::call_or;

fn on<R>(c: &NativeCall<'_>, f: impl FnOnce(&IsoGridSquare) -> R) -> LuaResult<Option<R>> {
    let (x, y, z) = self_square(c)?;
    Ok(with_cell_square(x, y, z, f))
}

fn direction(v: &Value) -> Option<IsoDirections> {
    let Value::Object(o) = v else { return None };
    IsoDirections::from_name(&o.to_lua_string())
}

/// How bright the player sees the square, from 0 (black) to 1.
fn brightness(c: &NativeCall<'_>) -> LuaResult<f32> {
    let (x, y, z) = self_square(c)?;
    let player = int_arg(c, 1).clamp(0, 3);
    let light = square_queries::square_lighting(player, x, y, z);
    Ok(if light.vis & 2 != 0 { light.light_level } else { 0.0 })
}

pub(super) fn register(b: &ClassBuilder) {
    for (name, bit) in [("getCanSee", 2u8), ("getSeen", 1)] {
        get(b, name, move |c| {
            let (x, y, z) = self_square(c)?;
            let player = int_arg(c, 1).clamp(0, 3);
            Ok((square_queries::square_lighting(player, x, y, z).vis & bit != 0).into())
        });
    }
    // The engine lights a square at once: where it is going and where it is
    // are the same value.
    for name in ["getDarkMulti", "getTargetDarkMulti"] {
        get(b, name, |c| Ok(Value::Num(f64::from(brightness(c)?))));
    }
    // One of the square's eight corners, as a packed grey.
    get(b, "getVertLight", |c| {
        let (x, y, z) = self_square(c)?;
        let player = int_arg(c, 2).clamp(0, 3);
        let v = (square_queries::square_lighting(player, x, y, z).light_level.clamp(0.0, 1.0) * 255.0) as i32;
        Ok(Value::from(0xff000000u32 as i32 | v << 16 | v << 8 | v))
    });
    type Matrix = fn(&IsoGridSquare) -> i32;
    for (name, matrix) in [
        ("getCollideMatrix", (|s| s.collide_matrix) as Matrix),
        ("getPathMatrix", |s| s.path_matrix),
        ("getVisionMatrix", |s| s.vision_matrix),
    ] {
        get(b, name, move |c| {
            let (dx, dy, dz) = (int_arg(c, 1), int_arg(c, 2), int_arg(c, 3));
            let inside = [dx, dy, dz].iter().all(|d| (-1..=1).contains(d));
            Ok((inside && on(c, |s| get_matrix_bit(matrix(s), dx + 1, dy + 1, dz + 1))?.unwrap_or(true)).into())
        });
    }
    // `getTileInDirection(dir)` and `getAdjacentPathSquare(dir)`; the second
    // only where one can walk to it.
    for (name, walk) in [("getTileInDirection", false), ("getAdjacentPathSquare", true)] {
        get(b, name, move |c| {
            let (x, y, z) = self_square(c)?;
            let Some(dir) = direction(&c.arg(1)) else { return Ok(Value::Nil) };
            let (dx, dy) = dir.delta();
            let blocked = walk && on(c, |s| get_matrix_bit(s.path_matrix, dx + 1, dy + 1, 1))?.unwrap_or(true);
            Ok(if blocked { Value::Nil } else { square_value(x + dx, y + dy, z) })
        });
    }
    get(b, "getRoofHideBuilding", |c| {
        let building = on(c, |s| s.roof_hide_building)?.flatten();
        Ok(building.map(runtime_rooms::building_value).transpose()?.unwrap_or_default())
    });
    get(b, "isSameStaircase", |c| {
        let (x, y, z) = self_square(c)?;
        let (ox, oy, oz) = (int_arg(c, 1), int_arg(c, 2), int_arg(c, 3));
        crate::bind_climb::with_query_world(|w| {
            let stairs = |x, y| w.cell.get_grid_square(x, y, z).is_some_and(|s| s.borrow().has_stairs(w.sprites));
            let line = |same: bool, from: i32, to: i32, at: &dyn Fn(i32) -> bool| {
                same && (from - to).abs() <= 2 && (from.min(to)..=from.max(to)).all(at)
            };
            Ok((oz == z && (line(x == ox, y, oy, &|v| stairs(x, v)) || line(y == oy, x, ox, &|v| stairs(v, y)))).into())
        })
    });
    // `isNotBlocked(countOtherCharacters)`: nothing solid on it.
    get(b, "isNotBlocked", |c| {
        let (x, y, z) = self_square(c)?;
        let others = bool_arg(c, 1);
        crate::bind_climb::with_query_world(|w| {
            let Some(square) = w.cell.get_grid_square(x, y, z) else { return Ok(false.into()) };
            let s = square.borrow();
            Ok((!s.is_solid(w.sprites) && !s.is_solid_trans(w.sprites) && !(others && !s.moving_objects.is_empty())).into())
        })
    });
    get(b, "getZombie", |c| {
        let (x, y, z) = self_square(c)?;
        Ok(crate::zombies_at_hand::on_square(x, y, z).into_iter().next().unwrap_or_default())
    });
    // Things standing on the square, told by their sprites and kinds.
    let named = |name: &'static str, prefixes: &'static [&'static str]| {
        get(b, name, move |c| {
            let (x, y, z) = self_square(c)?;
            first_named(x, y, z, prefixes)
        });
    };
    named("getGraffitiObject", &["overlay_graffiti", "overlay_messages"]);
    get(b, "getCountertopObject", |c| {
        let (x, y, z) = self_square(c)?;
        let found = with_cell_square(x, y, z, |s| s.objects.iter().map(|o| o.ref_handle()).collect::<Vec<_>>()).unwrap_or_default();
        for object in found {
            let sprite = crate::bind_climb::with_query_world(|w| {
                let o = object.borrow();
                Ok(o.sprite.try_read(w.sprites).ok().flatten().is_some_and(|s| {
                    s.properties.get(&w.sprites.alias, "IsTable").is_some()
                        || s.properties.get(&w.sprites.alias, "CustomName").is_some_and(|n| n.contains("Counter"))
                }))
            })?;
            if sprite { return square_queries::square_object_value(&object, (x, y, z)); }
        }
        Ok(Value::Nil)
    });
    get(b, "hasFarmingPlant", |c| {
        let (x, y, z) = self_square(c)?;
        Ok((!first_named(x, y, z, &["vegetation_farming_01"])?.is_nil()).into())
    });
    get(b, "haveGrimeFloor", |c| {
        let (x, y, z) = self_square(c)?;
        Ok((!first_named(x, y, z, &["overlay_grime_floor"])?.is_nil()).into())
    });
    get(b, "haveGrimeWall", |c| {
        let (x, y, z) = self_square(c)?;
        Ok((!first_named(x, y, z, &["overlay_grime_wall"])?.is_nil()).into())
    });
    get(b, "haveBloodFloor", |c| {
        let this = c.arg(0);
        let any = call_or(c.thread, &this, "haveBlood", &[], Value::Bool(false))?.truthy();
        let wall = call_or(c.thread, &this, "haveBloodWall", &[], Value::Bool(false))?.truthy();
        Ok((any && !wall).into())
    });
    get(b, "hasAdjacentFireObject", |c| {
        let (x, y, z) = self_square(c)?;
        let lit = |x, y| with_cell_square(x, y, z, |s| s.objects.iter().any(|o| match &o.borrow().kind {
            ObjectKind::Fire(f) => !f.smoke,
            ObjectKind::Fireplace(f) => f.lit,
            ObjectKind::Barbecue(b) => b.lit,
            _ => false,
        })).unwrap_or(false);
        Ok((-1..=1).any(|dx| (-1..=1).any(|dy| lit(x + dx, y + dy))).into())
    });
    get(b, "hasFenceInVicinity", |c| {
        let (x, y, z) = self_square(c)?;
        for dx in -1..=1 {
            for dy in -1..=1 {
                let near = square_value(x + dx, y + dy, z);
                if call_or(c.thread, &near, "hasFence", &[], Value::Bool(false))?.truthy() { return Ok(true.into()); }
            }
        }
        Ok(false.into())
    });
    // `removeErosionObject(type)`: the plants erosion grew here.
    void(b, "removeErosionObject", |c| {
        let pos = self_square(c)?;
        let prefixes: &[&str] = match str_arg(c, 1).as_deref() {
            Some("WallVines") => &["f_wallvines", "e_wallvines", "d_wallvines"],
            Some("WallCracks") => &["d_wallcracks"],
            Some("StreetCracks") => &["d_streetcracks", "d_floorleaves", "d_plants"],
            _ => return Ok(()),
        };
        while let Some(object) = named_ref(pos, prefixes) {
            let gone = crate::bind_map_objects::PlacedTile::Remove { object, transmit: false, safe: Some(false) };
            if crate::bind_map_objects::apply_tile(c.thread, pos, gone).is_err() { break }
        }
        Ok(())
    });
    get(b, "RemoveTileObjectErosionNoRecalc", |c| {
        let pos = self_square(c)?;
        crate::bind_map_objects::remove_tile(c, pos, false)
    });
    // Packets of a multiplayer game: the change itself is already made here.
    for name in ["transmitAddObjectToSquare", "transmitRemoveItemFromSquareOnClients"] {
        let add = name.starts_with("transmitAdd");
        void(b, name, move |c| {
            if add {
                let (this, object) = (c.arg(0), c.arg(1));
                let index = call_or(c.thread, &object, "getObjectIndex", &[], Value::Num(-1.0))?;
                if index.as_num() == Some(-1.0) { call_or(c.thread, &this, "AddTileObject", &[object], Value::Nil)?; }
            }
            Ok(())
        });
    }
    void(b, "removeWorldObject", |c| {
        let object = c.arg(1);
        call_or(c.thread, &object, "removeFromWorld", &[], Value::Nil)?;
        call_or(c.thread, &object, "removeFromSquare", &[], Value::Nil)?;
        Ok(())
    });
    get(b, "removeAllDung", |c| {
        let this = c.arg(0);
        let objects = call_or(c.thread, &this, "getWorldObjects", &[], Value::Nil)?;
        let Value::Object(list) = &objects else { return Ok(crate::bind_java_util::list_value(Vec::new())) };
        let list = list.as_any().downcast_ref::<crate::bind_java_util::JavaList>().map(|l| l.snapshot()).unwrap_or_default();
        let mut out = Vec::new();
        for object in list {
            let item = call_or(c.thread, &object, "getItem", &[], Value::Nil)?;
            let dung = crate::bind_items::item_arg_value(&item).is_some_and(|i| {
                i.borrow().template.script.as_ref().is_some_and(|s| s.0.borrow().is_dung)
            });
            if dung {
                call_or(c.thread, &object, "removeFromWorld", &[], Value::Nil)?;
                call_or(c.thread, &object, "removeFromSquare", &[], Value::Nil)?;
                out.push(item);
            }
        }
        Ok(crate::bind_java_util::list_value(out))
    });
    get(b, "getIsoWorldRegion", |c| {
        let (x, y, z) = self_square(c)?;
        let regions = c.thread.globals().get_str("IsoRegions");
        let Value::Table(t) = regions else { return Ok(Value::Nil) };
        let f = t.get_str("getIsoWorldRegion");
        if f.is_nil() { return Ok(Value::Nil) }
        c.thread.call1(&f, &[Value::from(x), Value::from(y), Value::from(z)])
    });
}

fn named_ref((x, y, z): (i32, i32, i32), prefixes: &[&str]) -> Option<pz_world::IsoObjectRef> {
    crate::bind_climb::with_query_world(|w| {
        let Some(square) = w.cell.get_grid_square(x, y, z) else { return Ok(None) };
        let square = square.borrow();
        let found = square.objects.iter().find(|o| {
            let o = o.borrow();
            let is = |name: &str| prefixes.iter().any(|p| name.starts_with(p));
            o.sprite.try_read(w.sprites).ok().flatten().is_some_and(|s| is(s.name()))
                || o.attached_anim_sprite.iter().flatten().any(|a| w.sprites.sprites.get(a.sprite).is_some_and(|s| is(s.name())))
        });
        Ok(found.map(|o| o.ref_handle()))
    })
    .unwrap_or(None)
}

fn first_named(x: i32, y: i32, z: i32, prefixes: &[&str]) -> LuaResult<Value> {
    named_ref((x, y, z), prefixes).map_or(Ok(Value::Nil), |o| square_queries::square_object_value(&o, (x, y, z)))
}
