//! `IsoCell`: the vehicles, the bounds and the squares it makes, and the
//! objects that are updated every tick.

use super::*;

fn chunk_bounds() -> LuaResult<Option<(i32, i32, i32, i32)>> {
    cell(|cl| {
        Ok(cl.chunks.keys().fold(None, |b: Option<(i32, i32, i32, i32)>, &(x, y)| {
            Some(b.map_or((x, y, x, y), |b| (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y))))
        }))
    })
}

/// The square at `pos`, made if there is none.
pub(super) fn square_made(t: &mut Thread, pos: (i32, i32, i32)) -> LuaResult<Value> {
    let there = square_value(pos.0, pos.1, pos.2);
    if !there.is_nil() {
        return Ok(there);
    }
    crate::bind_map_objects::apply_tile(t, pos, crate::bind_map_objects::PlacedTile::Square)?;
    Ok(square_value(pos.0, pos.1, pos.2))
}

pub(super) fn register(b: &ClassBuilder) {
    get(b, "getVehicles", |c| {
        self_cell(c)?;
        Ok(crate::bind_vehicle_manager::vehicle_list())
    });
    type Bound = fn((i32, i32, i32, i32)) -> i32;
    let bounds: [(&str, Bound); 4] = [
        ("getMinX", |b| b.0 * 8),
        ("getMinY", |b| b.1 * 8),
        ("getMaxX", |b| b.2 * 8 + 7),
        ("getMaxY", |b| b.3 * 8 + 7),
    ];
    for (name, f) in bounds {
        get(b, name, move |c| {
            self_cell(c)?;
            Ok(chunk_bounds()?.map_or(0, f).into())
        });
    }
    get(b, "getMinZ", |_| Ok((-32).into()));
    get(b, "getMaxZ", |_| Ok(31.into()));
    for name in ["getOrCreateGridSquare", "createNewGridSquare"] {
        get(b, name, |c| {
            self_cell(c)?;
            let pos = (fastfloor_d(num_arg(c, 1)), fastfloor_d(num_arg(c, 2)), fastfloor_d(num_arg(c, 3)));
            square_made(c.thread, pos)
        });
    }
    void(b, "checkHaveRoof", |c| {
        self_cell(c)?;
        let pos = (int_arg(c, 1), int_arg(c, 2), 0);
        crate::bind_map_objects::apply_tile(c.thread, pos, crate::bind_map_objects::PlacedTile::Roofs)?;
        Ok(())
    });
    // A square is in the world as soon as it is made here.
    void(b, "ConnectNewSquare", |c| {
        self_cell(c)?;
        Ok(())
    });
    get(b, "getRelativeGridSquare", |c| {
        self_cell(c)?;
        let (x, y, ..) = chunk_bounds()?.unwrap_or((0, 0, 0, 0));
        Ok(square_value(x * 8 + int_arg(c, 1), y * 8 + int_arg(c, 2), int_arg(c, 3)))
    });
    get(b, "isNull", |c| {
        self_cell(c)?;
        Ok(square_value(int_arg(c, 1), int_arg(c, 2), int_arg(c, 3)).is_nil().into())
    });
    for (name, remove) in [("addToProcessIsoObject", false), ("addToProcessIsoObjectRemove", true)] {
        void(b, name, move |c| {
            self_cell(c)?;
            let Some(object) = crate::bind_world_object::object_from_value(&c.arg(1)).map(|o| o.object.clone()) else {
                return Ok(());
            };
            cell(|cl| {
                let mut list = cl.process_objects.borrow_mut();
                if remove { list.queue_remove(&object) } else { list.add(&object) }
                Ok(())
            })
        });
    }
    get(b, "getProcessIsoObjects", |c| {
        self_cell(c)?;
        let list = cell(|cl| Ok(cl.process_objects.borrow().process().to_vec()))?;
        let items: LuaResult<Vec<_>> = list.iter().map(crate::bind_world_object::object_value).collect();
        Ok(crate::bind_java_util::list_value(items?))
    });
}
