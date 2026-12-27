//! The see-through tiles that show where something is about to be put: the
//! wall being built, the sofa being carried, the light being placed.
//!
//! `IsoSprite.new()` is a loose sprite that Lua gives a tile to
//! (`LoadSingleTexture`) and draws where the mouse is (`RenderGhostTile`,
//! `RenderGhostTileRed`, `RenderGhostTileColor`). Lua runs once a frame, before
//! the world is drawn, so what it asks for waits here for the renderer
//! ([`tiles`]). Also the sprites of furniture that takes more than one square
//! (`IsoSpriteGrid`).

use crate::bind_sprites::{idx_of, manager, sprite_value};
use crate::expose::{expose_class, int_arg, num_arg, str_arg};
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use pz_world::sprite::GridIdx;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SPRITE: &str = "zombie.iso.sprite.IsoSprite";
const GRID: &str = "zombie.iso.sprite.IsoSpriteGrid";
/// How much of the world shows through.
const ALPHA: f32 = 0.6;
/// The colour of a place where it does not fit.
const NOT_HERE: [f32; 3] = [0.65, 0.2, 0.2];
/// What Lua may ask for in a frame: a cursor over a very large area draws one
/// tile per square, and past this nobody sees the difference.
const MOST: usize = 4096;

/// One see-through tile of this frame.
#[derive(Clone, Debug, PartialEq)]
pub struct GhostTile {
    /// The tile's name, or a picture's path.
    pub name: Rc<str>,
    pub at: [f32; 3],
    /// Pixels it is moved by (what stands on a table is higher).
    pub offset: [f32; 2],
    pub rgba: [f32; 4],
}

thread_local! {
    static TILES: RefCell<Vec<GhostTile>> = const { RefCell::new(Vec::new()) };
    static DRAW_WORLD: Cell<bool> = const { Cell::new(true) };
}

/// Starts a frame: nothing has been asked for yet.
pub fn clear() {
    TILES.with_borrow_mut(Vec::clear);
}

/// What Lua asked for in this frame.
pub fn tiles() -> Vec<GhostTile> {
    TILES.with_borrow(Clone::clone)
}

/// Whether the world is to be drawn: the map in full screen covers it, and Lua
/// turns it off meanwhile (`IsoWorld.setDrawWorld`).
pub fn draw_world() -> bool {
    DRAW_WORLD.get()
}

pub fn set_draw_world(on: bool) {
    DRAW_WORLD.set(on);
}

/// A sprite made by Lua. It has no place in the tile definitions: it borrows
/// those of the tile it shows.
#[derive(Default)]
pub(crate) struct LooseSprite {
    pub(crate) name: RefCell<Option<Rc<str>>>,
}

impl LuaObject for LooseSprite {
    fn class_name(&self) -> &str {
        SPRITE
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct Grid(GridIdx);

impl LuaObject for Grid {
    fn class_name(&self) -> &str {
        GRID
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The name of the tile that a sprite of either kind shows.
fn shown(c: &mut NativeCall<'_>) -> LuaResult<Option<Rc<str>>> {
    let this = c.arg(0);
    if let Value::Object(o) = &this {
        if let Some(loose) = o.as_any().downcast_ref::<LooseSprite>() {
            return Ok(loose.name.borrow().clone());
        }
    }
    Ok(match idx_of(&this) {
        Some(idx) => manager()?
            .try_borrow()
            .map_err(|_| LuaError::runtime("IsoSpriteManager is in use"))?
            .sprites
            .get(idx)
            .and_then(|s| s.name.as_deref().map(Rc::from)),
        None => None,
    })
}

fn ask(c: &mut NativeCall<'_>, offset: [f32; 2], rgba: [f32; 4]) -> LuaResult<usize> {
    let at = [num_arg(c, 1) as f32, num_arg(c, 2) as f32, num_arg(c, 3) as f32];
    if let Some(name) = shown(c)? {
        TILES.with_borrow_mut(|tiles| {
            if tiles.len() < MOST {
                tiles.push(GhostTile { name, at, offset, rgba });
            }
        });
    }
    Ok(0)
}

pub(crate) fn register(t: &mut Thread) {
    let b = expose_class(t, SPRITE, Some("java.lang.Object"));
    b.ctor(|c| Ok(c.push(Value::Object(Rc::new(LooseSprite::default())))));
    b.method("RenderGhostTile", |c| ask(c, [0.0; 2], [1.0, 1.0, 1.0, ALPHA]));
    b.method("RenderGhostTileRed", |c| {
        let [r, g, b] = NOT_HERE;
        ask(c, [0.0; 2], [r, g, b, ALPHA])
    });
    // `(x, y, z, r, g, b, a)` or `(x, y, z, offsetX, offsetY, r, g, b, a)`.
    b.method("RenderGhostTileColor", |c| {
        let n = |c: &NativeCall<'_>, i| num_arg(c, i) as f32;
        let (offset, first) = if c.nargs() > 8 { ([n(c, 4), n(c, 5)], 6) } else { ([0.0; 2], 4) };
        let rgba = [n(c, first), n(c, first + 1), n(c, first + 2), n(c, first + 3)];
        ask(c, offset, rgba)
    });
    b.method("getSpriteGrid", |c| {
        let grid = match idx_of(&c.arg(0)) {
            Some(idx) => manager()?
                .try_borrow()
                .map_err(|_| LuaError::runtime("IsoSpriteManager is in use"))?
                .sprites
                .get(idx)
                .and_then(|s| s.sprite_grid),
            None => None,
        };
        Ok(c.push(grid.map_or(Value::Nil, |g| Value::Object(Rc::new(Grid(g))))))
    });
    grids(t);
}

/// Gives a loose sprite the tile it shows; `false` for any other sprite.
pub(crate) fn show(this: &Value, name: Option<Rc<str>>) -> bool {
    let Value::Object(o) = this else { return false };
    let Some(loose) = o.as_any().downcast_ref::<LooseSprite>() else { return false };
    *loose.name.borrow_mut() = name;
    true
}

fn on_grid<R>(c: &NativeCall<'_>, f: impl FnOnce(&pz_world::sprite::IsoSpriteGrid) -> R) -> LuaResult<R> {
    let grid = match c.arg(0) {
        Value::Object(o) => o.as_any().downcast_ref::<Grid>().map(|g| g.0),
        _ => None,
    }
    .ok_or_else(|| LuaError::runtime("expected IsoSpriteGrid"))?;
    let manager = manager()?;
    let manager = manager.try_borrow().map_err(|_| LuaError::runtime("IsoSpriteManager is in use"))?;
    manager.grids.get(grid).map(f).ok_or_else(|| LuaError::runtime("IsoSpriteGrid of another world"))
}

fn grids(t: &mut Thread) {
    let b = expose_class(t, GRID, Some("java.lang.Object"));
    b.method("getWidth", |c| {
        let v = on_grid(c, |g| g.width)?;
        Ok(c.push(v))
    });
    b.method("getHeight", |c| {
        let v = on_grid(c, |g| g.height)?;
        Ok(c.push(v))
    });
    b.method("getLevels", |c| {
        let v = on_grid(c, |g| g.levels)?;
        Ok(c.push(v))
    });
    b.method("getSpriteCount", |c| {
        let v = on_grid(c, |g| g.sprites.len() as i32)?;
        Ok(c.push(v))
    });
    // `(x, y)` is on the floor of the grid.
    b.method("getSprite", |c| {
        let (x, y, z) = (int_arg(c, 1), int_arg(c, 2), if c.nargs() > 3 { int_arg(c, 3) } else { 0 });
        let v = on_grid(c, |g| g.get_sprite(x, y, z))?;
        Ok(c.push(sprite_value(v, false)))
    });
    // The piece that stands for the whole of it: the first there is.
    b.method("getAnchorSprite", |c| {
        let v = on_grid(c, |g| g.sprites.iter().copied().flatten().next())?;
        Ok(c.push(sprite_value(v, false)))
    });
    // Where a piece goes; -1 for one that is not of this grid.
    let pos = |name: &'static str, f: fn(i32, i32, i32) -> i32| {
        b.method(name, move |c| {
            let sprite = idx_of(&c.arg(1));
            let v = on_grid(c, |g| {
                g.sprites
                    .iter()
                    .position(|s| s.is_some() && *s == sprite)
                    .map_or(-1, |i| f(i as i32, g.width.max(1), g.height.max(1)))
            })?;
            Ok(c.push(v))
        });
    };
    pos("getSpriteIndex", |i, _, _| i);
    pos("getSpriteGridPosX", |i, w, _| i % w);
    pos("getSpriteGridPosY", |i, w, h| i / w % h);
    pos("getSpriteGridPosZ", |i, w, h| i / (w * h));
}

/// The name in a `LoadSingleTexture` call.
pub(crate) fn name_arg(c: &NativeCall<'_>, i: usize) -> Option<Rc<str>> {
    str_arg(c, i).map(|s| Rc::from(&*s))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pz_kahlua::TableRef;

    fn run(t: &mut Thread, code: &str) {
        let f = pz_kahlua::stdlib::load_string(code, Some("ghosts"), t.globals().clone()).unwrap();
        t.pcall(&f, &[]).unwrap_or_else(|(e, trace)| panic!("{e:?}\n{trace}"));
    }

    #[test]
    fn a_loose_sprite_is_drawn_where_lua_asks_and_only_that_frame() {
        let mut t = Thread::new(TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_sprites::register(&mut t);
        crate::bind_leftovers::register(&mut t);
        clear();
        run(
            &mut t,
            r#"
            local s = IsoSprite.new()
            s:RenderGhostTile(1, 2, 0)
            s:LoadSingleTexture('carpentry_02_56')
            s:RenderGhostTile(1, 2, 0)
            s:RenderGhostTileRed(3, 4, 1)
            s:RenderGhostTileColor(5, 6, 0, 0.1, 0.2, 0.3, 0.4)
            s:RenderGhostTileColor(5, 6, 0, 7, 8, 0.1, 0.2, 0.3, 0.4)
            "#,
        );
        let got = tiles();
        assert_eq!(got.len(), 4, "a sprite with no tile draws nothing");
        assert_eq!((&*got[0].name, got[0].at, got[0].rgba), ("carpentry_02_56", [1.0, 2.0, 0.0], [1.0, 1.0, 1.0, ALPHA]));
        assert_eq!(got[1].rgba, [0.65, 0.2, 0.2, ALPHA]);
        assert_eq!((got[2].offset, got[2].rgba), ([0.0; 2], [0.1, 0.2, 0.3, 0.4]));
        assert_eq!((got[3].offset, got[3].rgba), ([7.0, 8.0], [0.1, 0.2, 0.3, 0.4]));
        clear();
        assert!(tiles().is_empty());
    }
}
