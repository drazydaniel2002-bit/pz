//! The Java HUD widgets `UIManager.init()` builds in game
//! (`SpeedControls`, ...) and the `UIManager` statics that hold them, on
//! the pz-ui extension slot.
//!
//! Inputs from other workstreams come through the traits in [`host`].
//! [`init_ui`] is `UIManager.init()` (call it instead of
//! `pz_ui::UIManager::init` once Lua is up).

pub mod alarm_clocks;
pub mod characters;
pub mod clock;
pub mod debug_console;
pub mod health;
pub mod host;
pub mod iso_utils;
pub mod moodles;
pub mod new_window;
pub mod picking;
pub mod progress_bar;
pub mod radial_menu;
pub mod radial_progress_bar;
pub mod screen_iso;
pub mod scroll_bar;
pub mod speed_controls;
pub mod text_draw;
pub mod tooltip;
pub mod vehicle_gauge;
pub mod iso_markers;
pub mod world_markers;

use crate::bind_ui::{element_of, UIELEMENT, UIMANAGER};
use crate::expose::{expose_class, int_arg, num_arg};
use clock::{Clock, CLOCK};
use host::with_host;
use moodles::{MoodlesUI, MOODLES_UI, MOODLE_TYPES};
use progress_bar::{ActionProgressBar, ACTION_PROGRESS_BAR};
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};
use pz_ui::{with_ui, UIElement, UIManager};
use speed_controls::{SpeedControls, SPEED_CONTROLS};
use std::rc::Rc;

fn el_value(e: Option<Rc<UIElement>>) -> Value {
    e.map(|e| Value::Object(e as Rc<dyn LuaObject>))
        .unwrap_or_default()
}

/// `UIManager.init()`.
pub fn init_ui(t: &mut Thread) {
    UIManager::init();
    let (debug, game_mode) = {
        let core = crate::bind_core::shared_core();
        let c = core.borrow();
        (c.debug, c.is_last_stand())
    };
    let sc = SpeedControls::create(debug);
    with_ui(|m| m.speed_controls = Some(sc.clone()));
    // setPicked(null), setLastPicked(null), rightDownObject = null:
    // TODO(world): picking is not ported.
    if !with_host(|h| h.players.has_player_instance()) {
        return;
    }
    if !game_mode && !with_host(|h| h.network.is_client()) {
        with_ui(|m| m.ui.push(sc.clone()));
    }
    if with_host(|h| h.network.is_server()) {
        return;
    }
    let tip = tooltip::create_tooltip();
    with_ui(|m| {
        m.tool_tip = Some(tip.clone());
        m.update_tooltip_hook = Some(Rc::new(tooltip::update_tooltip));
    });
    let (clock_size, offscreen_w) = {
        let core = crate::bind_core::shared_core();
        let c = core.borrow();
        (c.get_option_clock_size(), c.get_offscreen_width(0))
    };
    let clock = Clock::create(offscreen_w - if clock_size == 2 { 166 } else { 91 }, 10);
    with_ui(|m| m.clock = Some(clock.clone()));
    if !game_mode {
        with_ui(|m| m.ui.push(clock.clone()));
    }
    with_ui(|m| m.ui.push(tip.clone()));
    let screen_h = crate::bind_core::shared_core().borrow().get_screen_height();
    let console = debug_console::UIDebugConsole::create(t, 20, screen_h - 265);
    with_ui(|m| m.debug_console = Some(console.clone()));
    console.set_y(screen_h as f64 - console.get_height() - 20.0);
    console.set_visible(debug && with_host(|h| h.debug.ui_debug_console_start_visible()));
    for i in 0..4 {
        let ui = MoodlesUI::create();
        with_ui(|m| m.moodle_ui[i] = Some(ui.clone()));
        ui.set_visible(true);
        with_ui(|m| m.ui.push(ui.clone()));
    }
    with_ui(|m| m.ui.push(console.clone()));
    with_ui(|m| m.resize_hook = Some(Rc::new(resize_hud)));
    UIManager::resize();
    for i in 0..4 {
        let bar = ActionProgressBar::create(0, 0);
        bar.set_render_this_player_only(i as i32);
        with_ui(|m| {
            m.progress_bar[i] = Some(bar.clone());
            m.ui.push(bar.clone());
        });
        bar.ext::<ActionProgressBar>().unwrap().set_value(1.0);
        bar.set_visible(false);
    }
    with_ui(|m| {
        m.player_inventory_ui = None;
        m.player_loot_ui = None;
    });
    UIManager::trigger(t, "OnCreateUI", &[]);
}

/// `UIManager.resize()`'s HUD layout (after the UI FBO): the moodles
/// down the right edge, the clock top right (bottom centre in split
/// screen), the speed controls under it.
pub fn resize_hud() {
    let Some(clock) = with_ui(|m| m.clock.clone()) else {
        return;
    };
    let (sw, sh, clock_size) = {
        let core = crate::bind_core::shared_core();
        let c = core.borrow();
        (
            c.get_screen_width(),
            c.get_screen_height(),
            c.get_option_clock_size(),
        )
    };
    with_ui(|m| {
        m.last_off_x = sw as f32;
        m.last_off_y = sh as f32;
    });
    let (num_players, all_dead) =
        with_host(|h| (h.players.num_players(), h.players.all_players_dead()));
    let visible_all = with_ui(|m| m.visible_all_ui);
    for i in 0..4 {
        let Some(mu) = with_ui(|m| m.moodle_ui[i].clone()) else {
            continue;
        };
        let mut w = sw;
        let y = if clock.is_visible() { 64 } else { 24 };
        if (i == 0 && num_players > 1) || i == 2 {
            w /= 2;
        }
        mu.set_x((w as f32 - (10.0 + mu.get_width() as f32)) as f64);
        if (i == 0 || i == 1) && num_players > 1 {
            mu.set_y(y as f64);
        }
        if i == 2 || i == 3 {
            mu.set_y((sh / 2 + y) as f64);
        }
        let exists = with_host(|h| h.players.player_exists(i));
        mu.set_visible(visible_all && exists);
    }
    clock.ext::<Clock>().unwrap().resize(&clock);
    if num_players == 1 {
        clock.set_x((sw - if clock_size == 2 { 166 } else { 91 }) as f64);
    } else {
        clock.set_x((sw as f32 / 2.0 - if clock_size == 2 { 83.0 } else { 45.5 }) as f64);
        clock.set_y((sh - 70) as f64);
    }
    let Some(sc) = with_ui(|m| m.speed_controls.clone()) else {
        return;
    };
    let w = sc.get_width() as f32;
    if num_players == 1 {
        sc.set_x((sw as f32 - w - 10.0) as f64);
    } else {
        sc.set_x(((sw / 2) as f32 - w - 10.0) as f64);
    }
    if num_players == 1 && !clock.is_visible() {
        sc.set_y(clock.get_y());
    } else {
        sc.set_y(clock.get_y() + clock.get_height() + 10.0);
    }
    sc.set_visible(visible_all && !all_dead);
}

/// `UIManager.getMoodleUI(n).setCharacter(player)` (the engine calls this
/// when a player is added or removed; `player` is its index).
pub fn set_moodles_character(n: usize, player: Option<usize>) {
    if let Some(m) = with_ui(|m| m.moodle_ui.get(n).cloned().flatten()) {
        m.ext::<MoodlesUI>().unwrap().set_character(player);
    }
}

/// `UIManager.getProgressBar(n)`.
pub fn progress_bar(n: usize) -> Option<Rc<UIElement>> {
    with_ui(|m| m.progress_bar.get(n).cloned().flatten())
}

/// `UIManager.trySetProgressBarValue(n, value)`.
pub fn try_set_progress_bar_value(n: usize, v: f32) -> bool {
    match progress_bar(n) {
        Some(b) => {
            b.ext::<ActionProgressBar>().unwrap().set_value(v);
            true
        }
        None => false,
    }
}

/// `IngameState`'s per-player `UIManager.getProgressBar(n).update(n)`.
pub fn update_progress_bar(n: usize) {
    if let Some(b) = progress_bar(n) {
        b.ext::<ActionProgressBar>().unwrap().update_bar(&b, n);
    }
}

/// `IngameState`'s per-player progress bar render (the UI pass skips
/// game-world elements).
pub fn render_progress_bar(t: &mut Thread, n: usize) {
    if let Some(b) = progress_bar(n) {
        if b.is_visible() {
            b.render(t);
        }
    }
}

fn speed_controls(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
    let e = element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected SpeedControls"))?;
    if e.ext::<SpeedControls>().is_none() {
        return Err(LuaError::runtime(format!(
            "Expected SpeedControls but got {}",
            e.class_name()
        )));
    }
    Ok(e)
}

/// Register the HUD classes and the `UIManager` getters (after
/// `bind_ui::register`).
pub fn register(thread: &mut Thread) {
    tooltip::register(thread);
    screen_iso::register(thread);
    let m = expose_class(thread, UIMANAGER, None);
    m.static_fn("init", |c| {
        init_ui(c.thread);
        Ok(0)
    });
    m.static_fn("getSpeedControls", |c| {
        Ok(c.push(el_value(with_ui(|m| m.speed_controls.clone()))))
    });
    // `setGameSpeed(newSpeed)`: `UIManager.getSpeedControls()
    // .SetCurrentGameSpeed(newSpeed)`, nothing without speed controls.
    crate::expose::global(thread, "setGameSpeed", |c| {
        set_game_speed(int_arg(c, 0));
        Ok(0)
    });
    // `getGameSpeed()`: `UIManager.getSpeedControls()
    // .getCurrentGameSpeed()`, 0 without speed controls.
    crate::expose::global(thread, "getGameSpeed", |c| {
        let speed = with_ui(|m| m.speed_controls.clone())
            .and_then(|e| e.ext::<SpeedControls>().map(|sc| sc.get_current_game_speed()))
            .unwrap_or(0);
        Ok(c.push(Value::Num(speed as f64)))
    });
    // `isGamePaused()`: `GameTime.isGamePaused()`; outside multiplayer,
    // speed controls that are at speed 0.
    crate::expose::global(thread, "isGamePaused", |c| {
        let paused = with_ui(|m| m.speed_controls.clone())
            .and_then(|e| e.ext::<SpeedControls>().map(|sc| sc.get_current_game_speed() == 0))
            .unwrap_or(false);
        Ok(c.push(Value::Bool(paused)))
    });
    m.static_fn("setSpeedControls", |c| {
        let e = element_of(&c.arg(0));
        with_ui(|m| m.speed_controls = e);
        Ok(0)
    });
    m.static_fn("getClock", |c| {
        Ok(c.push(el_value(with_ui(|m| m.clock.clone()))))
    });
    m.static_fn("getToolTip", |c| {
        Ok(c.push(el_value(with_ui(|m| m.tool_tip.clone()))))
    });
    m.static_fn("getDebugConsole", |c| {
        Ok(c.push(el_value(with_ui(|m| m.debug_console.clone()))))
    });
    m.static_fn("getMoodleUI", |c| {
        let i = num_arg(c, 0) as i32;
        let v = with_ui(|m| {
            usize::try_from(i)
                .ok()
                .and_then(|i| m.moodle_ui.get(i).cloned())
        });
        match v {
            Some(e) => Ok(c.push(el_value(e))),
            None => Err(index_error(i)),
        }
    });
    m.static_fn("getProgressBar", |c| {
        let i = int_arg(c, 0);
        let v = with_ui(|m| {
            usize::try_from(i)
                .ok()
                .and_then(|i| m.progress_bar.get(i).cloned())
        });
        match v {
            Some(e) => Ok(c.push(el_value(e))),
            None => Err(index_error(i)),
        }
    });

    m.static_fn("trySetProgressBarValue", |c| {
        let i = int_arg(c, 0);
        let v = num_arg(c, 1) as f32;
        let r = usize::try_from(i)
            .ok()
            .filter(|&i| i < 4)
            .map(|i| try_set_progress_bar_value(i, v));
        match r {
            Some(r) => Ok(c.push(r)),
            None => Err(index_error(i)),
        }
    });

    let k = expose_class(thread, CLOCK, Some(UIELEMENT));
    fn clock_arg(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
        let e = element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected Clock"))?;
        if e.ext::<Clock>().is_none() {
            return Err(LuaError::runtime(format!(
                "Expected Clock but got {}",
                e.class_name()
            )));
        }
        Ok(e)
    }
    k.method("isDateVisible", |c| {
        let e = clock_arg(c)?;
        let v = e.ext::<Clock>().unwrap().is_date_visible(&e);
        Ok(c.push(v))
    });
    k.method("resize", |c| {
        let e = clock_arg(c)?;
        e.ext::<Clock>().unwrap().resize(&e);
        Ok(0)
    });

    register_health(thread);
    debug_console::register(thread);
    register_radial(thread);
    register_radial_menu(thread);
    text_draw::register(thread);
    iso_markers::register(thread);
    world_markers::register(thread);
    iso_utils::register(thread);
    register_vehicle_gauge(thread);
    let mu = expose_class(thread, MOODLES_UI, Some(UIELEMENT));
    mu.static_fn("getInstance", |c| Ok(c.push(el_value(moodles::instance()))));
    // `wiggle(player, moodleType)`: that player's moodles.
    mu.static_fn("wiggle", |c| {
        let index = crate::bind_character_sim::chr_from_value(&c.arg(0))
            .and_then(|p| (0..4).find(|&n| crate::bind_players::player(n).is_some_and(|q| Rc::ptr_eq(&p, &q))));
        if let (Some(index), Some(key)) = (index, crate::bind_registry::key_arg(c, 1)?) {
            if let Some((name, _)) = MOODLE_TYPES.iter().find(|(n, _)| n.eq_ignore_ascii_case(key.path())) {
                wiggle_moodle(index, name);
            }
        }
        Ok(0)
    });
    mu.method("wiggle", |c| {
        let e = element_of(&c.arg(0))
            .filter(|e| e.ext::<MoodlesUI>().is_some())
            .ok_or_else(|| LuaError::runtime("Expected MoodlesUI"))?;
        let key = crate::bind_registry::key_arg(c, 1)?.ok_or_else(|| LuaError::Runtime {
            message: "moodleType is null".into(),
            class: "java.lang.NullPointerException",
        })?;
        let name = MOODLE_TYPES
            .iter()
            .map(|(n, _)| *n)
            .find(|n| n.eq_ignore_ascii_case(key.path()));
        match name {
            Some(n) => e.ext::<MoodlesUI>().unwrap().wiggle(n),
            // `moodleUiState.get(type)` is null for an unknown type.
            None => {
                return Err(LuaError::Runtime {
                    message: "moodle UI data is null".into(),
                    class: "java.lang.NullPointerException",
                })
            }
        }
        Ok(0)
    });

    let p = expose_class(thread, ACTION_PROGRESS_BAR, Some(UIELEMENT));
    fn bar(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
        let e =
            element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected ActionProgressBar"))?;
        if e.ext::<ActionProgressBar>().is_none() {
            return Err(LuaError::runtime(format!(
                "Expected ActionProgressBar but got {}",
                e.class_name()
            )));
        }
        Ok(e)
    }
    p.method("setValue", |c| {
        let e = bar(c)?;
        e.ext::<ActionProgressBar>()
            .unwrap()
            .set_value(num_arg(c, 1) as f32);
        Ok(0)
    });
    p.method("getValue", |c| {
        let e = bar(c)?;
        let v = e.ext::<ActionProgressBar>().unwrap().get_value();
        Ok(c.push(v as f64))
    });
    // `update()` (UIElement) and `update(int nPlayer)`.
    p.method("update", |c| {
        let e = bar(c)?;
        if c.nargs() >= 2 {
            let n = int_arg(c, 1);
            let n = usize::try_from(n).map_err(|_| index_error(n))?;
            e.ext::<ActionProgressBar>().unwrap().update_bar(&e, n);
        } else {
            e.update(c.thread);
        }
        Ok(0)
    });

    let b = expose_class(thread, SPEED_CONTROLS, Some(UIELEMENT));
    b.field("PauseSpeed", 0.0)
        .field("PlaySpeed", 1.0)
        .field("FastForwardSpeed", 2.0)
        .field("FasterForwardSpeed", 3.0)
        .field("WaitSpeed", 4.0);
    b.method("getCurrentGameSpeed", |c| {
        let e = speed_controls(c)?;
        let v = e.ext::<SpeedControls>().unwrap().get_current_game_speed();
        Ok(c.push(v as f64))
    });
    b.method("SetCurrentGameSpeed", |c| {
        let e = speed_controls(c)?;
        let v = int_arg(c, 1);
        e.ext::<SpeedControls>()
            .unwrap()
            .set_current_game_speed(&e, v);
        Ok(0)
    });
    b.method("SetCorrectIconStates", |c| {
        let e = speed_controls(c)?;
        e.ext::<SpeedControls>()
            .unwrap()
            .set_correct_icon_states(&e);
        Ok(0)
    });
    b.method("Pause", |c| {
        let e = speed_controls(c)?;
        e.ext::<SpeedControls>().unwrap().pause(&e);
        Ok(0)
    });
    b.method("stepForward", |c| {
        let e = speed_controls(c)?;
        e.ext::<SpeedControls>().unwrap().step_forward(&e);
        Ok(0)
    });
    b.method("isPaused", |c| {
        let e = speed_controls(c)?;
        let v = e.ext::<SpeedControls>().unwrap().is_paused();
        Ok(c.push(v))
    });
}

fn register_vehicle_gauge(thread: &mut Thread) {
    use vehicle_gauge::{VehicleGauge, VEHICLE_GAUGE};
    let b = expose_class(thread, VEHICLE_GAUGE, Some(UIELEMENT));
    fn gauge(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
        let e = element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected VehicleGauge"))?;
        if e.ext::<VehicleGauge>().is_none() {
            return Err(LuaError::runtime("Expected VehicleGauge"));
        }
        Ok(e)
    }
    fn tex(v: Value) -> Option<pz_render::Texture> {
        match v {
            Value::Object(o) => o.as_any().downcast_ref::<pz_render::LuaTexture>().map(pz_render::LuaTexture::get),
            _ => None,
        }
    }
    b.ctor(|c| {
        // texture.getWidth() on null throws in the original.
        let t = tex(c.arg(0)).ok_or(LuaError::Runtime { message: String::new(), class: "java.lang.NullPointerException" })?;
        let e = VehicleGauge::create(t, int_arg(c, 1), int_arg(c, 2), num_arg(c, 3) as f32, num_arg(c, 4) as f32);
        Ok(c.push(Value::Object(e as Rc<dyn LuaObject>)))
    });
    b.method("setNeedleWidth", |c| {
        let e = gauge(c)?;
        e.ext::<VehicleGauge>().unwrap().set_needle_width(int_arg(c, 1));
        Ok(0)
    });
    b.method("setValue", |c| {
        let e = gauge(c)?;
        e.ext::<VehicleGauge>().unwrap().set_value(num_arg(c, 1) as f32);
        Ok(0)
    });
    b.method("setTexture", |c| {
        let e = gauge(c)?;
        e.ext::<VehicleGauge>().unwrap().set_texture(tex(c.arg(1)));
        Ok(0)
    });
}

fn register_radial_menu(thread: &mut Thread) {
    use radial_menu::{RadialMenu, RADIAL_MENU};
    let b = expose_class(thread, RADIAL_MENU, Some(UIELEMENT));
    fn menu(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
        let e = element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected RadialMenu"))?;
        if e.ext::<RadialMenu>().is_none() {
            return Err(LuaError::runtime("Expected RadialMenu"));
        }
        Ok(e)
    }
    fn tex(v: Value) -> Option<pz_render::Texture> {
        match v {
            Value::Object(o) => o.as_any().downcast_ref::<pz_render::LuaTexture>().map(pz_render::LuaTexture::get),
            _ => None,
        }
    }
    fn text(v: Value) -> Option<String> {
        match v {
            Value::Nil => None,
            v => Some(pz_kahlua::exec::java_value_of(&v)),
        }
    }
    b.ctor(|c| {
        let e = RadialMenu::create(int_arg(c, 0), int_arg(c, 1), int_arg(c, 2), int_arg(c, 3));
        Ok(c.push(Value::Object(e as Rc<dyn LuaObject>)))
    });
    b.method("clear", |c| {
        menu(c)?.ext::<RadialMenu>().unwrap().clear();
        Ok(0)
    });
    b.method("addSlice", |c| {
        let e = menu(c)?;
        e.ext::<RadialMenu>().unwrap().add_slice(text(c.arg(1)), tex(c.arg(2)));
        Ok(0)
    });
    b.method("setSliceText", |c| {
        let e = menu(c)?;
        e.ext::<RadialMenu>().unwrap().set_slice_text(int_arg(c, 1), text(c.arg(2)));
        Ok(0)
    });
    b.method("setSliceTexture", |c| {
        let e = menu(c)?;
        e.ext::<RadialMenu>().unwrap().set_slice_texture(int_arg(c, 1), tex(c.arg(2)));
        Ok(0)
    });
    b.method("getSliceIndexFromMouse", |c| {
        let e = menu(c)?;
        let r = e.ext::<RadialMenu>().unwrap().slice_index_from_mouse(&e, int_arg(c, 1), int_arg(c, 2));
        Ok(c.push(r as f64))
    });
    b.method("getSliceIndexFromJoypad", |c| {
        let e = menu(c)?;
        let r = e.ext::<RadialMenu>().unwrap().slice_index_from_joypad(int_arg(c, 1));
        Ok(c.push(r as f64))
    });
    b.method("setJoypad", |c| {
        let e = menu(c)?;
        e.ext::<RadialMenu>().unwrap().set_joypad(int_arg(c, 1));
        Ok(0)
    });
}

fn register_radial(thread: &mut Thread) {
    use radial_progress_bar::{RadialProgressBar, RADIAL_PROGRESS_BAR};
    let b = expose_class(thread, RADIAL_PROGRESS_BAR, Some(UIELEMENT));
    fn bar(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
        let e = element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected RadialProgressBar"))?;
        if e.ext::<RadialProgressBar>().is_none() {
            return Err(LuaError::runtime("Expected RadialProgressBar"));
        }
        Ok(e)
    }
    fn tex(v: Value) -> Option<pz_render::Texture> {
        match v {
            Value::Object(o) => o.as_any().downcast_ref::<pz_render::LuaTexture>().map(pz_render::LuaTexture::get),
            _ => None,
        }
    }
    b.ctor(|c| {
        let table = match c.arg(0) {
            Value::Table(t) => Some(t),
            _ => None,
        };
        let e = RadialProgressBar::create(table, tex(c.arg(1)));
        Ok(c.push(Value::Object(e as Rc<dyn LuaObject>)))
    });
    b.method("setValue", |c| {
        let e = bar(c)?;
        e.ext::<RadialProgressBar>().unwrap().set_value(num_arg(c, 1) as f32);
        Ok(0)
    });
    b.method("getValue", |c| {
        let e = bar(c)?;
        Ok(c.push(e.ext::<RadialProgressBar>().unwrap().get_value() as f64))
    });
    b.method("setTexture", |c| {
        let e = bar(c)?;
        e.ext::<RadialProgressBar>().unwrap().set_texture(tex(c.arg(1)));
        Ok(0)
    });
    b.method("getTexture", |c| {
        let e = bar(c)?;
        Ok(c.push(crate::bind_render::texture_value(e.ext::<RadialProgressBar>().unwrap().get_texture())))
    });
    b.method("setColor", |c| {
        let e = bar(c)?;
        e.ext::<RadialProgressBar>().unwrap().set_color_value(c.arg(1));
        Ok(0)
    });
}

fn register_health(thread: &mut Thread) {
    use health::{NewHealthPanel, NEW_HEALTH_PANEL};
    // NewWindow isn't exposed itself; its public methods are inherited.
    let b = expose_class(thread, NEW_HEALTH_PANEL, Some(UIELEMENT));
    fn panel(c: &NativeCall<'_>) -> LuaResult<Rc<UIElement>> {
        let e = element_of(&c.arg(0)).ok_or_else(|| LuaError::runtime("Expected NewHealthPanel"))?;
        if e.ext::<NewHealthPanel>().is_none() {
            return Err(LuaError::runtime(format!("Expected NewHealthPanel but got {}", e.class_name())));
        }
        Ok(e)
    }
    b.ctor(|c| {
        let chr = c.arg(2);
        if chr.is_nil() {
            return Err(LuaError::Runtime { message: "parentCharacter is null".into(), class: "java.lang.NullPointerException" });
        }
        let e = NewHealthPanel::create(int_arg(c, 0), int_arg(c, 1), chr);
        Ok(c.push(Value::Object(e as Rc<dyn LuaObject>)))
    });
    b.method("SetCharacter", |c| {
        let e = panel(c)?;
        e.ext::<NewHealthPanel>().unwrap().set_character(c.arg(1));
        Ok(0)
    });
    b.method("getDamageStatusString", |c| {
        let e = panel(c)?;
        let s = e.ext::<NewHealthPanel>().unwrap().damage_status_string();
        Ok(c.push(Value::str(&s)))
    });
    b.method("setMovable", |c| {
        let e = panel(c)?;
        e.ext::<NewHealthPanel>().unwrap().core.movable.set(crate::expose::bool_arg(c, 1));
        Ok(0)
    });
    b.method("Nest", |c| {
        let e = panel(c)?;
        let child = element_of(&c.arg(1)).ok_or_else(|| LuaError::runtime("Expected UIElement"))?;
        let (t, r, bt, l) = (int_arg(c, 2), int_arg(c, 3), int_arg(c, 4), int_arg(c, 5));
        e.ext::<NewHealthPanel>().unwrap().core.nest(&e, &child, c.thread, t, r, bt, l);
        Ok(0)
    });
}

fn index_error(i: i32) -> LuaError {
    LuaError::Runtime {
        message: format!("Index {i} out of bounds for length 4"),
        class: "java.lang.ArrayIndexOutOfBoundsException",
    }
}


/// `UIManager.getSpeedControls().SetCurrentGameSpeed(speed)`, nothing
/// without speed controls.
pub fn set_game_speed(speed: i32) {
    if let Some(e) = with_ui(|m| m.speed_controls.clone()) {
        if let Some(sc) = e.ext::<SpeedControls>() {
            sc.set_current_game_speed(&e, speed);
        }
    }
}

/// `MoodlesUI.getInstance().wiggle(type)` for local player `player_index`,
/// nothing when that player has no `MoodlesUI`.
pub fn wiggle_moodle(player_index: usize, moodle: &str) {
    if let Some(e) = with_ui(|m| m.moodle_ui.get(player_index).cloned().flatten()) {
        if let Some(ui) = e.ext::<MoodlesUI>() {
            ui.wiggle(moodle);
        }
    }
}
#[cfg(test)]
pub(crate) mod test_util {
    use pz_kahlua::{TableRef, Thread, Value};
    use pz_render::{Texture, TextureManager};
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;

    /// Textures by name with fixed sizes (`name -> (w, h)`), others 24x24.
    pub fn install_textures(sizes: &[(&str, i32, i32)]) {
        let v: Vec<(String, i32, i32, f32, f32)> = sizes
            .iter()
            .map(|(n, w, h)| (n.to_string(), *w, *h, 0.0, 0.0))
            .collect();
        install_textures_ex(&v);
    }

    /// As [`install_textures`] with draw offsets (`offsetX`, `offsetY`).
    pub fn install_textures_ex(sizes: &[(String, i32, i32, f32, f32)]) {
        let v: Vec<_> = sizes
            .iter()
            .map(|(n, w, h, x, y)| (n.clone(), *w, *h, *x, *y, [0.0, 0.0, 1.0, 1.0]))
            .collect();
        install_textures_uv(&v);
    }

    /// A texture: name, size, draw offsets, atlas rectangle.
    pub type TexSpec = (String, i32, i32, f32, f32, [f32; 4]);

    /// As [`install_textures_ex`] with the texture's atlas rectangle
    /// (`xStart`, `yStart`, `xEnd`, `yEnd`).
    pub fn install_textures_uv(sizes: &[TexSpec]) {
        install_textures_impl(sizes, true);
    }

    /// As [`install_textures_ex`], but any other name is missing (`null`).
    pub fn install_textures_only(sizes: &[(String, i32, i32, f32, f32)]) {
        let v: Vec<_> = sizes
            .iter()
            .map(|(n, w, h, x, y)| (n.clone(), *w, *h, *x, *y, [0.0, 0.0, 1.0, 1.0]))
            .collect();
        install_textures_impl(&v, false);
    }

    fn install_textures_impl(sizes: &[TexSpec], others: bool) {
        type Spec = (i32, i32, f32, f32, [f32; 4]);
        let sizes: HashMap<String, Spec> = sizes
            .iter()
            .map(|(n, w, h, x, y, uv)| (n.clone(), (*w, *h, *x, *y, *uv)))
            .collect();
        let tm = Rc::new(RefCell::new(TextureManager::new()));
        let cache: RefCell<HashMap<String, Texture>> = RefCell::default();
        pz_render::install_shared_texture_loader(move |name| {
            if let Some(t) = cache.borrow().get(name) {
                return Some(t.clone());
            }
            if !others && !sizes.contains_key(name) {
                return None;
            }
            let (w, h, ox, oy, uv) = sizes
                .get(name)
                .copied()
                .unwrap_or((24, 24, 0.0, 0.0, [0.0, 0.0, 1.0, 1.0]));
            let px = vec![
                255;
                ((w.max(1) as u32).next_power_of_two() * (h.max(1) as u32).next_power_of_two() * 4)
                    as usize
            ];
            let mut t = tm
                .borrow_mut()
                .texture_from_pixels(name, w.max(1), h.max(1), px, 0);
            t.width = w as u32;
            t.height = h as u32;
            t.offset_x = ox;
            t.offset_y = oy;
            // The oracles' textures cover their whole image unless given.
            (t.x_start, t.y_start, t.x_end, t.y_end) = (uv[0], uv[1], uv[2], uv[3]);
            cache.borrow_mut().insert(name.to_string(), t.clone());
            Some(t)
        });
    }

    /// `tex`/`fake` lines of an oracle file.
    pub fn oracle_textures_ex(text: &str) -> Vec<(String, i32, i32, f32, f32)> {
        let mut v: Vec<(String, i32, i32, f32, f32)> = oracle_textures(text)
            .into_iter()
            .map(|(n, w, h)| (n, w, h, 0.0, 0.0))
            .collect();
        for l in text.lines().filter_map(|l| l.strip_prefix("fake ")) {
            let p: Vec<&str> = l.split(' ').collect();
            v.push((
                p[0].to_string(),
                p[1].parse().unwrap(),
                p[2].parse().unwrap(),
                p[3].parse().unwrap(),
                p[4].parse().unwrap(),
            ));
        }
        v
    }

    /// The draw list with UVs as the oracle's `drawuv` lines.
    pub fn drawuv_lines() -> Vec<String> {
        pz_ui::with_ui(|m| {
            m.sprite
                .cmds
                .iter()
                .filter_map(|c| match c {
                    pz_ui::UiDrawCmd::Quad {
                        texture,
                        x,
                        y,
                        w,
                        h,
                        color,
                        uv: Some(uv),
                    } => Some(format!(
                        "drawuv {} {} {} {} {} {} {} {} {} {} {} {} {}",
                        texture
                            .as_ref()
                            .map_or("-".to_string(), |t| t.name.to_string()),
                        jf(*x),
                        jf(*y),
                        jf(*w),
                        jf(*h),
                        jf(color.0),
                        jf(color.1),
                        jf(color.2),
                        jf(color.3),
                        jf(uv[0]),
                        jf(uv[1]),
                        jf(uv[2]),
                        jf(uv[3])
                    )),
                    _ => None,
                })
                .collect()
        })
    }

    /// Line-by-line comparison where numeric tokens may differ by `tol`
    /// (the original truncates texture coordinates to 1/1000).
    #[allow(dead_code)]
    pub fn assert_lines_close(got: &[String], want: &[String], tol: f32) {
        assert_eq!(
            got.len(),
            want.len(),
            "line count\n got {got:#?}\nwant {want:#?}"
        );
        for (g, w) in got.iter().zip(want) {
            let (gt, wt): (Vec<&str>, Vec<&str>) = (g.split(' ').collect(), w.split(' ').collect());
            let same = gt.len() == wt.len()
                && gt.iter().zip(&wt).all(|(a, b)| a == b || matches!((a.parse::<f32>(), b.parse::<f32>()), (Ok(x), Ok(y)) if (x - y).abs() <= tol));
            assert!(same, "\n got {g}\nwant {w}");
        }
    }

    pub fn thread() -> Thread {
        use pz_classfile::{StaticInit, Value as ClassValue};
        let initializers = [("SANDBOX", "Sandbox"), ("TUTORIAL", "Tutorial")].into_iter().map(|(field, id)| StaticInit {
            class: "zombie/core/GameMode".into(), field: field.into(),
            value: ClassValue::Call { class: "zombie/core/GameMode".into(), name: "registerBase".into(), descriptor: String::new(), args: vec![ClassValue::Str(id.into())] },
        }).collect::<Vec<_>>();
        let modes = Rc::new(pz_scripts::native_game_modes::NativeGameModeStatics::from_class_initializers(&initializers).unwrap());
        let mut core = pz_core::core::Core::default();
        core.install_game_mode_statics(modes.clone()).unwrap();
        crate::bind_core::install_core(Rc::new(RefCell::new(core)));
        pz_ui::UIManager::reset();
        pz_ui::with_ui(|m| m.time_override_ms = Some(1_000_000));
        let mut t = Thread::new(TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_ui::register(&mut t);
        super::register(&mut t);
        t
    }

    pub fn run(t: &mut Thread, src: &str) {
        let p = pz_kahlua::compiler::compile(src, Some("test"), Some("test"), None).unwrap();
        let f = Value::Closure(pz_kahlua::vm::LuaClosure::new(
            Rc::new(p),
            t.globals().clone(),
        ));
        if let Err((e, tr)) = t.pcall(&f, &[]) {
            panic!("lua error: {e:?}\n{tr}");
        }
    }

    pub fn eval(t: &mut Thread, expr: &str) -> Value {
        run(t, &format!("__r = {expr}"));
        t.globals().get_str("__r")
    }

    /// Java's `Float.toString` for the values the oracles print.
    pub fn jf(v: f32) -> String {
        if v.fract() == 0.0 && v.abs() < 1e7 {
            format!("{v:.1}")
        } else {
            format!("{v}")
        }
    }

    /// The oracle output `name` under `PZ_HUD_ORACLE_DIR`, if set.
    pub fn oracle(name: &str) -> Option<String> {
        let dir = std::env::var("PZ_HUD_ORACLE_DIR").ok()?;
        Some(std::fs::read_to_string(std::path::Path::new(&dir).join(name)).expect("oracle file"))
    }

    /// `tex <name> <w> <h>` lines of an oracle file as texture sizes.
    pub fn oracle_textures(text: &str) -> Vec<(String, i32, i32)> {
        text.lines()
            .filter_map(|l| l.strip_prefix("tex "))
            .map(|l| {
                let p: Vec<&str> = l.rsplitn(3, ' ').collect();
                (
                    p[2].to_string(),
                    p[1].parse().unwrap(),
                    p[0].parse().unwrap(),
                )
            })
            .collect()
    }

    /// The draw list as the oracle's `draw` lines (integer rectangles;
    /// the oracle's float `drawf` lines are normalised the same way by
    /// [`normalise_oracle`]).
    pub fn draw_lines() -> Vec<String> {
        pz_ui::with_ui(|m| {
            m.sprite
                .cmds
                .iter()
                .filter_map(|c| match c {
                    pz_ui::UiDrawCmd::Quad {
                        texture,
                        x,
                        y,
                        w,
                        h,
                        color,
                        ..
                    } => Some(format!(
                        "draw {} {} {} {} {} {} {} {} {}",
                        texture
                            .as_ref()
                            .map_or("-".to_string(), |t| t.name.to_string()),
                        *x as i32,
                        *y as i32,
                        *w as i32,
                        *h as i32,
                        jf(color.0),
                        jf(color.1),
                        jf(color.2),
                        jf(color.3)
                    )),
                    _ => None,
                })
                .collect()
        })
    }

    /// Oracle lines with `drawf` turned into `draw` with integer rectangles.
    pub fn normalise_oracle(line: &str) -> String {
        match line.strip_prefix("drawf ") {
            Some(r) => {
                let p: Vec<&str> = r.split(' ').collect();
                let i = |s: &str| s.parse::<f32>().unwrap() as i32;
                format!(
                    "draw {} {} {} {} {} {}",
                    p[0],
                    i(p[1]),
                    i(p[2]),
                    i(p[3]),
                    i(p[4]),
                    p[5..].join(" ")
                )
            }
            None => line.to_string(),
        }
    }

    /// The UI draw list as (texture name or "", x, y, w, h, alpha).
    pub fn quads() -> Vec<(String, f32, f32, f32, f32, f32)> {
        pz_ui::with_ui(|m| {
            m.sprite
                .cmds
                .iter()
                .filter_map(|c| match c {
                    pz_ui::UiDrawCmd::Quad {
                        texture,
                        x,
                        y,
                        w,
                        h,
                        color,
                        ..
                    } => Some((
                        texture
                            .as_ref()
                            .map_or(String::new(), |t| t.name.to_string()),
                        *x,
                        *y,
                        *w,
                        *h,
                        color.3,
                    )),
                    _ => None,
                })
                .collect()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::host::{install, HudHost, HudPlayers};
    use super::test_util::*;
    use super::*;

    struct OnePlayer;
    impl HudPlayers for OnePlayer {
        fn has_player_instance(&self) -> bool {
            true
        }
        fn player_exists(&self, i: usize) -> bool {
            i == 0
        }
    }

    fn sc() -> Rc<UIElement> {
        with_ui(|m| m.speed_controls.clone()).unwrap()
    }

    #[test]
    fn layout_and_menu_init() {
        install_textures(&[]);
        install(HudHost::default());
        let mut t = thread();
        init_ui(&mut t);
        // Built in the main menu too, but only added with a player.
        let e = sc();
        assert!(with_ui(|m| m.ui.is_empty()));
        // 24 px icons + 6: buttons at 1, 33, 65, 97, 129 (step off in release).
        let xs: Vec<f64> = e.get_controls().iter().map(|b| b.get_x()).collect();
        assert_eq!(xs, [33.0, 65.0, 97.0, 129.0, 161.0]);
        assert_eq!((e.get_width(), e.get_height()), (191.0, 30.0));
        assert_eq!(
            eval(&mut t, "UIManager.getSpeedControls():getCurrentGameSpeed()").as_num(),
            Some(1.0)
        );
        assert_eq!(eval(&mut t, "SpeedControls.WaitSpeed").as_num(), Some(4.0));
    }

    #[test]
    fn get_game_speed_reads_the_speed_controls() {
        install_textures(&[]);
        install(HudHost::default());
        let mut t = thread();
        // No speed controls yet: 0 (xpUpdate.displayCharacterInfo then
        // ignores H, L and B).
        with_ui(|m| m.speed_controls = None);
        assert_eq!(eval(&mut t, "getGameSpeed()").as_num(), Some(0.0));
        init_ui(&mut t);
        assert_eq!(eval(&mut t, "getGameSpeed()").as_num(), Some(1.0));
        run(&mut t, "setGameSpeed(3)");
        assert_eq!(eval(&mut t, "getGameSpeed()").as_num(), Some(3.0));
    }

    struct ZoomCam;
    impl host::HudCamera for ZoomCam {
        fn zoom(&self, _p: usize) -> f32 {
            2.0
        }
        fn camera_offset(&self, _p: usize) -> (f32, f32) {
            (1000.0, 500.0)
        }
        fn fix_jiggly_square(&self, _p: usize) -> (f32, f32) {
            (0.25, 0.0)
        }
    }

    #[test]
    fn screen_to_iso_and_back() {
        install_textures(&[]);
        install(HudHost {
            camera: Box::new(ZoomCam),
            ..HudHost::default()
        });
        let mut t = thread();
        // Tile scale 2, zoom 2: pixel (100, 50) is (200, 100) + offsets
        // (1000, 500) = (1200, 600); x = (1200 + 1200) / 128 = 18.75,
        // y = (1200 - 1200) / -128 = 0, plus 3 per floor.
        assert_eq!(eval(&mut t, "screenToIsoX(0, 100, 50, 0)").as_num(), Some(18.75));
        assert_eq!(eval(&mut t, "screenToIsoY(0, 100, 50, 1)").as_num(), Some(3.0));
        // isoToScreen adds fixJigglyModelsSquareX: (18.5 + 0.25, 0).
        assert_eq!(eval(&mut t, "isoToScreenX(0, 18.5, 0, 0)").as_num(), Some(100.0));
        assert_eq!(eval(&mut t, "isoToScreenY(0, 18.5, 0, 0)").as_num(), Some(50.0));
    }

    #[test]
    fn is_game_paused_is_speed_zero() {
        install_textures(&[]);
        install(HudHost::default());
        let mut t = thread();
        // No speed controls: not paused.
        with_ui(|m| m.speed_controls = None);
        assert!(matches!(eval(&mut t, "isGamePaused()"), Value::Bool(false)));
        init_ui(&mut t);
        assert!(matches!(eval(&mut t, "isGamePaused()"), Value::Bool(false)));
        run(&mut t, "setGameSpeed(0)");
        assert!(matches!(eval(&mut t, "isGamePaused()"), Value::Bool(true)));
    }

    #[test]
    fn speed_state_machine() {
        install_textures(&[]);
        install(HudHost {
            players: Box::new(OnePlayer),
            ..HudHost::default()
        });
        let mut t = thread();
        run(&mut t, "fired = 0; Events = nil");
        init_ui(&mut t);
        let e0 = sc();
        assert!(with_ui(|m| m.ui.iter().any(|u| Rc::ptr_eq(u, &e0))));
        let gt = crate::bind_climate::shared_game_time();
        let mult = || gt.borrow().multiplier;
        let clicked = || sc().get_clicked_value().map(|s| s.to_string());
        run(
            &mut t,
            "UIManager.getSpeedControls():ButtonClicked('Fast Forward x 2')",
        );
        assert_eq!(
            (
                eval(&mut t, "UIManager.getSpeedControls():getCurrentGameSpeed()").as_num(),
                mult()
            ),
            (Some(3.0), 20.0)
        );
        // The multiplier is set after SetCorrectIconStates ran; the icon
        // follows at the next update.
        assert_eq!(clicked(), None);
        sc().update(&mut t);
        assert_eq!(clicked().as_deref(), Some("Fast Forward x 2"));
        // Pause remembers speed 3 and the full multiplier; resume restores it.
        run(
            &mut t,
            "UIManager.getSpeedControls():ButtonClicked('Pause')",
        );
        assert!(eval(&mut t, "UIManager.getSpeedControls():isPaused()").truthy());
        assert_eq!((mult(), clicked().as_deref()), (1.0, Some("Pause")));
        run(
            &mut t,
            "UIManager.getSpeedControls():ButtonClicked('Pause')",
        );
        assert_eq!(
            eval(&mut t, "UIManager.getSpeedControls():getCurrentGameSpeed()").as_num(),
            Some(3.0)
        );
        // multiBeforePause is getMultiplier() read after both
        // setMultiplier(1) calls: 1 * 0.8, as in the original.
        assert_eq!(mult(), 0.8);
        run(
            &mut t,
            "UIManager.getSpeedControls():SetCurrentGameSpeed(1)",
        );
        assert_eq!((mult(), clicked().as_deref()), (1.0, Some("Play")));
        run(&mut t, "UIManager.getSpeedControls():ButtonClicked('Wait')");
        sc().update(&mut t);
        assert_eq!((mult(), clicked().as_deref()), (40.0, Some("Wait")));
        // Step forward: pause, then run one update and pause again.
        let e = sc();
        e.ext::<SpeedControls>().unwrap().step_forward(&e);
        e.ext::<SpeedControls>().unwrap().step_forward(&e);
        assert_eq!(
            e.ext::<SpeedControls>().unwrap().get_current_game_speed(),
            1
        );
        e.update(&mut t);
        assert_eq!(
            e.ext::<SpeedControls>().unwrap().get_current_game_speed(),
            1
        );
        e.update(&mut t);
        assert!(e.ext::<SpeedControls>().unwrap().is_paused());
    }

    #[test]
    fn render_draws_backgrounds_and_lit_icon() {
        install_textures(&[]);
        install(HudHost {
            players: Box::new(OnePlayer),
            ..HudHost::default()
        });
        let mut t = thread();
        init_ui(&mut t);
        let e = sc();
        e.set_x(1000.0);
        e.set_y(80.0);
        // The icon state is set after the children draw, so the first
        // frame after a change shows it from the next render on.
        e.update(&mut t);
        with_ui(|m| m.sprite.clear());
        e.render(&mut t);
        let q = quads();
        // Per button: black 0.75 background, then the icon at +3, +3.
        assert_eq!(q.len(), 10);
        assert_eq!(q[0], (String::new(), 1033.0, 80.0, 30.0, 30.0, 0.75));
        assert_eq!(
            q[1],
            (
                "media/ui/speedControls/Pause_Off.png".into(),
                1036.0,
                83.0,
                24.0,
                24.0,
                0.85
            )
        );
        // Play is the current speed: its highlight at full alpha.
        assert_eq!(
            q[3],
            (
                "media/ui/speedControls/Play_On.png".into(),
                1068.0,
                83.0,
                24.0,
                24.0,
                1.0
            )
        );
    }

    /// Parity with the original `SpeedControls` (oracle `speed.txt`):
    /// layout, the speed/multiplier/icon state after each click and its
    /// update, and the draw list of each state.
    #[test]
    fn matches_speed_controls_oracle() {
        let Some(text) = oracle("speed.txt") else {
            eprintln!("PZ_HUD_ORACLE_DIR not set; skipping");
            return;
        };
        let texs = oracle_textures(&text);
        let refs: Vec<(&str, i32, i32)> =
            texs.iter().map(|(n, w, h)| (n.as_str(), *w, *h)).collect();
        install_textures(&refs);
        install(HudHost::default());
        let mut t = thread();
        crate::bind_climate::shared_game_time()
            .borrow_mut()
            .multiplier = 1.0;
        let e = SpeedControls::create(false);
        let s = e.ext::<SpeedControls>().unwrap();
        let mut got = vec![format!(
            "size {} {}",
            jf(e.get_width() as f32),
            jf(e.get_height() as f32)
        )];
        for c in e.get_controls() {
            let name = c.ext::<speed_controls::HUDButton>().unwrap().name.clone();
            got.push(format!(
                "child {} {} {} {} {}",
                name,
                jf(c.get_x() as f32),
                jf(c.get_y() as f32),
                jf(c.get_width() as f32),
                jf(c.get_height() as f32)
            ));
        }
        e.set_x(1000.0);
        e.set_y(80.0);
        let state = |label: &str| {
            let tm = crate::bind_climate::shared_game_time()
                .borrow()
                .get_true_multiplier();
            format!(
                "state {label} speed {} mult {} clicked {}",
                s.get_current_game_speed(),
                jf(tm),
                e.get_clicked_value().as_deref().unwrap_or("null")
            )
        };
        for step in [
            "update",
            "Pause",
            "Pause",
            "Fast Forward x 1",
            "Fast Forward x 2",
            "Wait",
            "Play",
            "Pause",
        ] {
            if step == "update" {
                e.update(&mut t);
            } else {
                e.button_clicked(Some(Rc::from(step)));
            }
            got.push(state(step));
            with_ui(|m| m.sprite.clear());
            e.update(&mut t);
            e.render(&mut t);
            got.push(state(&format!("{step}+update")));
            got.push(format!("case {step}"));
            got.extend(draw_lines());
        }
        let b = e.control(2).unwrap();
        with_ui(|m| m.sprite.clear());
        b.on_mouse_move(&mut t, 0.0, 0.0);
        b.on_mouse_down(&mut t, 1.0, 1.0);
        e.render(&mut t);
        got.push("case hover-press".into());
        got.extend(draw_lines());
        with_ui(|m| m.sprite.clear());
        b.on_mouse_up(&mut t, 1.0, 1.0);
        e.update(&mut t);
        got.push(state("released"));
        e.render(&mut t);
        got.push("case released".into());
        got.extend(draw_lines());
        let want: Vec<String> = text
            .lines()
            .filter(|l| !l.starts_with("tex "))
            .map(normalise_oracle)
            .collect();
        assert_eq!(got, want);
    }

    struct PlayerOnScreen;
    impl HudPlayers for PlayerOnScreen {
        fn has_player_instance(&self) -> bool {
            true
        }
        fn player_exists(&self, i: usize) -> bool {
            i == 0
        }
        fn player_screen(&self, i: usize) -> Option<host::PlayerScreen> {
            (i == 0).then_some(host::PlayerScreen {
                x: 120.5,
                y: 87.25,
                z: 1.0,
                offset_x: 64.0,
                offset_y: 192.0,
                user_name_height: 0,
            })
        }
    }
    struct Cam;
    impl host::HudCamera for Cam {
        // IsoCamera.getOffX() truncates PlayerCamera's offsets.
        fn off_x(&self) -> f32 {
            1234.0
        }
        fn off_y(&self) -> f32 {
            5678.0
        }
    }

    #[test]
    fn progress_bars_from_init_and_lua() {
        install_textures(&[("BuildBar_Bkg", 120, 16)]);
        install(HudHost {
            players: Box::new(OnePlayer),
            ..HudHost::default()
        });
        let mut t = thread();
        init_ui(&mut t);
        // Four hidden bars at value 1, one per player, in the UI list.
        for i in 0..4 {
            let b = progress_bar(i).unwrap();
            assert!(!b.is_visible() && b.get_render_this_player_only() == i as i32);
            assert_eq!(b.ext::<ActionProgressBar>().unwrap().get_value(), 1.0);
        }
        // Speed controls, clock, tooltip, four moodle columns, the debug
        // console (hidden: no Core.debug), four bars.
        assert_eq!(with_ui(|m| m.ui.len()), 12);
        let console = with_ui(|m| m.debug_console.clone()).unwrap();
        assert!(!console.is_visible());
        assert!(Rc::ptr_eq(&with_ui(|m| m.ui[7].clone()), &console));
        assert_eq!(console.get_y(), 720.0 - console.get_height() - 20.0);
        assert!(eval(&mut t, "UIManager.trySetProgressBarValue(1, 0.5)").truthy());
        assert_eq!(
            eval(&mut t, "UIManager.getProgressBar(1):getValue()").as_num(),
            Some(0.5)
        );
        run(&mut t, "UIManager.getProgressBar(1):setValue(0.25)");
        assert_eq!(
            progress_bar(1)
                .unwrap()
                .ext::<ActionProgressBar>()
                .unwrap()
                .get_value(),
            0.25
        );
        run(
            &mut t,
            "ok = pcall(function() UIManager.getProgressBar(4) end)",
        );
        assert!(!eval(&mut t, "ok").truthy());
        // The UI pass skips it (follows the game world); IngameState draws it.
        let b = progress_bar(1).unwrap();
        b.set_visible(true);
        with_ui(|m| m.sprite.clear());
        UIManager::render(&mut t);
        assert!(drawuv_lines().is_empty());
        render_progress_bar(&mut t, 1);
        assert_eq!(drawuv_lines().len(), 2);
    }

    /// Parity with the original `ActionProgressBar` (oracle
    /// `progress.txt`): render at values 0..1 and scales 1 and 2, the
    /// show/hide countdown with the screen position, the infinite sweep
    /// (texture coordinates included, truncated to 1/1000 as the original).
    #[test]
    fn matches_progress_bar_oracle() {
        let Some(text) = oracle("progress.txt") else {
            eprintln!("PZ_HUD_ORACLE_DIR not set; skipping");
            return;
        };
        install_textures_ex(&oracle_textures_ex(&text));
        install(HudHost {
            players: Box::new(PlayerOnScreen),
            camera: Box::new(Cam),
            ..HudHost::default()
        });
        let mut t = thread();
        crate::bind_climate::shared_game_time()
            .borrow_mut()
            .fps_multiplier = 1.0;
        let core = crate::bind_core::shared_core();
        let e = ActionProgressBar::create(0, 0);
        let bar = e.ext::<ActionProgressBar>().unwrap();
        let mut got = vec![format!(
            "size {} {}",
            jf(e.get_width() as f32),
            jf(e.get_height() as f32)
        )];
        e.set_x(400.0);
        e.set_y(300.0);
        let draws = |got: &mut Vec<String>, label: String| {
            got.push(format!("case {label}"));
            got.extend(drawuv_lines());
            with_ui(|m| m.sprite.clear());
        };
        with_ui(|m| m.sprite.clear());
        for scale in 1..=2 {
            core.borrow_mut().set_option_action_progress_bar_size(scale);
            for v in [0.0f32, 0.25, 0.5, 0.999, 1.0] {
                bar.set_value(v);
                e.render(&mut t);
                draws(&mut got, format!("scale {scale} value {}", jf(v)));
            }
        }
        core.borrow_mut().set_option_action_progress_bar_size(1);
        e.set_visible(false);
        let values = [1.0, 0.3, 0.6, 1.0, 1.0, 1.0, f32::INFINITY, f32::INFINITY];
        for (i, v) in values.iter().enumerate() {
            bar.set_value(*v);
            bar.update_bar(&e, 0);
            got.push(format!(
                "update {i} visible {} delay {} pos {} {} {} {}",
                e.is_visible(),
                bar.delay_hide.get(),
                jf(e.get_x() as f32),
                jf(e.get_y() as f32),
                jf(e.get_width() as f32),
                jf(e.get_height() as f32)
            ));
        }
        for i in (0..60).step_by(7) {
            bar.update_bar(&e, 0);
            e.render(&mut t);
            draws(&mut got, format!("infinite {i}"));
        }
        let want: Vec<String> = text
            .lines()
            .filter(|l| !l.starts_with("tex ") && !l.starts_with("fake "))
            .map(normalise_oracle)
            .collect();
        assert_eq!(got, want);
    }

    use std::cell::Cell;
    thread_local! {
        static FAKE_TIME: Cell<(f32, i32, i32)> = const { Cell::new((9.0, 0, 0)) };
        static FAKE_TEMP: Cell<f32> = const { Cell::new(0.0) };
    }
    thread_local! {
        /// `serverTimeOfDay` while fast-forwarding (`None`: not).
        static FAKE_SERVER_TIME: Cell<Option<f32>> = const { Cell::new(None) };
    }
    struct FakeTime;
    impl host::HudGameTime for FakeTime {
        fn time_of_day(&self) -> f32 {
            FAKE_TIME.with(|t| t.get().0)
        }
        fn digits_time_of_day(&self) -> f32 {
            FAKE_SERVER_TIME.with(|s| s.get()).unwrap_or_else(|| self.time_of_day())
        }
        fn day(&self) -> i32 {
            FAKE_TIME.with(|t| t.get().1)
        }
        fn month(&self) -> i32 {
            FAKE_TIME.with(|t| t.get().2)
        }
    }
    struct FakeClimate;
    impl host::HudClimate for FakeClimate {
        fn air_temperature_for_character(&self, _p: usize) -> f32 {
            FAKE_TEMP.with(|t| t.get())
        }
    }

    /// Parity with the original `Clock` (oracle `clock.txt`): the draw
    /// list for 12h/24h times, both sizes, both date formats, alarm set
    /// and ringing, Celsius/Fahrenheit and negative temperatures, with and
    /// without the digital line and the clock's player.
    #[test]
    fn matches_clock_oracle() {
        let Some(text) = oracle("clock.txt") else {
            eprintln!("PZ_HUD_ORACLE_DIR not set; skipping");
            return;
        };
        install_textures_ex(&oracle_textures_ex(&text));
        install(HudHost {
            game_time: Box::new(FakeTime),
            climate: Box::new(FakeClimate),
            ..HudHost::default()
        });
        let mut t = thread();
        let core = crate::bind_core::shared_core();
        let e = Clock::create(500, 10);
        let clock = e.ext::<Clock>().unwrap();
        type Case = (
            f32,
            i32,
            i32,
            i32,
            bool,
            i32,
            bool,
            f32,
            bool,
            bool,
            bool,
            bool,
        );
        let cases: [Case; 6] = [
            (
                0.0833, 0, 6, 1, false, 0, true, 21.37, true, true, false, false,
            ),
            (
                9.79, 14, 6, 1, true, 0, true, -4.25, true, true, true, false,
            ),
            (
                12.5, 30, 11, 2, false, 1, false, 21.37, true, true, false, true,
            ),
            (
                13.25, 3, 0, 2, true, 1, true, 101.5, true, true, false, false,
            ),
            (
                23.99, 8, 8, 1, false, 0, false, -20.0, true, false, true, false,
            ),
            (0.5, 1, 1, 2, false, 0, true, 5.0, false, true, false, false),
        ];
        let mut got = Vec::new();
        for (k, c) in cases.iter().enumerate() {
            FAKE_TIME.with(|f| f.set((c.0, c.1, c.2)));
            {
                let mut core = core.borrow_mut();
                core.set_option_clock_size(c.3);
                core.set_option_clock24_hour(c.4);
                core.set_option_clock_format(c.5);
                core.set_option_display_as_celsius(c.6);
            }
            FAKE_TEMP.with(|f| f.set(c.7));
            clock.set_state(c.8, c.9.then_some(0), c.10, c.11);
            e.set_visible(true);
            with_ui(|m| m.sprite.clear());
            e.render(&mut t);
            got.push(format!("date {}", clock.is_date_visible(&e)));
            got.push(format!("case clock {k}"));
            got.extend(draw_lines());
        }
        let want: Vec<String> = text
            .lines()
            .filter(|l| !l.starts_with("tex ") && !l.starts_with("fake "))
            .map(normalise_oracle)
            .collect();
        assert_eq!(got, want);
    }

    /// While an MP client fast-forwards, the digits show the server's
    /// time but the AM/PM indicator still reads the local time of day
    /// (`Clock.timeDigits` vs `Clock.render`'s `getTimeOfDay() < 12`).
    #[test]
    fn clock_fast_forward_digits_and_am_pm() {
        install_textures(&[]);
        install(HudHost {
            game_time: Box::new(FakeTime),
            climate: Box::new(FakeClimate),
            ..HudHost::default()
        });
        let mut t = thread();
        {
            let core = crate::bind_core::shared_core();
            let mut c = core.borrow_mut();
            c.set_option_clock_size(1);
            c.set_option_clock24_hour(false);
        }
        let e = Clock::create(500, 10);
        let clock = e.ext::<Clock>().unwrap();
        clock.set_state(true, None, false, false);
        e.set_visible(true);
        let drawn = |t: &mut Thread| {
            with_ui(|m| m.sprite.clear());
            e.render(t);
            draw_lines()
                .iter()
                .filter_map(|l| l.split(' ').nth(1).map(|n| n.rsplit('/').next().unwrap().to_string()))
                .collect::<Vec<_>>()
        };
        // The ghost display draws "88:88", AM and PM first; then the time.
        let count = |v: &[String], p: &str| v.iter().filter(|n| n.starts_with(p)).count();
        let time = |v: &[String]| -> String {
            v.iter()
                .filter_map(|n| n.strip_prefix("ClockDigitsMedium"))
                .skip(4)
                .take(4)
                .map(|n| n.chars().next().unwrap())
                .collect()
        };
        // Local 14:30 (PM), the server at 09:15 (AM).
        FAKE_TIME.with(|f| f.set((14.5, 0, 0)));
        FAKE_SERVER_TIME.with(|s| s.set(Some(9.25)));
        let ff = drawn(&mut t);
        assert_eq!((count(&ff, "ClockAm"), count(&ff, "ClockPm")), (1, 2), "{ff:?}");
        // The server's 09:1x (the clock shows minutes in tens).
        assert_eq!(time(&ff), "0910");
        FAKE_SERVER_TIME.with(|s| s.set(None));
        let local = drawn(&mut t);
        assert_eq!((count(&local, "ClockAm"), count(&local, "ClockPm")), (1, 2));
        assert_eq!(time(&local), "0230");
    }

    thread_local! {
        static CLOCKS: RefCell<(Vec<host::AlarmClockItem>, Vec<host::AlarmClockItem>, Vec<String>)> = RefCell::default();
    }
    use std::cell::RefCell;
    struct FakeClocks;
    impl host::HudAlarmClocks for FakeClocks {
        fn worn_clocks(&self, p: usize) -> Vec<host::AlarmClockItem> {
            if p == 0 {
                CLOCKS.with(|c| c.borrow().0.clone())
            } else {
                Vec::new()
            }
        }
        fn inventory_clocks(&self, p: usize) -> Vec<host::AlarmClockItem> {
            if p == 0 {
                CLOCKS.with(|c| c.borrow().1.clone())
            } else {
                Vec::new()
            }
        }
        fn stop_ringing(&mut self, p: usize, i: host::AlarmClockRef) {
            CLOCKS.with(|c| c.borrow_mut().2.push(format!("stop {p} {i:?}")));
        }
        fn set_alarm_set(&mut self, p: usize, i: host::AlarmClockRef, set: bool) {
            CLOCKS.with(|c| c.borrow_mut().2.push(format!("set {p} {i:?} {set}")));
        }
    }

    #[test]
    fn clock_resize_alarm_clicks_and_hud_layout() {
        install_textures(&[("media/ui/ClockAssets/ClockSmallBackground.png", 81, 32)]);
        install(HudHost {
            players: Box::new(OnePlayer),
            alarm_clocks: Box::new(FakeClocks),
            ..HudHost::default()
        });
        let mut t = thread();
        {
            let core = crate::bind_core::shared_core();
            let mut c = core.borrow_mut();
            c.set_screen_size(1280, 720);
            c.set_option_clock_size(1);
        }
        let digital = host::AlarmClockItem {
            digital_tag: true,
            is_digital: true,
            ..Default::default()
        };
        // No clock: hidden, the speed controls take its place.
        init_ui(&mut t);
        let clock = with_ui(|m| m.clock.clone()).unwrap();
        let sc = sc();
        assert!(!clock.is_visible());
        assert_eq!(
            (
                clock.get_x(),
                clock.get_y(),
                clock.get_width(),
                clock.get_height()
            ),
            (1189.0, 10.0, 81.0, 32.0)
        );
        assert_eq!((sc.get_x(), sc.get_y()), (1280.0 - 191.0 - 10.0, 10.0));
        assert!(!eval(&mut t, "UIManager.getClock():isDateVisible()").truthy());
        // A worn digital clock that rings: shown, date line, speed below.
        CLOCKS.with(|c| {
            c.borrow_mut().0 = vec![host::AlarmClockItem {
                ringing: true,
                ..digital
            }]
        });
        UIManager::resize();
        assert!(
            clock.is_visible() && eval(&mut t, "UIManager.getClock():isDateVisible()").truthy()
        );
        assert_eq!(sc.get_y(), 10.0 + 32.0 + 10.0);
        clock.on_mouse_down(&mut t, 1.0, 1.0);
        assert_eq!(CLOCKS.with(|c| c.borrow().2.clone()), ["stop 0 Worn(0)"]);
        // An equipped inventory clock with no alarm: a click sets it; an
        // unequipped one is ignored.
        CLOCKS.with(|c| {
            let mut c = c.borrow_mut();
            c.0.clear();
            c.1 = vec![
                host::AlarmClockItem {
                    equipped: true,
                    ..digital
                },
                host::AlarmClockItem {
                    digital_tag: false,
                    ..Default::default()
                },
            ];
            c.2.clear();
        });
        UIManager::resize();
        assert!(clock.is_visible());
        clock.on_mouse_down(&mut t, 1.0, 1.0);
        assert_eq!(
            CLOCKS.with(|c| c.borrow().2.clone()),
            ["set 0 Inventory(0) true"]
        );
        // An alarm that is set: a click clears it.
        CLOCKS.with(|c| {
            let mut c = c.borrow_mut();
            c.1[0].alarm_set = true;
            c.2.clear();
        });
        UIManager::resize();
        clock.on_mouse_down(&mut t, 1.0, 1.0);
        assert_eq!(
            CLOCKS.with(|c| c.borrow().2.clone()),
            ["set 0 Inventory(0) false"]
        );
    }

    type MoodState = (std::collections::HashMap<String, (i32, i32)>, bool);
    thread_local! {
        /// Moodle levels (level, good/bad) and the state-changed flag.
        static MOODS: RefCell<MoodState> = RefCell::default();
    }
    struct FakeMoodles;
    impl host::HudMoodles for FakeMoodles {
        fn ui_refresh_needed(&mut self, _p: usize) -> bool {
            MOODS.with(|m| std::mem::take(&mut m.borrow_mut().1))
        }
        fn set_moodles_state_changed(&mut self, _p: usize, c: bool) {
            MOODS.with(|m| m.borrow_mut().1 = c);
        }
        fn moodle_level(&self, _p: usize, n: &str) -> i32 {
            MOODS.with(|m| m.borrow().0.get(n).map_or(0, |v| v.0))
        }
        fn good_bad_neutral(&self, _p: usize, n: &str) -> i32 {
            MOODS.with(|m| m.borrow().0.get(n).map_or(0, |v| v.1))
        }
    }

    fn set_mood(n: &str, v: Option<(i32, i32)>) {
        MOODS.with(|m| match v {
            Some(v) => {
                m.borrow_mut().0.insert(n.into(), v);
            }
            None => {
                m.borrow_mut().0.remove(n);
            }
        });
    }

    /// Parity with the original `MoodlesUI` (oracle `moodles.txt`): slot
    /// layout and the slide-in, levels and good/bad colours, FoodEaten's
    /// threshold, a moodle leaving, wiggle and its decay, a size change,
    /// the draw list per frame. The original's slot order follows identity
    /// hashes; the test takes the order that run printed.
    #[test]
    fn matches_moodles_oracle() {
        let Some(text) = oracle("moodles.txt") else {
            eprintln!("PZ_HUD_ORACLE_DIR not set; skipping");
            return;
        };
        install_textures_ex(&oracle_textures_ex(&text));
        install(HudHost {
            moodles: Box::new(FakeMoodles),
            ..HudHost::default()
        });
        let mut t = thread();
        let core = crate::bind_core::shared_core();
        {
            let mut c = core.borrow_mut();
            c.set_screen_size(1280, 720);
            c.set_option_moodle_size(1);
        }
        with_ui(|m| {
            m.lock_fps = 30;
            m.ui_render_interval_ms = 33;
        });
        let e = MoodlesUI::create();
        let ui = e.ext::<MoodlesUI>().unwrap();
        let mut got = vec![format!(
            "pos {} {} {} {}",
            jf(e.get_x() as f32),
            jf(e.get_y() as f32),
            jf(e.get_width() as f32),
            jf(e.get_height() as f32)
        )];
        let order_line = text
            .lines()
            .find(|l| l.starts_with("order "))
            .unwrap()
            .to_string();
        let order: Vec<&'static str> = order_line[6..]
            .split(' ')
            .map(|p| {
                MOODLE_TYPES
                    .iter()
                    .map(|(n, _)| *n)
                    .find(|n| n.eq_ignore_ascii_case(p))
                    .unwrap()
            })
            .collect();
        ui.set_slot_order(&order);
        got.push(order_line.clone());
        got.push("tostring base:endurance".into());
        e.set_x(1200.0);
        e.set_y(64.0);
        set_mood("Hungry", Some((2, 2)));
        set_mood("Endurance", Some((1, 2)));
        set_mood("Drunk", Some((4, 1)));
        set_mood("FoodEaten", Some((2, 1)));
        ui.set_character(Some(0));
        for f in 0..14 {
            if f == 6 {
                set_mood("Hungry", Some((3, 2)));
                set_mood("FoodEaten", Some((3, 1)));
                set_mood("Endurance", None);
                MOODS.with(|m| m.borrow_mut().1 = true);
            }
            if f == 9 {
                ui.wiggle("Drunk");
            }
            if f == 11 {
                core.borrow_mut().set_option_moodle_size(3);
            }
            e.update(&mut t);
            let mut line = format!("frame {f}");
            for n in &order {
                let d = ui.data(n).unwrap();
                if d.slots_pos == 10000.0 && d.slots_desired_pos == 10000.0 {
                    continue;
                }
                line.push_str(&format!(
                    " {}:{}/{}/{}/{}/{}",
                    n.to_lowercase(),
                    jf(d.slots_pos),
                    jf(d.slots_desired_pos),
                    jf(d.oscillation_level),
                    d.level,
                    d.good_bad_neutral
                ));
            }
            got.push(line);
            with_ui(|m| m.sprite.clear());
            e.render(&mut t);
            got.push(format!("case frame {f}"));
            got.extend(draw_lines());
        }
        let want: Vec<String> = text
            .lines()
            .filter(|l| !l.starts_with("tex ") && !l.starts_with("fake "))
            .map(normalise_oracle)
            .collect();
        assert_eq!(got, want);
    }

    #[test]
    fn moodles_from_init_layout_and_instance() {
        install_textures(&[]);
        install(HudHost {
            players: Box::new(OnePlayer),
            moodles: Box::new(FakeMoodles),
            ..HudHost::default()
        });
        let mut t = thread();
        {
            let core = crate::bind_core::shared_core();
            let mut c = core.borrow_mut();
            c.set_screen_size(1280, 720);
            c.set_option_moodle_size(1);
        }
        init_ui(&mut t);
        // Four columns; resize puts each 10 px from the right edge (the
        // third player's half screen's for column 2) and shows only
        // existing players'.
        for i in 0..4 {
            let m = with_ui(|m| m.moodle_ui[i].clone()).unwrap();
            let right = if i == 2 { 640.0 } else { 1280.0 };
            assert_eq!(m.get_x(), right - 10.0 - 32.0);
            assert_eq!(m.is_visible(), i == 0);
        }
        // getInstance() is the last one built (index 3), as in the original.
        let last = with_ui(|m| m.moodle_ui[3].clone()).unwrap();
        assert!(Rc::ptr_eq(&moodles::instance().unwrap(), &last));
        assert!(eval(
            &mut t,
            "MoodlesUI.getInstance() == UIManager.getMoodleUI(3)"
        )
        .truthy());
        // A character with a moodle: it slides in from 500 px below.
        set_mood("Panic", Some((2, 2)));
        set_moodles_character(0, Some(0));
        let m0 = with_ui(|m| m.moodle_ui[0].clone()).unwrap();
        m0.update(&mut t);
        let d = m0.ext::<MoodlesUI>().unwrap().data("Panic").unwrap();
        assert_eq!(
            (d.slots_desired_pos, d.level, d.good_bad_neutral),
            (0.0, 2, 2)
        );
        assert!(d.slots_pos > 400.0 && d.slots_pos < 500.0);
        set_mood("Panic", None);
    }

    /// Parity with the original `ObjectTooltip` lifecycle (oracle
    /// `tooltip_life.txt`): show delay, fade in to 0.5, fades to lower
    /// targets, mouse follow, hide.
    #[test]
    fn matches_tooltip_lifecycle_oracle() {
        let Some(text) = oracle("tooltip_life.txt") else {
            eprintln!("PZ_HUD_ORACLE_DIR not set; skipping");
            return;
        };
        install_textures(&[]);
        install(HudHost::default());
        let mut t = thread();
        let e = tooltip::create_tooltip();
        let tt = pz_ui::tooltip::ObjectTooltip::of(&e).unwrap();
        e.set_visible(false);
        let obj = pz_ui::tooltip::TooltipObject {
            id: 1,
            have_special_tooltip: false,
            square: Value::Nil,
        };
        tt.show_object(&e, obj, 300.0, 200.0);
        let st = |l: &str| {
            let life = tt.life.borrow();
            format!(
                "{l} visible {} alpha {} target {} delay {} pos {} {}",
                e.is_visible(),
                jf(life.alpha),
                jf(life.target_alpha),
                life.show_delay,
                jf(e.get_x() as f32),
                jf(e.get_y() as f32)
            )
        };
        let mut got = vec![st("show")];
        for i in 0..22 {
            e.update(&mut t);
            got.push(st(&format!("update {i}")));
        }
        tt.life.borrow_mut().target_alpha = 0.2;
        for i in 0..4 {
            e.update(&mut t);
            got.push(st(&format!("fade {i}")));
        }
        tt.life.borrow_mut().target_alpha = 0.0;
        for i in 0..3 {
            e.update(&mut t);
            got.push(st(&format!("out {i}")));
        }
        e.on_mouse_move(&mut t, 5.0, -3.0);
        got.push(st("move"));
        e.on_mouse_move_outside(&mut t, -2.0, 4.0);
        got.push(st("moveout"));
        tt.hide(&e);
        got.push(st("hide"));
        e.update(&mut t);
        got.push(st("after"));
        let want: Vec<String> = text.lines().map(str::to_string).collect();
        assert_eq!(got, want);
    }

    thread_local! {
        static PICKED: RefCell<Option<pz_ui::tooltip::TooltipObject>> = const { RefCell::new(None) };
    }
    struct FakePicking;
    impl host::HudPicking for FakePicking {
        fn picked_tile(&self) -> pz_kahlua::LuaResult<Option<pz_ui::tooltip::TooltipObject>> {
            Ok(PICKED.with(|p| p.borrow().clone()))
        }
    }

    /// `UIManager.getPicked()` is the context pick's `ClickObject`;
    /// `getLastPicked()` is its tile once `updateTooltip` has run with the
    /// mouse over it, and nil over nothing.
    #[test]
    fn picked_and_last_picked() {
        install_textures(&[]);
        install(HudHost {
            players: Box::new(OnePlayer),
            picking: Box::new(FakePicking),
            ..HudHost::default()
        });
        let mut t = thread();
        init_ui(&mut t);
        assert!(eval(&mut t, "UIManager.getPicked() == nil and UIManager.getLastPicked() == nil").truthy());
        with_ui(|m| {
            m.picked = Some(pz_ui::PickedObject { tile: Value::str("barrel"), lx: 3, ly: 4 });
        });
        PICKED.with(|p| {
            *p.borrow_mut() = Some(pz_ui::tooltip::TooltipObject {
                id: 9,
                have_special_tooltip: false,
                square: Value::Nil,
            })
        });
        assert!(eval(&mut t, "UIManager.getPicked() ~= nil and UIManager.getLastPicked() == nil").truthy());
        tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        assert_eq!(eval(&mut t, "UIManager.getLastPicked()").as_str(), Some("barrel"));
        // Nothing under the mouse.
        with_ui(|m| m.picked = None);
        PICKED.with(|p| *p.borrow_mut() = None);
        tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        assert!(eval(&mut t, "UIManager.getPicked() == nil and UIManager.getLastPicked() == nil").truthy());
    }

    /// The shared tooltip: built by init, follows a picked object with a
    /// special tooltip, filled by `DoSpecialTooltip` handlers through the
    /// Lua layout classes, hidden when nothing is drawn or nothing picked.
    #[test]
    fn shared_tooltip_over_picked_objects() {
        install_textures(&[]);
        install(HudHost {
            players: Box::new(OnePlayer),
            picking: Box::new(FakePicking),
            ..HudHost::default()
        });
        let mut t = thread();
        // DoSpecialTooltip goes to a Lua global handler.
        pz_ui::UIManager::set_event_sink(Some(Rc::new(
            |t: &mut Thread, name: &str, args: &[Value]| {
                if name == "DoSpecialTooltip" {
                    let f = t.globals().get_str("onSpecial");
                    if !f.is_nil() {
                        t.call(&f, args).unwrap();
                    }
                }
            },
        )));
        run(
            &mut t,
            r#"
            drawn = 0
            function onSpecial(tooltip, square)
                if square ~= "farm" then return end
                local layout = tooltip:beginLayout()
                local item = layout:addItem()
                item:setLabel("Water:", 1, 1, 1, 1)
                item:setProgress(0.5, 0, 0, 1, 1)
                local y = layout:render(tooltip.padLeft or 5, 5, tooltip)
                tooltip:endLayout(layout)
                tooltip:setHeight(y + 5)
                drawn = drawn + 1
            end
        "#,
        );
        init_ui(&mut t);
        let tip = with_ui(|m| m.tool_tip.clone()).unwrap();
        let tt = pz_ui::tooltip::ObjectTooltip::of(&tip).unwrap();
        assert!(eval(&mut t, "UIManager.getToolTip() ~= nil").truthy());
        with_ui(|m| {
            m.mouse.x = 400;
            m.mouse.y = 300;
        });
        // A plant with a special tooltip under the mouse.
        PICKED.with(|p| {
            *p.borrow_mut() = Some(pz_ui::tooltip::TooltipObject {
                id: 7,
                have_special_tooltip: true,
                square: Value::str("farm"),
            })
        });
        tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        assert_eq!(tt.life.borrow().object.as_ref().map(|o| o.id), Some(7));
        assert_eq!((tip.get_x(), tip.get_y()), (424.0, 324.0));
        // 15 updates of delay, then it shows and fades in.
        for _ in 0..16 {
            tip.update(&mut t);
            tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        }
        assert!(tip.is_visible() && tt.life.borrow().alpha > 0.0);
        UIManager::render(&mut t);
        assert_eq!(eval(&mut t, "drawn").as_num(), Some(1.0));
        // (No text renderer here: rows measure 0 high.)
        assert_eq!(tip.get_height(), 5.0 + 5.0);
        // A special object whose handler draws nothing: hidden.
        PICKED.with(|p| {
            *p.borrow_mut() = Some(pz_ui::tooltip::TooltipObject {
                id: 8,
                have_special_tooltip: true,
                square: Value::str("other"),
            })
        });
        tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        for _ in 0..16 {
            tip.update(&mut t);
        }
        tt.life.borrow_mut().alpha = 0.5;
        UIManager::render(&mut t);
        assert!(!tip.is_visible());
        // Nothing picked: hidden.
        PICKED.with(|p| *p.borrow_mut() = None);
        tip.set_visible(true);
        tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        assert!(!tip.is_visible());
    }

    #[test]
    fn failed_world_pick_preserves_existing_tooltip_before_hide_or_reposition() {
        struct FaultPicking;
        impl host::HudPicking for FaultPicking {
            fn picked_tile(&self) -> pz_kahlua::LuaResult<Option<pz_ui::tooltip::TooltipObject>> {
                Err(pz_kahlua::LuaError::Runtime {
                    class: "pz.host.Borrowed",
                    message: "actual tooltip pick sprite".into(),
                })
            }
        }
        install_textures(&[]);
        install(HudHost {
            picking: Box::new(FaultPicking),
            ..HudHost::default()
        });
        let mut t = thread();
        let tip = tooltip::create_tooltip();
        let tt = pz_ui::tooltip::ObjectTooltip::of(&tip).unwrap();
        let object = pz_ui::tooltip::TooltipObject {
            id: 77,
            have_special_tooltip: true,
            square: Value::str("prior"),
        };
        tt.show_object(&tip, object, 111.0, 222.0);
        tip.set_visible(true);
        tt.life.borrow_mut().target_alpha = 0.75;
        with_ui(|m| {
            m.ui.clear();
            m.tool_tip = Some(tip.clone());
            m.mouse.x = 400;
            m.mouse.y = 300;
        });
        assert!(matches!(
            tooltip::update_tooltip(&mut t, 400, 300),
            Err(pz_kahlua::LuaError::Runtime {
                class: "pz.host.Borrowed",
                ..
            })
        ));
        assert!(tip.is_visible());
        assert_eq!((tip.get_x(), tip.get_y()), (111.0, 222.0));
        assert_eq!(tt.life.borrow().target_alpha, 0.75);
        assert_eq!(tt.life.borrow().object.as_ref().unwrap().id, 77);
        // A genuine no-object result still executes the ordinary hide path.
        install(HudHost::default());
        tooltip::update_tooltip(&mut t, 400, 300).unwrap();
        assert!(!tip.is_visible());
    }
}
