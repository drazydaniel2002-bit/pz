//! What is written on a map: the player's stamps and notes and the names
//! the map comes with (`WorldMapSymbols`), as `UIWorldMapV2.getSymbolsAPIv2`
//! gives them to Lua.
//!
//! The marks belong to the map item, not to the window that shows it: the
//! world map and the minimap show the same ones, each found map its own.
//! Ours are saved in a file of our own ([`FILE`]) beside the game's.

use super::ui::{MapState, UIWorldMap};
use crate::expose::{bool_arg, expose_class, int_arg, num_arg, str_arg};
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use pz_render::Rgba;
use pz_text::UIFont;
use pz_ui::sprite::UiDrawCmd;
use pz_ui::{with_ui, UIElement};
use pz_worldmap::style::{eval_color, LayerKind};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

pub const SYMBOLS_API: &str = "zombie.worldMap.symbols.WorldMapSymbolsV2";
pub const SYMBOL: &str = "zombie.worldMap.symbols.WorldMapBaseSymbolV2";
pub const MAP_ITEM: &str = "zombie.inventory.types.MapItem";
const FILE: &str = "cuarentena_mapa.txt";
/// The text layer of the notes, and of what names none.
const NOTE_LAYER: &str = "text-note";
/// The world map's own marks: no item has this number.
pub const WORLD: i32 = -1;
/// However far the map is, a player's mark keeps this height in pixels.
const LEAST_HEIGHT: f32 = 14.0;

#[derive(Clone, Debug, PartialEq)]
pub enum What {
    Stamp(String),
    Text { text: String, translated: bool, layer: String },
}

/// A stamp or a text on a map.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub what: What,
    pub x: f32,
    pub y: f32,
    pub anchor: (f32, f32),
    pub scale: f32,
    /// In degrees, clockwise.
    pub rotation: f32,
    /// Without alpha it has the colour of its layer.
    pub color: [f32; 4],
    pub apply_zoom: bool,
    /// Lies on the ground, turned with the map.
    pub match_perspective: bool,
    pub zooms: (f32, f32),
    pub visible: bool,
    /// The player's, and not part of the map.
    pub user: bool,
}

impl Mark {
    pub fn new(what: What, x: f32, y: f32) -> Self {
        let text = matches!(what, What::Text { .. });
        Mark {
            what,
            x,
            y,
            anchor: (0.0, 0.0),
            scale: 1.0,
            rotation: 0.0,
            color: if text { [0.0; 4] } else { [0.0, 0.0, 0.0, 1.0] },
            apply_zoom: true,
            match_perspective: false,
            zooms: (0.0, 24.0),
            visible: true,
            user: true,
        }
    }
}

/// A mark as Lua holds it, for as long as it is on a map.
pub struct SymbolObj {
    pub mark: RefCell<Mark>,
    /// The window that last gave it to Lua: `getDisplayX` and the like are
    /// about that one.
    view: RefCell<Weak<UIElement>>,
}

impl LuaObject for SymbolObj {
    fn class_name(&self) -> &str {
        SYMBOL
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The marks of a map.
#[derive(Default)]
pub struct Marks {
    pub list: RefCell<Vec<Rc<SymbolObj>>>,
    /// The names it comes with are already in.
    named: Cell<bool>,
}

impl Marks {
    pub fn add(&self, mark: Mark) -> Rc<SymbolObj> {
        let s = Rc::new(SymbolObj { mark: RefCell::new(mark), view: RefCell::new(Weak::new()) });
        self.list.borrow_mut().push(s.clone());
        s
    }
}

thread_local! {
    /// The marks of each map, by item; `None` before the world's are read.
    static MAPS: RefCell<Option<HashMap<i32, Rc<Marks>>>> = const { RefCell::new(None) };
    static SINGLETON: RefCell<Option<Value>> = const { RefCell::new(None) };
}

// ---- the file ----

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\t', "\\t").replace('\n', "\\n").replace('\r', "")
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('t') => out.push('\t'),
                Some('n') => out.push('\n'),
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

fn write_line(map: i32, m: &Mark) -> String {
    let (kind, id, text) = match &m.what {
        What::Stamp(id) => ("stamp", id.as_str(), ""),
        What::Text { text, translated: false, layer } => ("text", layer.as_str(), text.as_str()),
        What::Text { text, translated: true, layer } => ("key", layer.as_str(), text.as_str()),
    };
    let c = m.color;
    format!(
        "{map}\t{kind}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
        escape(id),
        m.x,
        m.y,
        m.anchor.0,
        m.anchor.1,
        m.scale,
        m.rotation,
        c[0],
        c[1],
        c[2],
        c[3],
        m.apply_zoom as u8,
        m.match_perspective as u8,
        m.zooms.0,
        m.zooms.1,
        escape(text),
    )
}

fn read_line(line: &str) -> Option<(i32, Mark)> {
    let f: Vec<&str> = line.split('\t').collect();
    let [map, kind, id, rest @ .., text] = f.as_slice() else { return None };
    let n: Vec<f32> = rest.iter().map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite())).collect::<Option<_>>()?;
    let [x, y, ax, ay, scale, rotation, r, g, b, a, zoom, flat, from, to] = n[..] else { return None };
    let (id, text) = (unescape(id), unescape(text));
    let what = match *kind {
        "stamp" => What::Stamp(id),
        "text" => What::Text { text, translated: false, layer: id },
        "key" => What::Text { text, translated: true, layer: id },
        _ => return None,
    };
    let mut m = Mark::new(what, x, y);
    m.anchor = (ax, ay);
    m.scale = scale;
    m.rotation = rotation;
    m.color = [r, g, b, a];
    m.apply_zoom = zoom != 0.0;
    m.match_perspective = flat != 0.0;
    m.zooms = (from, to);
    Some((map.parse().ok()?, m))
}

/// The marks of map `item` ([`WORLD`]: the world map's), read from the save
/// the first time.
pub fn marks_of(item: i32) -> Rc<Marks> {
    MAPS.with(|maps| {
        let mut maps = maps.borrow_mut();
        let maps = maps.get_or_insert_with(|| {
            let mut maps: HashMap<i32, Rc<Marks>> = HashMap::new();
            let text = super::visited::file_in_save(FILE).and_then(|p| std::fs::read_to_string(p).ok());
            for (map, mark) in text.as_deref().unwrap_or("").lines().filter_map(read_line) {
                maps.entry(map).or_default().add(mark);
            }
            maps
        });
        maps.entry(item).or_default().clone()
    })
}

/// Writes the players' marks to the save.
pub fn save_all() {
    let text = MAPS.with(|maps| {
        let maps = maps.borrow();
        let maps = maps.as_ref()?;
        let mut ids: Vec<&i32> = maps.keys().collect();
        ids.sort();
        let mut out = String::new();
        for id in ids {
            for s in maps[id].list.borrow().iter() {
                let m = s.mark.borrow();
                if m.user {
                    out.push_str(&write_line(*id, &m));
                }
            }
        }
        Some(out)
    });
    let Some(text) = text else { return };
    if crate::bind_core::shared_core().borrow().is_no_save() {
        return;
    }
    let Some(path) = super::visited::file_in_save(FILE) else { return };
    if text.is_empty() && !path.exists() {
        return;
    }
    // A write cut short must not take the old marks with it.
    let part = path.with_extension("part");
    if let Err(e) = std::fs::write(&part, text).and_then(|()| std::fs::rename(&part, &path)) {
        eprintln!("map marks: {e}");
    }
}

pub fn reset() {
    MAPS.with(|m| *m.borrow_mut() = None);
}

// ---- where they are on the screen ----

/// How a mark lies on the window, in its pixels.
#[derive(Clone, Copy, Debug)]
struct Lie {
    /// Where its anchor is.
    at: (f32, f32),
    /// Its size before it is turned.
    size: (f32, f32),
    anchor: (f32, f32),
    /// A pixel to its right and one down.
    right: (f32, f32),
    down: (f32, f32),
    scale: f32,
}

impl Lie {
    /// The point `(u, v)` of it (0 to its size).
    fn point(&self, u: f32, v: f32) -> (f32, f32) {
        let (u, v) = (u - self.anchor.0 * self.size.0, v - self.anchor.1 * self.size.1);
        (self.at.0 + self.right.0 * u + self.down.0 * v, self.at.1 + self.right.1 * u + self.down.1 * v)
    }
    fn corners(&self) -> [(f32, f32); 4] {
        let (w, h) = self.size;
        [self.point(0.0, 0.0), self.point(w, 0.0), self.point(w, h), self.point(0.0, h)]
    }
    fn holds(&self, x: f32, y: f32) -> bool {
        let (dx, dy) = (x - self.at.0, y - self.at.1);
        let det = self.right.0 * self.down.1 - self.down.0 * self.right.1;
        if det.abs() < 1.0e-6 {
            return false;
        }
        let u = (dx * self.down.1 - dy * self.down.0) / det + self.anchor.0 * self.size.0;
        let v = (dy * self.right.0 - dx * self.right.1) / det + self.anchor.1 * self.size.1;
        (0.0..=self.size.0).contains(&u) && (0.0..=self.size.1).contains(&v)
    }
}

fn shown_text(m: &Mark) -> String {
    match &m.what {
        What::Text { text, translated: true, .. } => crate::bind_text::translate(text),
        What::Text { text, .. } => text.clone(),
        What::Stamp(_) => String::new(),
    }
}

/// A text layer's font, the height of its line and its colour now.
fn layer_look(s: &MapState, layer: &str) -> (UIFont, f32, [f32; 4]) {
    let layer = s.style.get_text_style_layer_or_default(layer);
    let layer = layer.borrow();
    match &layer.kind {
        LayerKind::Text { font, line_height, fill } => {
            let c = eval_color(s.renderer.get_display_zoom_f(), fill);
            (*font, *line_height as f32, [c.r, c.g, c.b, c.a])
        }
        _ => (UIFont::Medium, 20.0, [0.0, 0.0, 0.0, 1.0]),
    }
}

/// The size at scale 1, in pixels.
fn natural_size(s: &MapState, m: &Mark) -> (f32, f32) {
    match &m.what {
        What::Stamp(id) => crate::bind_map_symbols::instance()
            .borrow()
            .symbol_by_id(id)
            .map_or((20.0, 20.0), |d| (d.width as f32, d.height as f32)),
        What::Text { layer, .. } => {
            let (font, line, _) = layer_look(s, layer);
            text_size(font, line, &shown_text(m))
        }
    }
}

fn text_size(font: UIFont, line: f32, text: &str) -> (f32, f32) {
    let one = pz_ui::draw::font_height(Some(font)).max(1) as f32;
    let k = line / one;
    let lines = text.split('\n').count().max(1) as f32;
    (pz_ui::draw::measure_string_x(Some(font), text) as f32 * k, line * lines)
}

fn display_scale(s: &MapState, scale: f32, apply_zoom: bool) -> f32 {
    if apply_zoom {
        scale * s.renderer.get_world_scale(s.renderer.get_display_zoom_f())
    } else {
        scale
    }
}

fn to_ui(s: &MapState, x: f32, y: f32) -> (f32, f32) {
    let r = &s.renderer;
    r.world_to_ui_mvp(
        x,
        y,
        r.get_display_zoom_f(),
        r.get_center_world_x(),
        r.get_center_world_y(),
        r.get_model_view_projection_matrix(),
    )
}

fn lie(s: &MapState, m: &Mark) -> Lie {
    let (w, h) = natural_size(s, m);
    let mut scale = display_scale(s, m.scale, m.apply_zoom);
    if m.user && m.apply_zoom && h * scale < LEAST_HEIGHT {
        scale = LEAST_HEIGHT / h.max(1.0);
    }
    let at = to_ui(s, m.x, m.y);
    let (sin, cos) = m.rotation.to_radians().sin_cos();
    let (mut right, mut down) = ((cos, sin), (-sin, cos));
    if m.match_perspective {
        // What a square east and one south are on the screen.
        let k = 1.0 / s.renderer.get_world_scale(s.renderer.get_display_zoom_f());
        let (e, so) = (to_ui(s, m.x + 1.0, m.y), to_ui(s, m.x, m.y + 1.0));
        let (ex, ey) = ((e.0 - at.0) * k, (e.1 - at.1) * k);
        let (sx, sy) = ((so.0 - at.0) * k, (so.1 - at.1) * k);
        let turn = |v: (f32, f32)| (ex * v.0 + sx * v.1, ey * v.0 + sy * v.1);
        (right, down) = (turn(right), turn(down));
    }
    Lie { at, size: (w * scale, h * scale), anchor: m.anchor, right, down, scale }
}

fn in_view(s: &MapState, m: &Mark) -> bool {
    let zoom = s.renderer.get_display_zoom_f();
    m.visible && zoom >= m.zooms.0 && zoom <= m.zooms.1
}

// ---- drawing ----

/// Draws `text` with its upper left corner through `place`, which takes a
/// point of the text (in pixels of the font) to the screen.
fn draw_text_through(font: UIFont, text: &str, color: Rgba, place: impl Fn(f32, f32) -> (f32, f32)) {
    let from = with_ui(|m| m.sprite.cmds.len());
    pz_ui::draw::draw_string(Some(font), 0.0, 0.0, 1.0, text, color, pz_ui::TextAlign::Left, false);
    with_ui(|m| {
        for c in m.sprite.cmds.iter_mut().skip(from) {
            if let UiDrawCmd::Render(pz_render::DrawCmd::Sprite(s) | pz_render::DrawCmd::SampledSprite { sprite: s, .. }) = c {
                for i in 0..4 {
                    (s.x[i], s.y[i]) = place(s.x[i], s.y[i]);
                }
            }
        }
    });
}

fn color_of(m: &Mark, layer: [f32; 4]) -> Rgba {
    let c = if m.color[3] > 0.0 { m.color } else { layer };
    // A name that fades with the zoom also does in a colour of its own.
    let fade = if m.color[3] > 0.0 && !m.user { layer[3] } else { 1.0 };
    Rgba(c[0], c[1], c[2], c[3] * fade)
}

/// Draws the marks over the map of `el`.
pub(super) fn render(map: &UIWorldMap, el: &UIElement) {
    let marks = map.marks();
    let s = map.st();
    if !s.renderer.has_map() || !s.renderer.get_boolean("Symbols") {
        return;
    }
    let (ax, ay) = (el.get_absolute_x() as i32 as f32, el.get_absolute_y() as i32 as f32);
    let (w, h) = (el.get_width() as f32, el.get_height() as f32);
    for m in marks.list.borrow().iter() {
        let m = m.mark.borrow();
        if !in_view(&s, &m) {
            continue;
        }
        // Far from the window before measuring any text.
        let at = to_ui(&s, m.x, m.y);
        const FAR: f32 = 1500.0;
        if at.0 < -FAR || at.1 < -FAR || at.0 > w + FAR || at.1 > h + FAR {
            continue;
        }
        let l = lie(&s, &m);
        let c = l.corners();
        if c.iter().all(|p| p.0 < 0.0) || c.iter().all(|p| p.0 > w) || c.iter().all(|p| p.1 < 0.0) || c.iter().all(|p| p.1 > h) {
            continue;
        }
        match &m.what {
            What::Stamp(id) => {
                let path = crate::bind_map_symbols::instance().borrow().symbol_by_id(id).map(|d| d.texture_path.clone());
                let Some(tex) = path.and_then(|p| crate::bind_render::get_shared_texture(&p)) else { continue };
                let points = c.map(|p| [ax + p.0, ay + p.1]);
                with_ui(|u| u.sprite.render4(Some(&tex), points, color_of(&m, [0.0, 0.0, 0.0, 1.0])));
            }
            What::Text { layer, .. } => {
                let (font, line, look) = layer_look(&s, layer);
                let color = color_of(&m, look);
                if color.3 <= 0.0 {
                    continue;
                }
                let k = l.scale * line / pz_ui::draw::font_height(Some(font)).max(1) as f32;
                draw_text_through(font, &shown_text(&m), color, |x, y| {
                    let p = l.point(x * k, y * k);
                    (ax + p.0, ay + p.1)
                });
            }
        }
    }
}

/// Draws the names of the streets that fit in them.
pub(super) fn render_streets(map: &UIWorldMap, el: &UIElement) {
    /// Closer than this the streets are wide enough to write on.
    const FROM_ZOOM: f32 = 13.0;
    let s = map.st();
    if !s.renderer.has_map() || !s.renderer.get_boolean("ShowStreetNames") || s.renderer.get_display_zoom_f() < FROM_ZOOM {
        return;
    }
    let (ax, ay) = (el.get_absolute_x() as i32 as f32, el.get_absolute_y() as i32 as f32);
    let (w, h) = (el.get_width() as f32, el.get_height() as f32);
    let (font, _, look) = layer_look(&s, "text-street");
    if look[3] <= 0.0 || s.streets.is_empty() {
        return;
    }
    // The part of the world on the window.
    let r = &s.renderer;
    let mut view = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for (x, y) in [(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)] {
        let p = r.ui_to_world_mvp(
            x,
            y,
            r.get_display_zoom_f(),
            r.get_center_world_x(),
            r.get_center_world_y(),
            r.get_model_view_projection_matrix(),
        );
        view = [view[0].min(p.0), view[1].min(p.1), view[2].max(p.0), view[3].max(p.1)];
    }
    let one = pz_ui::draw::font_height(Some(font)).max(1) as f32;
    let per_square = r.get_world_scale(r.get_display_zoom_f());
    // No names where the map is still covered.
    let hide = r.get_boolean("HideUnvisited") && super::visited::has_instance();
    let been = |x: f32, y: f32| {
        let (x, y) = r.ui_to_world_mvp(
            x,
            y,
            r.get_display_zoom_f(),
            r.get_center_world_x(),
            r.get_center_world_y(),
            r.get_model_view_projection_matrix(),
        );
        let (x, y) = (x as i32, y as i32);
        super::visited::with_instance(|v| v.is_known(x, y, x, y) || v.is_visited(x, y, x, y)).unwrap_or(true)
    };
    let mut line = Vec::new();
    for street in s.streets.iter().flat_map(|f| f.streets.iter()).filter(|st| st.may_show(view)) {
        let k = (street.width * per_square * 0.8).clamp(11.0, 22.0) / one;
        let long = pz_ui::draw::measure_string_x(Some(font), &street.name) as f32 * k;
        line.clear();
        line.extend(street.points.iter().map(|p| to_ui(&s, p.0, p.1)));
        for p in pz_worldmap::streets::name_places(&line, long, 600.0) {
            if p.x < -long || p.y < -long || p.x > w + long || p.y > h + long || hide && !been(p.x, p.y) {
                continue;
            }
            let (cx, cy) = p.along;
            draw_text_through(font, &street.name, Rgba(look[0], look[1], look[2], look[3]), |x, y| {
                let (u, v) = (x * k - long / 2.0, y * k - one * k / 2.0);
                (ax + p.x + cx * u - cy * v, ay + p.y + cy * u + cx * v)
            });
        }
    }
}

/// A file of streets, shared by the windows that show it.
pub struct StreetFile {
    pub name: String,
    pub streets: Vec<pz_worldmap::streets::Street>,
}

/// The streets of a `streets.xml`, read once.
pub fn street_file(name: &str) -> Option<Rc<StreetFile>> {
    thread_local! {
        static READ: RefCell<HashMap<String, Rc<StreetFile>>> = RefCell::new(HashMap::new());
    }
    let path = super::fs_get_string(name);
    if let Some(f) = READ.with(|r| r.borrow().get(&path).cloned()) {
        return Some(f);
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let streets = match pz_worldmap::streets::read(&text) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{path}: {e}");
            return None;
        }
    };
    let f = Rc::new(StreetFile { name: name.to_string(), streets });
    READ.with(|r| r.borrow_mut().insert(path, f.clone()));
    Some(f)
}

// ---- for Lua ----

fn symbol_arg(c: &NativeCall<'_>, i: usize) -> LuaResult<Rc<SymbolObj>> {
    if let Value::Object(o) = c.arg(i) {
        let o: Rc<dyn Any> = o;
        if let Ok(s) = o.downcast::<SymbolObj>() {
            return Ok(s);
        }
    }
    Err(LuaError::runtime("Expected a map symbol"))
}

fn font_layer(c: &NativeCall<'_>, i: usize) -> String {
    match c.arg(i) {
        Value::Str(s) => s.to_string(),
        // `WorldMapSymbolsV1` names a font.
        _ => NOTE_LAYER.to_string(),
    }
}

/// The map window behind the API object.
fn view(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
    super::map_el(c)
}

fn with_marks<R>(c: &NativeCall<'_>, f: impl FnOnce(&Rc<UIElement>, &Marks) -> R) -> LuaResult<R> {
    let el = view(c)?;
    let marks = el.ext::<UIWorldMap>().unwrap().marks();
    Ok(f(&el, &marks))
}

fn hand(el: &Rc<UIElement>, s: &Rc<SymbolObj>) -> Value {
    *s.view.borrow_mut() = Rc::downgrade(el);
    Value::Object(s.clone())
}

fn lie_of(s: &SymbolObj) -> Option<Lie> {
    let el = s.view.borrow().upgrade()?;
    let map = el.ext::<UIWorldMap>()?;
    let st = map.st();
    let l = lie(&st, &s.mark.borrow());
    Some(l)
}

/// The least corner and the size of the box around it.
fn bounds(l: &Lie) -> [f32; 4] {
    let c = l.corners();
    let x0 = c.iter().map(|p| p.0).fold(f32::MAX, f32::min);
    let y0 = c.iter().map(|p| p.1).fold(f32::MAX, f32::min);
    let x1 = c.iter().map(|p| p.0).fold(f32::MIN, f32::max);
    let y1 = c.iter().map(|p| p.1).fold(f32::MIN, f32::max);
    [x0, y0, x1 - x0, y1 - y0]
}

fn name_the_places(c: &mut NativeCall<'_>, again: bool) -> LuaResult<()> {
    let el = view(c)?;
    let marks = el.ext::<UIWorldMap>().unwrap().marks();
    if again {
        marks.list.borrow_mut().retain(|s| s.mark.borrow().user);
    } else if marks.named.get() {
        return Ok(());
    }
    marks.named.set(true);
    let Some(table) = el.get_table() else { return Ok(()) };
    let before = marks.list.borrow().len();
    if let Value::Table(utils) = c.thread.globals().get_str("MapUtils") {
        let init = utils.get_str("initDefaultAnnotations");
        if !init.is_nil() {
            c.thread.call(&init, &[Value::Table(table)])?;
        }
    }
    // Whatever that wrote is the map's and not the player's.
    for s in marks.list.borrow().iter().skip(before) {
        s.mark.borrow_mut().user = false;
    }
    // The player's go over them.
    marks.list.borrow_mut().sort_by_key(|s| s.mark.borrow().user);
    Ok(())
}

/// `Stash.applyAnnotations(uiWorldMap)`: what a treasure map says.
pub fn write_note(map: &Value, what: What, at: (f32, f32), anchor: (f32, f32), rotation: f32, rgb: [f32; 3]) {
    let Some(el) = crate::bind_ui::element_of(map) else { return };
    let Some(map) = el.ext::<UIWorldMap>() else { return };
    let mut m = Mark::new(what, at.0, at.1);
    m.anchor = anchor;
    m.rotation = rotation;
    m.scale = 0.666;
    m.color = [rgb[0], rgb[1], rgb[2], 1.0];
    m.user = false;
    let marks = map.marks();
    let there = marks.list.borrow().iter().any(|s| *s.mark.borrow() == m);
    if !there {
        marks.add(m);
    }
}

pub(super) fn register_on_api(b: &crate::expose::ClassBuilder) {
    for name in ["getSymbolsAPI", "getSymbolsAPIv2", "getSymbolsAPIv1"] {
        b.method(name, |c| {
            let el = view(c)?;
            let v = el.ext::<UIWorldMap>().unwrap().symbols_api.borrow_mut().get_or_insert_with(|| {
                Rc::new(SymbolsApi { el: Rc::downgrade(&el) }) as Rc<dyn LuaObject>
            }).clone();
            Ok(c.push(Value::Object(v)))
        });
    }
    b.method("getStreetsAPI", |c| {
        let el = view(c)?;
        Ok(c.push(Value::Object(Rc::new(StreetsApi { el: Rc::downgrade(&el) }))))
    });
    b.method("getMarkersAPI", |c| {
        let el = view(c)?;
        Ok(c.push(Value::Object(Rc::new(MarkersApi { el: Rc::downgrade(&el) }))))
    });
    b.method("setMapItem", |c| {
        let id = match c.arg(1) {
            Value::Object(o) if o.as_any().is::<WorldMapItem>() => WORLD,
            v => crate::bind_items::item_arg_value(&v).map_or(WORLD, |i| i.borrow().id),
        };
        let el = view(c)?;
        el.ext::<UIWorldMap>().unwrap().set_marks(marks_of(id));
        Ok(0)
    });
}

/// `MapItem.getSingleton()`: the item the world map's marks are kept with.
pub struct WorldMapItem;

impl LuaObject for WorldMapItem {
    fn class_name(&self) -> &str {
        MAP_ITEM
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

macro_rules! api_object {
    ($ty:ident, $class:expr) => {
        pub struct $ty {
            pub(super) el: Weak<UIElement>,
        }
        impl LuaObject for $ty {
            fn class_name(&self) -> &str {
                $class
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
        }
    };
}
const STREETS_API: &str = "zombie.worldMap.streets.WorldMapStreetsV1";
const MARKERS_API: &str = "zombie.worldMap.markers.WorldMapMarkersV1";
api_object!(SymbolsApi, SYMBOLS_API);
api_object!(StreetsApi, STREETS_API);
api_object!(MarkersApi, MARKERS_API);

/// The element of one of this module's API objects.
pub(super) fn element_behind(o: &dyn LuaObject) -> Option<Rc<UIElement>> {
    let a = o.as_any();
    let el = a
        .downcast_ref::<SymbolsApi>()
        .map(|s| &s.el)
        .or_else(|| a.downcast_ref::<StreetsApi>().map(|s| &s.el))
        .or_else(|| a.downcast_ref::<MarkersApi>().map(|s| &s.el))?;
    el.upgrade()
}

fn optional(c: &NativeCall<'_>, i: usize, or: f32) -> f32 {
    if c.arg(i).is_nil() {
        or
    } else {
        num_arg(c, i) as f32
    }
}

fn register_symbols(thread: &mut Thread) {
    let b = expose_class(thread, SYMBOLS_API, None);
    // `addTexture(id, x, y[, anchorX, anchorY, scale, r, g, b, a])`.
    b.method("addTexture", |c| {
        let id = str_arg(c, 1).map(|s| s.to_string()).unwrap_or_default();
        let mut m = Mark::new(What::Stamp(id), num_arg(c, 2) as f32, num_arg(c, 3) as f32);
        m.anchor = (optional(c, 4, 0.0), optional(c, 5, 0.0));
        m.scale = optional(c, 6, 1.0);
        m.color = [optional(c, 7, 1.0), optional(c, 8, 1.0), optional(c, 9, 1.0), optional(c, 10, 1.0)];
        let v = with_marks(c, |el, marks| hand(el, &marks.add(m)))?;
        Ok(c.push(v))
    });
    for (name, translated) in [("addTranslatedText", true), ("addUntranslatedText", false)] {
        b.method(name, move |c| {
            let text = str_arg(c, 1).map(|s| s.to_string()).unwrap_or_default();
            let what = What::Text { text, translated, layer: font_layer(c, 2) };
            let mut m = Mark::new(what, num_arg(c, 3) as f32, num_arg(c, 4) as f32);
            if !c.arg(5).is_nil() {
                m.color = [optional(c, 5, 0.0), optional(c, 6, 0.0), optional(c, 7, 0.0), optional(c, 8, 1.0)];
            }
            let v = with_marks(c, |el, marks| hand(el, &marks.add(m)))?;
            Ok(c.push(v))
        });
    }
    b.method("clear", |c| {
        with_marks(c, |_, m| m.list.borrow_mut().clear())?;
        Ok(0)
    });
    b.method("clearUserAnnotations", |c| {
        with_marks(c, |_, m| m.list.borrow_mut().retain(|s| !s.mark.borrow().user))?;
        Ok(0)
    });
    b.method("initDefaultAnnotations", |c| name_the_places(c, false).map(|()| 0));
    b.method("reinitDefaultAnnotations", |c| name_the_places(c, true).map(|()| 0));
    b.method("getSymbolCount", |c| {
        let n = with_marks(c, |_, m| m.list.borrow().len())?;
        Ok(c.push(n as f64))
    });
    b.method("getSymbolByIndex", |c| {
        let i = int_arg(c, 1);
        let v = with_marks(c, |el, m| usize::try_from(i).ok().and_then(|i| m.list.borrow().get(i).cloned()).map(|s| hand(el, &s)))?;
        match v {
            Some(v) => Ok(c.push(v)),
            None => Err(LuaError::Runtime {
                message: format!("Index {i} out of bounds"),
                class: "java.lang.IndexOutOfBoundsException",
            }),
        }
    });
    b.method("removeSymbolByIndex", |c| {
        let i = int_arg(c, 1);
        with_marks(c, |_, m| {
            let mut list = m.list.borrow_mut();
            if usize::try_from(i).is_ok_and(|i| i < list.len()) {
                list.remove(i as usize);
            }
        })?;
        Ok(0)
    });
    for name in ["removeSymbol", "sendRemoveSymbol"] {
        b.method(name, |c| {
            let s = symbol_arg(c, 1)?;
            with_marks(c, |_, m| m.list.borrow_mut().retain(|o| !Rc::ptr_eq(o, &s)))?;
            Ok(0)
        });
    }
    // The topmost of the player's under a point of the window, or -1.
    b.method("hitTest", |c| {
        let (x, y) = (num_arg(c, 1) as f32, num_arg(c, 2) as f32);
        let el = view(c)?;
        let map = el.ext::<UIWorldMap>().unwrap();
        let marks = map.marks();
        let st = map.st();
        let i = marks
            .list
            .borrow()
            .iter()
            .rposition(|s| {
                let m = s.mark.borrow();
                m.user && in_view(&st, &m) && lie(&st, &m).holds(x, y)
            })
            .map_or(-1, |i| i as i32);
        Ok(c.push(i))
    });
    b.method("getDisplayScale", |c| {
        let el = view(c)?;
        let map = el.ext::<UIWorldMap>().unwrap();
        // `(layerID, scale, applyZoom)`.
        let v = display_scale(&map.st(), num_arg(c, 2) as f32, bool_arg(c, 3));
        Ok(c.push(v as f64))
    });
    b.method("getTextLayoutHeight", |c| {
        let (text, layer) = (str_arg(c, 1).unwrap_or_else(|| "".into()), font_layer(c, 2));
        let el = view(c)?;
        let map = el.ext::<UIWorldMap>().unwrap();
        let (font, line, _) = layer_look(&map.st(), &layer);
        let v = text_size(font, line, &text).1;
        Ok(c.push(v as f64))
    });
    for name in ["getDefaultLayerID", "getDefaultTextLayerID"] {
        b.method(name, |c| Ok(c.push(Value::str(NOTE_LAYER))));
    }
    b.method("setUserEditing", |_c| Ok(0));
    b.method("isUserEditing", |c| Ok(c.push(false)));
    // One player: nobody to tell, no one else's marks to hide.
    for name in ["sendModifySymbol", "sendShareSymbol", "sendSetPrivateSymbol", "setAuthorHidden"] {
        b.method(name, |_c| Ok(0));
    }
    b.method("isAuthorHidden", |c| Ok(c.push(false)));
}

fn register_symbol(thread: &mut Thread) {
    let b = expose_class(thread, SYMBOL, None);
    macro_rules! get {
        ($name:literal, |$m:ident| $v:expr) => {
            b.method($name, |c| {
                let s = symbol_arg(c, 0)?;
                let v = {
                    let $m = s.mark.borrow();
                    $v
                };
                Ok(c.push(v))
            });
        };
    }
    macro_rules! set {
        ($name:literal, |$m:ident, $c:ident| $v:expr) => {
            b.method($name, |$c| {
                let s = symbol_arg($c, 0)?;
                let mut $m = s.mark.borrow_mut();
                $v;
                Ok(0)
            });
        };
    }
    get!("getWorldX", |m| m.x as f64);
    get!("getWorldY", |m| m.y as f64);
    get!("getAnchorX", |m| m.anchor.0 as f64);
    get!("getAnchorY", |m| m.anchor.1 as f64);
    get!("getScale", |m| m.scale as f64);
    get!("getRotation", |m| m.rotation as f64);
    get!("getRed", |m| m.color[0] as f64);
    get!("getGreen", |m| m.color[1] as f64);
    get!("getBlue", |m| m.color[2] as f64);
    get!("getAlpha", |m| m.color[3] as f64);
    get!("hasCustomColor", |m| m.color[3] > 0.0);
    get!("isApplyZoom", |m| m.apply_zoom);
    get!("isMatchPerspective", |m| m.match_perspective);
    get!("getMinZoom", |m| m.zooms.0 as f64);
    get!("getMaxZoom", |m| m.zooms.1 as f64);
    get!("isVisible", |m| m.visible);
    get!("isUserDefined", |m| m.user);
    get!("isText", |m| matches!(m.what, What::Text { .. }));
    get!("isTexture", |m| matches!(m.what, What::Stamp(_)));
    get!("canClientModify", |m| m.user);
    for name in ["isShared", "isVisibleToEveryone", "isVisibleToFaction", "isVisibleToSafehouse", "isPrivate"] {
        b.method(name, move |c| Ok(c.push(name == "isPrivate")));
    }
    b.method("getAuthor", |c| Ok(c.push(Value::Nil)));
    b.method("getVisibleToPlayers", |c| Ok(c.push(0.0)));
    b.method("getSymbolID", |c| {
        let s = symbol_arg(c, 0)?;
        let v = match &s.mark.borrow().what {
            What::Stamp(id) => Value::str(id),
            What::Text { .. } => Value::Nil,
        };
        Ok(c.push(v))
    });
    b.method("getLayerID", |c| {
        let s = symbol_arg(c, 0)?;
        let v = match &s.mark.borrow().what {
            What::Text { layer, .. } => Value::str(layer),
            What::Stamp(_) => Value::str(NOTE_LAYER),
        };
        Ok(c.push(v))
    });
    for (name, key) in [("getTranslatedText", false), ("getUntranslatedText", true)] {
        b.method(name, move |c| {
            let s = symbol_arg(c, 0)?;
            let v = {
                let m = s.mark.borrow();
                match (&m.what, key) {
                    (What::Text { text, translated, .. }, true) => translated.then(|| text.clone()),
                    (What::Text { .. }, false) => Some(shown_text(&m)),
                    (What::Stamp(_), _) => None,
                }
            };
            Ok(c.push(v.map_or(Value::Nil, |v| Value::str(&v))))
        });
    }
    // As the class has them: the first a text as it is, the second a key.
    for (name, key) in [("setTranslatedText", false), ("setUntranslatedText", true)] {
        b.method(name, move |c| {
            let new = str_arg(c, 1).map(|s| s.to_string()).unwrap_or_default();
            if let What::Text { text, translated, .. } = &mut symbol_arg(c, 0)?.mark.borrow_mut().what {
                (*text, *translated) = (new, key);
            }
            Ok(0)
        });
    }
    set!("setLayerID", |m, c| {
        let id = font_layer(c, 1);
        if let What::Text { layer, .. } = &mut m.what {
            *layer = id;
        }
    });
    set!("setPosition", |m, c| (m.x, m.y) = (num_arg(c, 1) as f32, num_arg(c, 2) as f32));
    set!("setAnchor", |m, c| m.anchor = (num_arg(c, 1) as f32, num_arg(c, 2) as f32));
    set!("setScale", |m, c| m.scale = num_arg(c, 1) as f32);
    set!("setRotation", |m, c| m.rotation = num_arg(c, 1) as f32);
    set!("setRGBA", |m, c| m.color = [1, 2, 3, 4].map(|i| num_arg(c, i) as f32));
    set!("setApplyZoom", |m, c| m.apply_zoom = bool_arg(c, 1));
    set!("setMatchPerspective", |m, c| m.match_perspective = bool_arg(c, 1));
    set!("setMinZoom", |m, c| m.zooms.0 = num_arg(c, 1) as f32);
    set!("setMaxZoom", |m, c| m.zooms.1 = num_arg(c, 1) as f32);
    set!("setVisible", |m, c| m.visible = bool_arg(c, 1));
    set!("setUserDefined", |m, c| m.user = bool_arg(c, 1));
    for name in ["setSharing", "setPrivate", "setVisibleToEveryone", "setVisibleToFaction", "setVisibleToSafehouse"] {
        b.method(name, |_c| Ok(0));
    }
    for (name, i) in [("getDisplayX", 0), ("getDisplayY", 1), ("getDisplayWidth", 2), ("getDisplayHeight", 3)] {
        b.method(name, move |c| {
            let v = lie_of(&*symbol_arg(c, 0)?).map_or(0.0, |l| bounds(&l)[i]);
            Ok(c.push(v as f64))
        });
    }
    b.method("getDisplayScale", |c| {
        let v = lie_of(&*symbol_arg(c, 0)?).map_or(1.0, |l| l.scale);
        Ok(c.push(v as f64))
    });
    // `renderOutline(r, g, b, a, thickness)`.
    b.method("renderOutline", |c| {
        let s = symbol_arg(c, 0)?;
        let Some(l) = lie_of(&s) else { return Ok(0) };
        let Some(el) = s.view.borrow().upgrade() else { return Ok(0) };
        let color = Rgba(num_arg(c, 1) as f32, num_arg(c, 2) as f32, num_arg(c, 3) as f32, num_arg(c, 4) as f32);
        let thick = num_arg(c, 5) as f32;
        let (ax, ay) = (el.get_absolute_x() as f32, el.get_absolute_y() as f32);
        let p = l.corners().map(|p| ((ax + p.0) as i32, (ay + p.1) as i32));
        with_ui(|m| {
            for i in 0..4 {
                let (a, b) = (p[i], p[(i + 1) % 4]);
                m.sprite.renderline(None, a.0, a.1, b.0, b.1, color, thick.max(1.0));
            }
        });
        Ok(0)
    });
}

fn register_streets(thread: &mut Thread) {
    let b = expose_class(thread, STREETS_API, None);
    b.method("addStreetData", |c| {
        let file = str_arg(c, 1).and_then(|n| street_file(&n));
        let el = view(c)?;
        if let Some(f) = file {
            let map = el.ext::<UIWorldMap>().unwrap();
            let mut st = map.st_mut();
            if !st.streets.iter().any(|s| s.name == f.name) {
                st.streets.push(f);
            }
        }
        Ok(0)
    });
    b.method("clearStreetData", |c| {
        let el = view(c)?;
        el.ext::<UIWorldMap>().unwrap().st_mut().streets.clear();
        Ok(0)
    });
    // Picking a street with the mouse is the map editor's.
    b.method("canPickStreet", |c| Ok(c.push(false)));
    b.method("pickStreet", |c| Ok(c.push(Value::Nil)));
    b.method("setMouseOverStreet", |_c| Ok(0));
    b.method("getStreetDataByRelativeFileName", |c| Ok(c.push(Value::Nil)));
}

fn register_markers(thread: &mut Thread) {
    let b = expose_class(thread, MARKERS_API, None);
    // The game's own Lua only marks a place in a test of the editor.
    b.method("addGridSquareMarker", |c| Ok(c.push(Value::Nil)));
    b.method("removeMarker", |_c| Ok(0));
    b.method("clear", |_c| Ok(0));
}

pub(super) fn register(thread: &mut Thread) {
    register_symbols(thread);
    register_symbol(thread);
    register_streets(thread);
    register_markers(thread);
    let item = expose_class(thread, MAP_ITEM, Some("zombie.inventory.InventoryItem"));
    item.static_fn("getSingleton", |c| {
        let v = SINGLETON.with(|s| s.borrow_mut().get_or_insert_with(|| Value::Object(Rc::new(WorldMapItem))).clone());
        Ok(c.push(v))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mark_is_the_same_after_the_file() {
        let mut a = Mark::new(What::Text { text: "Casa\tde\n\\Ana".into(), translated: false, layer: "text-note".into() }, 10.5, -3.25);
        a.rotation = 33.0;
        a.color = [0.1, 0.2, 0.3, 1.0];
        a.match_perspective = true;
        a.zooms = (12.5, 20.0);
        let mut b = Mark::new(What::Stamp("Skull".into()), 1.0, 2.0);
        b.apply_zoom = false;
        for (map, m) in [(WORLD, a), (77, b)] {
            let line = write_line(map, &m);
            assert_eq!(line.matches('\n').count(), 1);
            assert_eq!(read_line(line.trim_end_matches('\n')), Some((map, m)));
        }
        assert_eq!(read_line("5\tstamp\tX\t1\t2"), None);
        assert_eq!(read_line(""), None);
    }

    #[test]
    fn the_mouse_finds_a_turned_mark() {
        let (s, c) = 90f32.to_radians().sin_cos();
        let l = Lie { at: (100.0, 100.0), size: (40.0, 10.0), anchor: (0.0, 0.0), right: (c, s), down: (-s, c), scale: 1.0 };
        // Turned a quarter: it goes down from its anchor.
        assert!(l.holds(95.0, 130.0) && !l.holds(130.0, 105.0));
        let b = bounds(&l);
        assert!((b[0] - 90.0).abs() < 0.01 && (b[2] - 10.0).abs() < 0.01 && (b[3] - 40.0).abs() < 0.01);
    }
}
