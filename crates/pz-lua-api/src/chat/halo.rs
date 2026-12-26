//! `IsoGameCharacter.haloNote`: the coloured line that floats over a
//! character's head for a moment (`setHaloNote`, `HaloTextHelper`).

use crate::bind_character_sim::LuaGameCharacterRef;
use crate::hud::text_draw::{add_batched_draw, TextDrawHorizontal, TextDrawObject};
use pz_render::Rgba;
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// `haloDispTime`'s initial value.
const DISPLAY_TIME: f32 = 128.0;

struct HaloNote {
    text: Rc<RefCell<TextDrawObject>>,
    /// `haloDispTime`.
    time: Cell<f32>,
}

fn slot(chr: &LuaGameCharacterRef) -> Option<Rc<HaloNote>> {
    chr.try_borrow().ok()?.chat.halo.clone()?.downcast::<HaloNote>().ok()
}

/// `setHaloNote(text, r, g, b, time)`; without a time the last one stays.
pub fn set_note(chr: &LuaGameCharacterRef, text: &str, (r, g, b): (i32, i32, i32), time: Option<f32>) {
    let note = slot(chr).unwrap_or_else(|| {
        let note = Rc::new(HaloNote {
            text: Rc::new(RefCell::new(TextDrawObject::new(0, 255, 0, true, true, true, true, true, true))),
            time: Cell::new(DISPLAY_TIME),
        });
        let any: Rc<dyn Any> = note.clone();
        chr.borrow_mut().chat.halo = Some(any);
        note
    });
    if let Some(time) = time {
        note.time.set(time);
    }
    let mut t = note.text.borrow_mut();
    t.set_default_colors_i(r, g, b, 255);
    t.read_string(text);
    t.set_internal_tick_clock(note.time.get());
}

/// `getHaloTimerCount()`: what is left of the note's time.
pub fn timer(chr: &LuaGameCharacterRef) -> f32 {
    slot(chr).map_or(0.0, |n| n.text.borrow().get_internal_clock())
}

/// Whether the note on show already says `text`.
pub fn says(chr: &LuaGameCharacterRef, text: &str) -> bool {
    slot(chr).is_some_and(|n| {
        let t = n.text.borrow();
        t.get_internal_clock() > 0.0 && t.get_original().contains(text)
    })
}

/// One frame of the note's clock (`updateInternalTickClock`).
pub fn tick(chr: &LuaGameCharacterRef) {
    if let Some(n) = slot(chr) {
        n.text.borrow_mut().update_internal_tick_clock();
    }
}

/// The note's part of `renderlast()`: drawn upwards from `y`, fading out in
/// the last quarter of its time. Returns the `y` left for what goes above.
pub fn render_last(chr: &LuaGameCharacterRef, x: i32, y: i32) -> i32 {
    let Some(n) = slot(chr) else { return y };
    let (clock, height, color) = {
        let t = n.text.borrow();
        (t.get_internal_clock(), t.get_height(), t.default_color())
    };
    if clock <= 0.0 {
        return y;
    }
    let alpha = (clock / (n.time.get() / 4.0)).min(1.0);
    let y = y - height - 2;
    let Rgba(r, g, b, _) = color;
    add_batched_draw(&n.text, TextDrawHorizontal::Center, f64::from(x), f64::from(y), Rgba(r, g, b, alpha), true);
    y
}
