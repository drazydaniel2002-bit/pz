//! What the menus and the timed actions ask of a square day to day: what
//! stands on it, items for its floor, blood and grime to clean, its mod
//! data. The rest of `IsoGridSquare` is in the neighbouring files.

use super::*;
use pz_world::objects::ObjectKind;
use pz_world::square::{EdgeFacing, IsoDirections};
use pz_world::{IsoGridSquare, IsoObjectRef};
use pz_world_states::StatesWorldAdapter;

type Pos = (i32, i32, i32);

/// `f` on the square the method is called on; `None` when it is not loaded.
fn on<T>(c: &NativeCall<'_>, f: impl FnOnce(&StatesWorldAdapter<'_>, &IsoGridSquare) -> T) -> LuaResult<Option<T>> {
    let (x, y, z) = self_square(c)?;
    crate::bind_climb::with_query_world(|w| {
        let Some(square) = w.cell.get_grid_square(x, y, z) else { return Ok(None) };
        let square = square.try_borrow().map_err(|_| LuaError::runtime("IsoGridSquare is in use"))?;
        Ok(Some(f(w, &square)))
    })
}

fn object(c: &NativeCall<'_>, found: Option<IsoObjectRef>) -> LuaResult<Value> {
    found.map_or(Ok(Value::Nil), |o| square_queries::square_object_value(&o, self_square(c)?))
}

/// A yes or no about the square.
fn ask(b: &ClassBuilder, name: &str, f: fn(&StatesWorldAdapter<'_>, &IsoGridSquare) -> bool) {
    get(b, name, move |c| Ok(on(c, f)?.unwrap_or(false).into()));
}

type Is = fn(&StatesWorldAdapter<'_>, &pz_world::IsoObject) -> bool;

fn first_that(w: &StatesWorldAdapter<'_>, square: &IsoGridSquare, is: Is) -> Option<IsoObjectRef> {
    square.objects.iter().find(|o| is(w, &o.borrow())).map(|o| o.ref_handle())
}

/// The first object of the square that is one of these.
fn first(b: &ClassBuilder, name: &str, is: Is) {
    get(b, name, move |c| {
        let found = on(c, |w, s| first_that(w, s, is))?.flatten();
        object(c, found)
    });
}

/// `GridSquareEdgeFacingDirection` or `north`, from an argument: `None` for
/// either.
fn facing(v: &Value) -> Option<EdgeFacing> {
    match v {
        Value::Bool(north) => Some(EdgeFacing::of_north(*north)),
        Value::Object(_) => match crate::bind_edge_facing::name_of(v)? {
            "NORTH_SOUTH" => Some(EdgeFacing::NorthSouth),
            _ => Some(EdgeFacing::EastWest),
        },
        _ => None,
    }
}

type Edge = fn(&StatesWorldAdapter<'_>, &IsoGridSquare, EdgeFacing) -> Option<IsoObjectRef>;

/// `getX([north])` and `getXTo(square)`: what stands on one edge of the
/// square, or on the edge between two.
fn on_edge(b: &ClassBuilder, one: &str, to: Option<&str>, f: Edge) {
    get(b, one, move |c| {
        let which = facing(&c.arg(1));
        let found = on(c, |w, s| match which {
            Some(side) => f(w, s, side),
            None => f(w, s, EdgeFacing::NorthSouth).or_else(|| f(w, s, EdgeFacing::EastWest)),
        })?;
        object(c, found.flatten())
    });
    let Some(to) = to else { return };
    get(b, to, move |c| {
        let Some((x, y, z)) = square_coords(&c.arg(1)) else { return Ok(Value::Nil) };
        let own = self_square(c)?;
        // The edge belongs to the southern or the eastern square.
        let (at, side) = match (x - own.0, y - own.1, z - own.2) {
            (0, -1, 0) => (own, EdgeFacing::NorthSouth),
            (0, 1, 0) => ((x, y, z), EdgeFacing::NorthSouth),
            (-1, 0, 0) => (own, EdgeFacing::EastWest),
            (1, 0, 0) => ((x, y, z), EdgeFacing::EastWest),
            _ => return Ok(Value::Nil),
        };
        let found = crate::bind_climb::with_query_world(|w| {
            Ok(w.cell.get_grid_square(at.0, at.1, at.2).and_then(|s| f(w, &s.borrow(), side)))
        })?;
        found.map_or(Ok(Value::Nil), |o| square_queries::square_object_value(&o, at))
    });
}

fn special(square: &IsoGridSquare, is: impl Fn(&pz_world::IsoObject) -> bool) -> Option<IsoObjectRef> {
    let found = square.get_special_objects().find(|o| is(&o.borrow()));
    found
}

fn door(w: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    s.get_door_facing(side, &w.env().hooks())
}

fn window(_: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    s.get_window_facing(side)
}

fn frame(_: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    s.get_window_frame_facing(side)
}

fn is_north(side: EdgeFacing) -> bool {
    side == EdgeFacing::NorthSouth
}

fn thumpable_window(w: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    special(s, |o| matches!(&o.kind, ObjectKind::Thumpable(t) if !t.is_door && t.north == is_north(side)) && w.env().is_window(o))
}

fn thumpable(_: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    special(s, |o| matches!(&o.kind, ObjectKind::Thumpable(t) if t.north == is_north(side)))
}

fn hoppable_thumpable(w: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    special(s, |o| {
        matches!(&o.kind, ObjectKind::Thumpable(t) if t.north == is_north(side) && t.is_hoppable || w.env().obj_has_flag(o, "HoppableN") || w.env().obj_has_flag(o, "HoppableW"))
    })
}

fn hoppable(w: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    first_that_any(w, s, |w, o| o.get_hoppable_direction(w.sprites) == Some(side))
}

fn wall(w: &StatesWorldAdapter<'_>, s: &IsoGridSquare, side: EdgeFacing) -> Option<IsoObjectRef> {
    let flags = if is_north(side) { ["WallN", "WallNW"] } else { ["WallW", "WallNW"] };
    first_that_any(w, s, |w, o| flags.iter().any(|f| w.env().obj_has_flag(o, f) || w.env().obj_has_prop(o, f)))
}

fn first_that_any(
    w: &StatesWorldAdapter<'_>,
    s: &IsoGridSquare,
    is: impl Fn(&StatesWorldAdapter<'_>, &pz_world::IsoObject) -> bool,
) -> Option<IsoObjectRef> {
    s.objects.iter().find(|o| is(w, &o.borrow())).map(|o| o.ref_handle())
}

/// The object's sprite name starts with one of these.
fn drawn_as(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject, starts: &[&str]) -> bool {
    w.env().sprite_name(o).is_some_and(|n| starts.iter().any(|s| n.starts_with(s)))
}

fn custom_name(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject) -> String {
    w.env().obj_prop(o, "CustomName").unwrap_or_default()
}

pub(crate) fn is_grass(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject) -> bool {
    drawn_as(w, o, &["e_newgrass_", "blends_grassoverlays_"])
}

pub(crate) fn is_bush(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject) -> bool {
    w.env().obj_has_prop(o, "Bush") || drawn_as(w, o, &["f_bushes_"])
}

pub(crate) fn is_stump(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject) -> bool {
    custom_name(w, o).contains("Stump")
}

pub(crate) fn is_ore(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject) -> bool {
    let name = custom_name(w, o);
    name.ends_with("Ore") || name.ends_with("ore")
}

fn is_trash_can(w: &StatesWorldAdapter<'_>, o: &pz_world::IsoObject) -> bool {
    w.env().obj_has_prop(o, "IsTrashCan")
}

/// `AddWorldInventoryItem(item or type, x, y, height, ...)`.
fn add_item(c: &mut NativeCall<'_>) -> LuaResult<Value> {
    use pz_inventory::floor_drop::FloorWorld;
    let square = self_square(c)?;
    let what = c.arg(1);
    // Build 42.23 also takes an `ItemKey`, by itself or with a place.
    let middle = if c.nargs() < 3 { 0.5 } else { 0.0 };
    let (x, y, height) = (num_arg(c, 2) as f32 + middle, num_arg(c, 3) as f32 + middle, num_arg(c, 4) as f32);
    let named = match &what {
        Value::Object(o) if o.as_any().is::<crate::bind_registry::ItemKeyObject>() => Some(o.to_lua_string()),
        _ => what.as_str().map(str::to_string),
    };
    // `(type, x, y, height, count)` puts several and returns nothing.
    let count = match (&named, c.arg(5)) {
        (Some(_), Value::Num(n)) => Some(n as i32),
        _ => None,
    };
    let mut last = Value::Nil;
    for _ in 0..count.unwrap_or(1) {
        let item = match &named {
            Some(name) => {
                let Some(item) = crate::bind_items::try_create_item(name, 1.0)? else { return Ok(Value::Nil) };
                crate::bind_items::initialise_item(c.thread, &item);
                item
            }
            None if what.is_nil() => return Ok(Value::Nil),
            None => crate::bind_world_object::item_argument(&what)?,
        };
        if let Some(thing) = in_its_own_shape(c.thread, &item, square, x, y)? {
            last = thing;
            continue;
        }
        crate::bind_character_sim::FloorAccess::capture()
            .and_then(|mut floor| floor.add_world_inventory_item(square, &item, x, y, height))
            .map_err(crate::bind_world_object::host_error)?;
        last = crate::bind_items::item_value(&item);
    }
    Ok(if count.is_some() { Value::Nil } else { last })
}

/// A generator item put on the floor is the generator itself.
fn in_its_own_shape(t: &mut Thread, item: &pz_inventory::shared::ItemRef, square: Pos, _x: f32, _y: f32) -> LuaResult<Option<Value>> {
    let generator = {
        let i = item.borrow();
        i.get_full_type().contains(".Generator") || i.has_tag("base:generator") && i.template.world_object_sprite.is_some()
    };
    if !generator {
        return Ok(None);
    }
    let class = t.globals().get_str("IsoGenerator");
    let new = t.table_get(&class, &Value::str("new"))?;
    let made = [crate::bind_items::item_value(item), crate::bind_world::current_cell(), square_value(square.0, square.1, square.2)];
    t.call(&new, &made)?;
    if let Some(queues) = crate::bind_world::look_at_world(|w| w.cell.as_ref().map(|c| c.process_items.clone())) {
        queues.queue_remove(Some(item.clone()));
    }
    Ok(Some(crate::bind_items::item_value(item)))
}

/// Changes the square's objects and tells who draws it.
fn clean(c: &mut NativeCall<'_>, f: impl Fn(&StatesWorldAdapter<'_>, &mut pz_world::IsoObject)) -> LuaResult<()> {
    let (x, y, z) = self_square(c)?;
    crate::world_actions::act(c.thread, None, |w| {
        let Some(square) = w.cell.get_grid_square(x, y, z) else { return };
        let objects: Vec<_> = square.borrow().objects.iter().map(|o| o.ref_handle()).collect();
        for o in objects {
            f(w, &mut o.borrow_mut());
        }
        w.square_refreshed((x, y, z));
    })?;
    Ok(())
}

/// Takes the attached sprites whose name holds one of `parts` off.
fn strip(w: &StatesWorldAdapter<'_>, o: &mut pz_world::IsoObject, parts: &[&str]) {
    if let Some(list) = o.attached_anim_sprite.as_mut() {
        list.retain(|s| {
            let name = w.sprites.sprites[s.sprite].name.as_deref();
            !name.is_some_and(|n| parts.iter().any(|p| n.contains(p)))
        });
    }
}

/// `removeBlood(remote, onlyWall)`.
fn remove_blood(c: &mut NativeCall<'_>) -> LuaResult<()> {
    let (x, y, _) = self_square(c)?;
    clean(c, |_, o| o.wall_blood_splats = None)?;
    if bool_arg(c, 2) {
        return Ok(());
    }
    with_world_state_cell(|w| {
        let mut w = w.try_borrow_mut().map_err(|_| LuaError::runtime("IsoWorld is in use"))?;
        let Some(cell) = w.cell.as_mut() else { return Ok(()) };
        let (wx, wy) = (x.div_euclid(8), y.div_euclid(8));
        if let Some(chunk) = cell.chunks.get_mut(&(wx, wy)) {
            chunk.saved.floor_blood_splats.retain(|s| {
                let (sx, sy) = (fastfloor(s.x + (wx * 8) as f32), fastfloor(s.y + (wy * 8) as f32));
                (sx, sy) != (x, y)
            });
        }
        Ok(())
    })
}

fn adjacent(from: Pos, d: IsoDirections) -> Pos {
    let (dx, dy) = d.delta();
    (from.0 + dx, from.1 + dy, from.2)
}

fn squares(list: impl IntoIterator<Item = Pos>) -> Vec<Value> {
    list.into_iter().map(|(x, y, z)| square_value(x, y, z)).filter(|v| !v.is_nil()).collect()
}

fn table_of(items: Vec<Value>) -> Value {
    let t = TableRef::new();
    for (i, v) in items.into_iter().enumerate() {
        t.rawset(Value::Num((i + 1) as f64), v);
    }
    Value::Table(t)
}

pub(super) fn register(b: &ClassBuilder) {
    // ---- what stands on it ----
    on_edge(b, "getDoor", Some("getDoorTo"), door);
    on_edge(b, "getIsoDoor", None, |_, s, _| special(s, |o| matches!(o.kind, ObjectKind::Door(_))));
    on_edge(b, "getWindow", Some("getWindowTo"), window);
    on_edge(b, "getWindowFrame", Some("getWindowFrameTo"), frame);
    on_edge(b, "getThumpableWindow", Some("getWindowThumpableTo"), thumpable_window);
    on_edge(b, "getThumpable", None, thumpable);
    on_edge(b, "getHoppable", Some("getHoppableTo"), hoppable);
    on_edge(b, "getHoppableThumpable", Some("getHoppableThumpableTo"), hoppable_thumpable);
    on_edge(b, "getWall", None, wall);
    on_edge(b, "getDoorOrWindow", None, |w, s, side| {
        door(w, s, side).or_else(|| window(w, s, side)).or_else(|| thumpable_window(w, s, side))
    });
    on_edge(b, "getGarageDoor", None, |w, s, side| {
        door(w, s, side).filter(|o| w.env().obj_has_prop(&o.borrow(), "GarageDoor"))
    });
    get(b, "getOpenDoor", |c| {
        let dir = crate::bind_character_sim::control::direction_arg(c, 1)?;
        let (x, y, z) = self_square(c)?;
        let found = on(c, |w, s| {
            special(s, |o| {
                let open = pz_world_states::door::door_state(o).is_some_and(|d| d.open);
                open && w.door_edge(pz_pathfind::mover::ObjectRef { x, y, z, id: o.id }, false) == Some(dir)
            })
        })?;
        object(c, found.flatten())
    });
    get(b, "getCurtain", |c| {
        let want = match c.arg(1) {
            Value::Object(o) => o.as_any().downcast_ref::<crate::expose::JavaEnum>().map(|e| e.name.to_string()),
            _ => None,
        };
        let found = on(c, |w, s| {
            special(s, |o| {
                matches!(o.kind, ObjectKind::Curtain(_))
                    && want.as_ref().is_none_or(|n| {
                        w.env().metadata(o).is_some_and(|m| m.tile_type == w.sprites.tables.object_type_from_string(n))
                    })
            })
        })?;
        object(c, found.flatten())
    });
    first(b, "getTree", |_, o| matches!(o.kind, ObjectKind::Tree(_)));
    first(b, "getGenerator", |_, o| matches!(o.kind, ObjectKind::Generator(_)));
    first(b, "getHutch", |_, o| matches!(o.kind, ObjectKind::Hutch(_)));
    first(b, "getCompost", |_, o| matches!(o.kind, ObjectKind::Compost(_)));
    first(b, "getBrokenGlass", |_, o| matches!(o.kind, ObjectKind::BrokenGlass));
    first(b, "getButcherHook", |_, o| matches!(o.kind, ObjectKind::ButcherHook));
    first(b, "getSheetRope", |_, o| o.sheet_rope);
    first(b, "getBed", |w, o| w.env().obj_has_flag(o, "bed"));
    first(b, "getBush", is_bush);
    first(b, "getGrass", is_grass);
    first(b, "getGrassLike", is_grass);
    first(b, "getStump", is_stump);
    first(b, "getTrashReceptacle", is_trash_can);
    first(b, "getWaterObject", |w, o| w.env().obj_has_flag(o, "water"));
    for (name, is) in [("getBushes", is_bush as Is), ("getOres", is_ore as Is)] {
        get(b, name, move |c| {
            let pos = self_square(c)?;
            let found = on(c, |w, s| {
                s.objects.iter().filter(|o| is(w, &o.borrow())).map(|o| o.ref_handle()).collect::<Vec<_>>()
            })?;
            let items: LuaResult<Vec<_>> =
                found.unwrap_or_default().iter().map(|o| square_queries::square_object_value(o, pos)).collect();
            Ok(crate::bind_java_util::list_value(items?))
        });
    }
    get(b, "getObjectWithSprite", |c| {
        let name = str_arg(c, 1);
        let found = on(c, |w, s| {
            first_that_any(w, s, |w, o| w.env().sprite_name(o).as_deref() == name.as_deref() && name.is_some())
        })?;
        object(c, found.flatten())
    });
    get(b, "getContainerItem", |c| {
        let want = str_arg(c, 1);
        let pos = self_square(c)?;
        let objects = on(c, |_, s| s.objects.iter().map(|o| o.ref_handle()).collect::<Vec<_>>())?.unwrap_or_default();
        for o in objects {
            let v = square_queries::square_object_value(&o, pos)?;
            let of = c.thread.table_get(&v, &Value::str("getContainer"))?;
            let container = c.thread.call1(&of, &[v.clone()])?;
            if let Some(container) = crate::bind_item_container::container_of_value(&container) {
                if Some(container.borrow().kind.as_str()) == want.as_deref() {
                    return Ok(v);
                }
            }
        }
        Ok(Value::Nil)
    });
    get(b, "getDeadBodys", |c| {
        let bodies = on(c, |_, s| s.static_moving.iter().cloned().collect::<Vec<_>>())?.unwrap_or_default();
        Ok(crate::bind_java_util::list_value(bodies.iter().map(crate::bind_dead_body::dead_body_value).collect()))
    });
    get(b, "getPlayer", |c| {
        let pos = self_square(c)?;
        for i in 0..4 {
            let Some(p) = crate::bind_players::player(i) else { continue };
            let here = p.try_borrow().is_ok_and(|p| p.path.current_square == Some(pos));
            if here {
                return crate::bind_character_sim::try_character_value(&p).map_err(crate::bind_world_object::host_error);
            }
        }
        Ok(Value::Nil)
    });
    get(b, "getLuaTileObjectList", |c| {
        let pos = self_square(c)?;
        let objects = on(c, |_, s| s.objects.iter().map(|o| o.ref_handle()).collect::<Vec<_>>())?.unwrap_or_default();
        let items: LuaResult<Vec<_>> = objects.iter().map(|o| square_queries::square_object_value(o, pos)).collect();
        Ok(table_of(items?))
    });

    // ---- what it is like ----
    ask(b, "haveDoor", |w, s| {
        [EdgeFacing::NorthSouth, EdgeFacing::EastWest].into_iter().any(|side| door(w, s, side).is_some())
    });
    ask(b, "haveFire", |_, s| s.objects.iter().any(|o| matches!(&o.borrow().kind, ObjectKind::Fire(f) if !f.smoke)));
    ask(b, "hasWindowFrame", |w, s| {
        [EdgeFacing::NorthSouth, EdgeFacing::EastWest].into_iter().any(|side| frame(w, s, side).is_some())
    });
    ask(b, "hasWindowOrWindowFrame", |w, s| {
        [EdgeFacing::NorthSouth, EdgeFacing::EastWest]
            .into_iter()
            .any(|side| frame(w, s, side).or_else(|| window(w, s, side)).is_some())
    });
    ask(b, "hasFence", |w, s| {
        [EdgeFacing::NorthSouth, EdgeFacing::EastWest].into_iter().any(|side| hoppable(w, s, side).is_some())
    });
    ask(b, "isWallSquare", |w, s| {
        [EdgeFacing::NorthSouth, EdgeFacing::EastWest].into_iter().any(|side| wall(w, s, side).is_some())
    });
    ask(b, "isDoorSquare", |w, s| {
        [EdgeFacing::NorthSouth, EdgeFacing::EastWest].into_iter().any(|side| door(w, s, side).is_some())
    });
    ask(b, "isWaterSquare", |w, s| w.env().sq_has(s, "water"));
    ask(b, "hasWater", |w, s| w.env().sq_has(s, "water"));
    ask(b, "hasFloorOverWater", |w, s| s.has_floor_over_water(w.sprites));
    ask(b, "isSolidFloor", |w, s| s.treat_as_solid_floor(w.sprites));
    ask(b, "isSolid", |w, s| s.is_solid(w.sprites));
    ask(b, "hasElevatedFloor", |w, s| s.has_elevated_floor(w.sprites));
    ask(b, "HasElevatedFloor", |w, s| s.has_elevated_floor(w.sprites));
    ask(b, "HasStairsBelow", |w, s| w.env().has_stairs_below(s));
    ask(b, "hasSlopedSurface", |_, s| s.has_sloped_surface());
    ask(b, "hasRainBlockingTile", |w, s| s.has_rain_blocking_tile(w.sprites));
    ask(b, "haveRoofFull", |_, s| s.have_roof);
    ask(b, "hasFlies", |_, s| s.has_flies);
    ask(b, "hasBush", |w, s| first_that(w, s, is_bush).is_some());
    ask(b, "hasGrassLike", |w, s| first_that(w, s, is_grass).is_some());
    ask(b, "checkHaveGrass", |w, s| first_that(w, s, is_grass).is_some());
    ask(b, "hasTrashReceptacle", |w, s| first_that(w, s, is_trash_can).is_some());
    ask(b, "hasTrash", |w, s| first_that(w, s, |w, o| drawn_as(w, o, &["trash_", "overlay_trash"])).is_some());
    ask(b, "hasSand", |w, s| first_that(w, s, |w, o| drawn_as(w, o, &["blends_natural_01_0", "blends_natural_01_5", "blends_natural_01_6", "blends_natural_01_7", "floors_exterior_natural_01_24"])).is_some());
    ask(b, "hasNaturalFloor", |w, s| {
        first_that(w, s, |w, o| {
            w.env().obj_has_flag(o, "solidfloor") && drawn_as(w, o, &["blends_natural_01", "floors_exterior_natural"])
        })
        .is_some()
    });
    ask(b, "haveBloodWall", |_, s| s.objects.iter().any(|o| o.borrow().wall_blood_splats.as_ref().is_some_and(|b| !b.is_empty())));
    ask(b, "isUndergroundBlock", |w, s| first_that(w, s, |w, o| drawn_as(w, o, &["underground_01"])).is_some());
    ask(b, "hasModData", |_, s| s.has_mod_data());
    get(b, "isAdjacentTo", |c| {
        let (a, other) = (self_square(c)?, square_coords(&c.arg(1)));
        Ok(other.is_some_and(|o| (o.0 - a.0).abs() <= 1 && (o.1 - a.1).abs() <= 1).into())
    });
    for (name, plain) in [("isHoppableTo", true), ("isPlayerAbleToHopWallTo", false)] {
        get(b, name, move |c| {
            let (a, Some(o)) = (self_square(c)?, square_coords(&c.arg(1))) else { return Ok(false.into()) };
            let north = a.0 == o.0;
            let at = (a.0.max(o.0), a.1.max(o.1), a.2);
            let side = EdgeFacing::of_north(north);
            let there = crate::bind_climb::with_query_world(|w| {
                Ok(w.cell.get_grid_square(at.0, at.1, at.2).is_some_and(|s| {
                    let s = s.borrow();
                    let hop = hoppable(w, &s, side).is_some();
                    hop && (plain || !w.has_non_hoppable_wall(&s, north))
                }))
            })?;
            Ok((there && (a.0 - o.0).abs() + (a.1 - o.1).abs() == 1).into())
        });
    }
    get(b, "DistTo", |c| {
        let (x, y, _) = self_square(c)?;
        let (ox, oy) = match (&c.arg(1), square_coords(&c.arg(1))) {
            (_, Some((ox, oy, _))) => (f64::from(ox) + 0.5, f64::from(oy) + 0.5),
            (Value::Num(ox), None) => (ox + 0.5, num_arg(c, 2) + 0.5),
            (other, None) => match crate::bind_character_sim::chr_from_value(other) {
                Some(p) => {
                    let p = p.borrow();
                    (f64::from(p.vars.x), f64::from(p.vars.y))
                }
                None => return Ok(Value::Num(0.0)),
            },
        };
        Ok(Value::Num((f64::from(x) + 0.5 - ox).hypot(f64::from(y) + 0.5 - oy)))
    });
    get(b, "getApparentZ", |c| {
        use pz_inventory::floor_drop::FloorWorld;
        let square = self_square(c)?;
        let (dx, dy) = (num_arg(c, 1) as f32, num_arg(c, 2) as f32);
        let z = crate::bind_character_sim::FloorAccess::capture().and_then(|f| f.apparent_z(square, dx, dy));
        Ok(Value::Num(z.map_or(f64::from(square.2), f64::from)))
    });
    get(b, "getGridSneakModifier", |c| {
        let only = bool_arg(c, 1);
        Ok(Value::Num(f64::from(on(c, |w, s| w.env().grid_sneak_modifier(s, only))?.unwrap_or(1.0))))
    });
    get(b, "getTotalWeightOfItemsOnFloor", |c| {
        let entries = on(c, |_, s| s.world_objects.try_borrow().map(|l| l.snapshot_entries()).unwrap_or_default())?;
        let mut total = 0.0;
        for entry in entries.unwrap_or_default() {
            if let pz_world::WorldObjectEntry::Object(o) = entry {
                let v = crate::bind_world_object::object_value(&o)?;
                let item = c.thread.table_get(&v, &Value::str("getItem"))?;
                let item = c.thread.call1(&item, &[v])?;
                if !item.is_nil() {
                    let weight = c.thread.table_get(&item, &Value::str("getUnequippedWeight"))?;
                    total += c.thread.call1(&weight, &[item])?.as_num().unwrap_or(0.0);
                }
            }
        }
        Ok(Value::Num(total))
    });

    // ---- around it ----
    get(b, "getSurroundingSquares", |c| {
        let at = self_square(c)?;
        Ok(table_of(squares(IsoDirections::ALL.map(|d| adjacent(at, d)))))
    });
    get(b, "getRandomAdjacent", |c| {
        let at = self_square(c)?;
        let around = squares(IsoDirections::ALL.map(|d| adjacent(at, d)));
        if around.is_empty() {
            return Ok(Value::Nil);
        }
        Ok(around[pz_core::random::next(around.len() as i32) as usize].clone())
    });
    get(b, "getRadius", |c| {
        let (x, y, z) = self_square(c)?;
        let r = int_arg(c, 1).clamp(0, 64);
        let all = (-r..=r).flat_map(|dx| (-r..=r).map(move |dy| (x + dx, y + dy, z)));
        Ok(crate::bind_java_util::list_value(squares(all)))
    });
    get(b, "getZoneType", |c| {
        let (x, y, z) = self_square(c)?;
        grid(|g| Ok(g.get_zone_at(x, y, z).map_or(Value::Nil, |id| Value::str(&g.zone(id).zone_type))))
    });
    get(b, "getZone", |c| {
        let (x, y, z) = self_square(c)?;
        grid(|g| {
            let id = g.get_zone_at(x, y, z);
            Ok(lua_world::zone_value(g, id))
        })
    });

    // ---- changing it ----
    for name in ["AddWorldInventoryItem", "SpawnWorldInventoryItem"] {
        get(b, name, add_item);
    }
    get(b, "getModData", |c| {
        let (x, y, z) = self_square(c)?;
        let table = with_world_state_cell(|w| -> LuaResult<_> {
            let w = w.try_borrow().map_err(|_| LuaError::runtime("IsoWorld is in use"))?;
            let square = w.cell.as_ref().and_then(|c| c.get_grid_square(x, y, z)).ok_or_else(npe)?;
            let mut square = square.try_borrow_mut().map_err(|_| LuaError::runtime("IsoGridSquare is in use"))?;
            square.install_runtime_mod_data().map_err(|e| LuaError::runtime(e.0))
        })?;
        Ok(Value::Table(table))
    });
    void(b, "DeleteTileObject", |c| {
        let pos = self_square(c)?;
        crate::bind_map_objects::remove_tile(c, pos, false)?;
        Ok(())
    });
    get(b, "addFloor", |c| {
        let pos = self_square(c)?;
        let Some(name) = str_arg(c, 1) else { return Ok(Value::Nil) };
        let floor = crate::bind_map_objects::PlacedTile::Floor(name.to_string());
        crate::bind_map_objects::apply_tile(c.thread, pos, floor)
    });
    void(b, "addBrokenGlass", |c| {
        let pos = self_square(c)?;
        crate::world_actions::act(c.thread, None, |w| w.square_add_broken_glass(pos))?;
        Ok(())
    });
    for name in ["stopFire", "transmitStopFire"] {
        void(b, name, |c| {
            let (x, y, z) = self_square(c)?;
            crate::bind_fire::remove_all_fires_on(x, y, z);
            Ok(())
        });
    }
    void(b, "removeBlood", remove_blood);
    void(b, "removeGrime", |c| clean(c, |w, o| strip(w, o, &["overlay_grime"])));
    void(b, "removeGraffiti", |c| {
        clean(c, |w, o| strip(w, o, &["overlay_graffiti", "overlay_messages", "constructedobjects_signs_01_4"]))
    });
    get(b, "removeGrass", |c| {
        let pos = self_square(c)?;
        let grass = on(c, |w, s| {
            s.objects.iter().filter(|o| is_grass(w, &o.borrow())).map(|o| o.ref_handle()).collect::<Vec<_>>()
        })?
        .unwrap_or_default();
        for object in &grass {
            let gone = crate::bind_map_objects::PlacedTile::Remove { object: object.clone(), transmit: false, safe: Some(false) };
            crate::bind_map_objects::apply_tile(c.thread, pos, gone)?;
        }
        Ok((!grass.is_empty()).into())
    });
    void(b, "disableErosion", |c| {
        let (x, y, z) = self_square(c)?;
        cell(|cell| {
            if let Some(square) = cell.get_grid_square(x, y, z) {
                if let Some(erosion) = square.borrow_mut().erosion.as_mut() {
                    erosion.do_nothing = true;
                }
            }
            Ok(())
        })
    });
    void(b, "setHasFlies", |c| {
        let (x, y, z) = self_square(c)?;
        let on = bool_arg(c, 1);
        cell(|cell| {
            if let Some(square) = cell.get_grid_square(x, y, z) {
                square.borrow_mut().has_flies = on;
            }
            Ok(())
        })
    });
    // `connectedWithFloor()`: a square on the ground, or next to one that
    // has a floor.
    get(b, "connectedWithFloor", |c| {
        let (x, y, z) = self_square(c)?;
        if z == 0 {
            return Ok(true.into());
        }
        let sprites = crate::bind_sprites::manager()?;
        let sprites = sprites.try_borrow().map_err(|_| crate::bind_world_object::borrowed("IsoSpriteManager"))?;
        let solid = sprites.tables.flag.solidfloor;
        cell(|cell| {
            let floor = |(dx, dy): (i32, i32)| {
                cell.get_grid_square(x + dx, y + dy, z).is_some_and(|s| s.borrow().has(solid))
            };
            Ok([(0, -1), (-1, 0), (0, 1), (1, 0)].into_iter().any(floor).into())
        })
    });
    // The water's shape and what is drawn of the square follow from its
    // objects each time they change.
    for name in ["clearWater", "setSquareChanged"] {
        void(b, name, |c| {
            self_square(c)?;
            Ok(())
        });
    }
    for name in ["RecalcAllWithNeighboursMineOnly", "RecalcPropertiesIfNeeded"] {
        void(b, name, |c| {
            let pos = self_square(c)?;
            crate::bind_map_objects::apply_tile(
                c.thread,
                pos,
                crate::bind_map_objects::PlacedTile::RecalcNeighbours { reverse: false },
            )?;
            Ok(())
        });
    }
}
