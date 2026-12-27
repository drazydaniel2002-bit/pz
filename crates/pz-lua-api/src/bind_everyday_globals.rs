//! The everyday `LuaManager$GlobalObject` functions the game's menus and
//! timed actions call besides the ones in the other modules: script item
//! look-ups by type name, zones, sprites, sounds by number, the pause and
//! zoom keys, challenges, files listing, and the singleplayer
//! `sendClientCommand` / `sendServerCommand` queues.
//!
//! What a function means comes from its public signature and from how Lua
//! code uses it. The ones that only send a packet in the original do
//! nothing here in singleplayer, as there.

use std::cell::RefCell;
use std::rc::Rc;

use pz_kahlua::{LuaResult, NativeCall, TableRef, Thread, Value};
use pz_scripts::objects::items::Item;

use crate::bind_java_util::JavaList;
use crate::bind_players::{player, set_player_instance};
use crate::bind_registry::shared_script_manager;
use crate::expose::{bool_arg, enum_value, global, int_arg, num_arg, str_arg};
use crate::lua_manager::LuaManager;

/// `obj:name(args)`; nil when the object or the method is missing.
fn call(t: &mut Thread, obj: &Value, name: &str, args: &[Value]) -> LuaResult<Value> {
    if obj.is_nil() {
        return Ok(Value::Nil);
    }
    let f = t.table_get(obj, &Value::str(name))?;
    if f.is_nil() {
        return Ok(Value::Nil);
    }
    let mut all = vec![obj.clone()];
    all.extend_from_slice(args);
    t.call1(&f, &all)
}

/// The global function `name` called with `args`; nil when missing.
fn call_global(t: &mut Thread, name: &str, args: &[Value]) -> LuaResult<Value> {
    let f = t.globals().get_str(name);
    if f.is_nil() {
        return Ok(Value::Nil);
    }
    t.call1(&f, args)
}

/// `Class.name(args)` of an exposed class.
fn call_static(t: &mut Thread, class: &str, name: &str, args: &[Value]) -> LuaResult<Value> {
    let class = t.globals().get_str(class);
    if class.is_nil() {
        return Ok(Value::Nil);
    }
    let f = t.table_get(&class, &Value::str(name))?;
    if f.is_nil() {
        return Ok(Value::Nil);
    }
    t.call1(&f, args)
}

/// Reads a script item by type name (`"Base.Axe"` or `"Axe"`).
fn with_item<R>(c: &NativeCall<'_>, f: impl FnOnce(&Item) -> R) -> Option<R> {
    let name = str_arg(c, 0)?;
    let sm = shared_script_manager();
    let item = sm.find_item(&name, true)?.downcast::<Item>()?;
    let r = f(&item.borrow());
    Some(r)
}

fn opt_text(v: Option<String>) -> Value {
    v.map_or(Value::Nil, |s| Value::str(&s))
}

// ---- singleplayer commands --------------------------------------------------

/// A `sendClientCommand` waiting for its `OnClientCommand`.
pub struct ClientCommand {
    pub player: Value,
    pub module: String,
    pub command: String,
    pub args: Value,
}

/// A `sendServerCommand` waiting for its `OnServerCommand`.
pub struct ServerCommand {
    pub module: String,
    pub command: String,
    pub args: Value,
}

thread_local! {
    static TO_SERVER: RefCell<Vec<ClientCommand>> = const { RefCell::new(Vec::new()) };
    static TO_CLIENT: RefCell<Vec<ServerCommand>> = const { RefCell::new(Vec::new()) };
}

/// The arguments as the receiver gets them: its own copy of the table and
/// of the tables inside it, so neither side sees the other's later changes.
fn copy_args(v: &Value, depth: usize) -> Value {
    let Value::Table(t) = v else { return v.clone() };
    let out = TableRef::new();
    if depth < 16 {
        for (k, val) in t.entries() {
            if !matches!(val, Value::Closure(_) | Value::Native(_)) {
                out.rawset(k, copy_args(&val, depth + 1));
            }
        }
    }
    Value::Table(out)
}

/// Queues a command for the server half of the Lua code.
pub fn push_client_command(player: Value, module: &str, command: &str, args: &Value) {
    let args = copy_args(args, 0);
    TO_SERVER.with(|q| {
        q.borrow_mut().push(ClientCommand { player, module: module.into(), command: command.into(), args })
    });
}

/// Queues a command for the client half of the Lua code.
pub fn push_server_command(module: &str, command: &str, args: &Value) {
    let args = copy_args(args, 0);
    TO_CLIENT.with(|q| q.borrow_mut().push(ServerCommand { module: module.into(), command: command.into(), args }));
}

/// The commands sent to the server half since the last call.
pub fn take_client_commands() -> Vec<ClientCommand> {
    TO_SERVER.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// The commands sent to the client half since the last call.
pub fn take_server_commands() -> Vec<ServerCommand> {
    TO_CLIENT.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// Delivers the queued commands of a singleplayer game: `OnClientCommand`
/// (module, command, player, args) and then `OnServerCommand` (module,
/// command, args). A command sent by a handler waits for the next call.
pub fn deliver_commands(lua: &mut LuaManager) {
    for c in take_client_commands() {
        lua.trigger_event(
            "OnClientCommand",
            &[Value::str(&c.module), Value::str(&c.command), c.player, c.args],
        );
    }
    for c in take_server_commands() {
        lua.trigger_event("OnServerCommand", &[Value::str(&c.module), Value::str(&c.command), c.args]);
    }
}

pub(crate) fn reset_session_handles() {
    TO_SERVER.with(|q| q.borrow_mut().clear());
    TO_CLIENT.with(|q| q.borrow_mut().clear());
}

fn text(c: &NativeCall<'_>, i: usize) -> String {
    str_arg(c, i).map(|s| s.to_string()).unwrap_or_default()
}

fn register_commands(thread: &mut Thread) {
    // `(module, command, args)` or `(player, module, command, args)`.
    global(thread, "sendClientCommand", |c| {
        let (who, at) = match c.arg(0) {
            Value::Str(_) => (crate::bind_players::player_value(crate::bind_players::player_instance()), 0),
            p => (p, 1),
        };
        if !who.is_nil() {
            push_client_command(who, &text(c, at), &text(c, at + 1), &c.arg(at + 2));
        }
        Ok(0)
    });
    // `(module, command, args)` or `(player, module, command, args)`.
    global(thread, "sendServerCommand", |c| {
        let at = usize::from(!matches!(c.arg(0), Value::Str(_)));
        push_server_command(&text(c, at), &text(c, at + 1), &c.arg(at + 2));
        Ok(0)
    });
}

// ---- script items -------------------------------------------------------------

fn register_items(thread: &mut Thread) {
    global(thread, "getAllItems", |c| {
        let sm = call_global(c.thread, "getScriptManager", &[])?;
        let v = call(c.thread, &sm, "getAllItems", &[])?;
        Ok(c.push(v))
    });
    global(thread, "getAllRecipes", |c| {
        let sm = call_global(c.thread, "getScriptManager", &[])?;
        let v = call(c.thread, &sm, "getAllRecipes", &[])?;
        Ok(c.push(v))
    });
    global(thread, "getItem", |c| {
        let sm = call_global(c.thread, "getScriptManager", &[])?;
        let name = c.arg(0);
        let v = if name.is_nil() { Value::Nil } else { call(c.thread, &sm, "FindItem", &[name])? };
        Ok(c.push(v))
    });
    // The script items worn at a body location, by full type.
    global(thread, "getAllItemsForBodyLocation", |c| {
        let wanted = match c.arg(0) {
            Value::Str(s) => s.to_string(),
            v => call(c.thread, &v, "toString", &[])?.as_str().unwrap_or("").to_string(),
        };
        let sm = call_global(c.thread, "getScriptManager", &[])?;
        let all = call(c.thread, &sm, "getAllItems", &[])?;
        let n = call(c.thread, &all, "size", &[])?.as_num().unwrap_or(0.0) as i32;
        let out = TableRef::new();
        let mut k = 0;
        for i in 0..n {
            let item = call(c.thread, &all, "get", &[Value::from(i)])?;
            let place = call(c.thread, &item, "getBodyLocation", &[])?;
            if place.is_nil() {
                continue;
            }
            let place = match &place {
                Value::Str(s) => s.to_string(),
                v => call(c.thread, v, "toString", &[])?.as_str().unwrap_or("").to_string(),
            };
            let short = |s: &str| s.rsplit(':').next().unwrap_or(s).to_ascii_lowercase();
            if !place.is_empty() && short(&place) == short(&wanted) {
                k += 1;
                let name = call(c.thread, &item, "getFullName", &[])?;
                out.rawset(Value::from(k), name);
            }
        }
        Ok(c.push(Value::Table(out)))
    });
    global(thread, "getItemName", |c| {
        let v = with_item(c, |i| i.display_name.clone()).flatten();
        Ok(c.push(opt_text(v)))
    });
    global(thread, "getItemCount", |c| {
        let v = with_item(c, |i| i.count).unwrap_or(0);
        Ok(c.push(v))
    });
    global(thread, "getItemEvolvedRecipeName", |c| {
        let v = with_item(c, |i| i.evolved_recipe_name.clone()).flatten();
        Ok(c.push(opt_text(v)))
    });
    global(thread, "getItemTextureName", |c| {
        let v = with_item(c, |i| i.icon.clone()).flatten().map(|icon| {
            if icon.starts_with("Item_") { icon } else { format!("Item_{icon}") }
        });
        Ok(c.push(opt_text(v)))
    });
    global(thread, "getItemTex", |c| {
        let sm = call_global(c.thread, "getScriptManager", &[])?;
        let name = c.arg(0);
        let item = if name.is_nil() { Value::Nil } else { call(c.thread, &sm, "FindItem", &[name])? };
        let v = call(c.thread, &item, "getNormalTexture", &[])?;
        Ok(c.push(v))
    });
    global(thread, "isItemFood", |c| {
        let sm = shared_script_manager();
        let v = with_item(c, |i| i.is_item_type(&sm, "FOOD")).unwrap_or(false);
        Ok(c.push(v))
    });
    // Whether food of this type is still fresh at `age` days.
    global(thread, "isItemFresh", |c| {
        let sm = shared_script_manager();
        let age = num_arg(c, 1);
        let v = with_item(c, |i| i.is_item_type(&sm, "FOOD") && age < f64::from(i.days_fresh)).unwrap_or(false);
        Ok(c.push(v))
    });
    global(thread, "hasItemTag", |c| {
        let sm = call_global(c.thread, "getScriptManager", &[])?;
        let (name, tag) = (c.arg(0), c.arg(1));
        let item = if name.is_nil() { Value::Nil } else { call(c.thread, &sm, "FindItem", &[name])? };
        let v = call(c.thread, &item, "hasTag", &[tag])?;
        Ok(c.push(v.truthy()))
    });
}

// ---- the world ------------------------------------------------------------------

fn meta_grid(t: &mut Thread) -> LuaResult<Value> {
    let world = call_global(t, "getWorld", &[])?;
    call(t, &world, "getMetaGrid", &[])
}

fn position(t: &mut Thread, v: &Value) -> LuaResult<(f64, f64)> {
    let x = call(t, v, "getX", &[])?.as_num().unwrap_or(0.0);
    let y = call(t, v, "getY", &[])?.as_num().unwrap_or(0.0);
    Ok((x, y))
}

/// `IsoDirections.values()` in order.
const DIRECTIONS: [&str; 8] = ["N", "NW", "W", "SW", "S", "SE", "E", "NE"];

fn register_world(thread: &mut Thread) {
    for (name, method) in [("getZone", "getZoneAt"), ("getZones", "getZonesAt")] {
        global(thread, name, move |c| {
            let grid = meta_grid(c.thread)?;
            let args = [c.arg(0), c.arg(1), c.arg(2)];
            let v = call(c.thread, &grid, method, &args)?;
            Ok(c.push(v))
        });
    }
    global(thread, "getSprite", |c| {
        let v = call(c.thread, &crate::bind_sprites::instance_value(), "getSprite", &[c.arg(0)])?;
        Ok(c.push(v))
    });
    global(thread, "getSpriteManager", |c| Ok(c.push(crate::bind_sprites::instance_value())));
    // Puts a plain tile object of that sprite on the square.
    global(thread, "createTile", |c| {
        let (tile, square) = (c.arg(0), c.arg(1));
        let cell = call_global(c.thread, "getCell", &[])?;
        let object = call_static(c.thread, "IsoObject", "new", &[cell, square.clone(), tile])?;
        if !object.is_nil() {
            call(c.thread, &square, "AddTileObject", &[object])?;
        }
        Ok(0)
    });
    global(thread, "getDirectionTo", |c| {
        let (from, to) = (c.arg(0), c.arg(1));
        if from.is_nil() || to.is_nil() {
            return Ok(c.push(Value::Nil));
        }
        let (x0, y0) = position(c.thread, &from)?;
        let (x1, y1) = position(c.thread, &to)?;
        let angle = (y1 - y0).atan2(x1 - x0) as f32;
        let i = crate::bind_iso_enums::from_angle_index(angle);
        Ok(c.push(enum_value("zombie.iso.IsoDirections", DIRECTIONS[i])))
    });
    global(thread, "getErosion", |c| {
        let v = call_static(c.thread, "ErosionMain", "getInstance", &[])?;
        Ok(c.push(v))
    });
    // 256 squares of 8-square chunks.
    global(thread, "getCellSizeInChunks", |c| Ok(c.push(32)));
    global(thread, "transmitBigWaterSplash", |c| {
        let z = Value::from(0);
        let square = call_global(c.thread, "getSquare", &[c.arg(0), c.arg(1), z])?;
        let args = [Value::Bool(true), c.arg(2), c.arg(3)];
        call(c.thread, &square, "startWaterSplash", &args)?;
        Ok(0)
    });
    global(thread, "removeVehicle", |c| {
        call(c.thread, &c.arg(1), "permanentlyRemove", &[])?;
        Ok(0)
    });
    // The debug menu's "remove every vehicle".
    global(thread, "removeAllVehicles", |c| {
        let cell = call_global(c.thread, "getCell", &[])?;
        let list = call(c.thread, &cell, "getVehicles", &[])?;
        let n = call(c.thread, &list, "size", &[])?.as_num().unwrap_or(0.0) as i32;
        let mut all = Vec::new();
        for i in 0..n {
            all.push(call(c.thread, &list, "get", &[Value::from(i)])?);
        }
        for v in all {
            call(c.thread, &v, "permanentlyRemove", &[])?;
        }
        Ok(0)
    });
    for (name, axis) in [("getCameraOffX", 0), ("getCameraOffY", 1)] {
        global(thread, name, move |c| {
            let player = usize::try_from(crate::bind_players::player_index()).unwrap_or(0);
            let (x, y) = crate::hud::host::with_host(|h| h.camera.camera_offset(player));
            Ok(c.push(f64::from(if axis == 0 { x } else { y })))
        });
    }
}

// ---- sound, screen, input, session ------------------------------------------------

fn register_session(thread: &mut Thread) {
    for name in ["pauseSoundAndMusic", "resumeSoundAndMusic"] {
        global(thread, name, move |c| {
            let sm = call_global(c.thread, "getSoundManager", &[])?;
            call(c.thread, &sm, name, &[])?;
            Ok(0)
        });
    }
    global(thread, "stopSound", |c| {
        let sm = call_global(c.thread, "getSoundManager", &[])?;
        let ui = call(c.thread, &sm, "getUIEmitter", &[])?;
        call(c.thread, &ui, "stopSound", &[c.arg(0)])?;
        Ok(0)
    });
    global(thread, "isSoundPlaying", |c| {
        let sm = call_global(c.thread, "getSoundManager", &[])?;
        let ui = call(c.thread, &sm, "getUIEmitter", &[])?;
        let v = call(c.thread, &ui, "isPlaying", &[c.arg(0)])?;
        Ok(c.push(v.truthy()))
    });
    for (name, by) in [("screenZoomIn", -1), ("screenZoomOut", 1)] {
        global(thread, name, move |c| {
            let core = call_global(c.thread, "getCore", &[])?;
            call(c.thread, &core, "doZoomScroll", &[Value::from(0), Value::from(by)])?;
            Ok(0)
        });
    }
    global(thread, "setShowPausedMessage", |c| {
        let v = bool_arg(c, 0);
        pz_ui::with_ui(|m| m.show_paused_message = v);
        Ok(0)
    });
    global(thread, "takeScreenshot", |c| {
        let core = call_global(c.thread, "getCore", &[])?;
        call(c.thread, &core, "TakeFullScreenshot", &[c.arg(0)])?;
        Ok(0)
    });
    global(thread, "saveGame", |_| {
        crate::bind_game_window::request_save();
        Ok(0)
    });
    // Which local player `getPlayer()` answers.
    global(thread, "setActivePlayer", |c| {
        let i = int_arg(c, 0);
        if (0..4).contains(&i) {
            set_player_instance(player(i as usize));
        }
        Ok(0)
    });
    let control = |thread: &mut Thread, name, set: fn(&mut pz_characters::character::player::CharacterInput, bool)| {
        global(thread, name, move |c| {
            let on = bool_arg(c, 1);
            if let Some(p) = usize::try_from(int_arg(c, 0)).ok().and_then(player) {
                set(&mut p.borrow_mut().player.input, on);
            }
            Ok(0)
        });
    };
    control(thread, "setIgnoreInputsForDirection", |p, on| p.ignore_inputs_for_direction = on);
    control(thread, "setJoypadIgnoreAim", |p, on| p.joypad_ignore_aim = on);
    control(thread, "setJoypadIgnoreAimUntilCentered", |p, on| p.joypad_ignore_aim_until_centered = on);
    global(thread, "doKeyPress", |c| {
        crate::bind_input::set_do_lua_key_pressed(bool_arg(c, 0));
        Ok(0)
    });
    // A challenge from the main menu: its game mode, id and world.
    global(thread, "doChallenge", |c| {
        let t = c.arg(0);
        let field = |c: &mut NativeCall<'_>, name: &str| -> LuaResult<Option<String>> {
            Ok(c.thread.table_get(&t, &Value::str(name))?.as_str().map(str::to_string))
        };
        let (mode, id, world) = (field(c, "gameMode")?, field(c, "id")?, field(c, "world")?);
        let core = crate::bind_core::shared_core();
        let mut core = core.borrow_mut();
        core.set_game_mode_name(mode.as_deref())
            .map_err(|e| pz_kahlua::LuaError::runtime(format!("doChallenge: {e:?}")))?;
        core.last_stand = mode.as_deref() == Some("LastStand");
        core.challenge_id = id;
        core.set_challenge(true);
        if let Some(world) = world {
            core.game_map = world;
        }
        core.game_save_world = crate::bind_misc::random_below(100_000_000).to_string();
        Ok(0)
    });
    // The tutorial from the main menu: its own small map, in place of the
    // one of the last game. The game mode and the save are already set.
    global(thread, "doTutorial", |c| {
        let t = c.arg(0);
        let world = c.thread.table_get(&t, &Value::str("world"))?.as_str().map(str::to_string);
        let core = crate::bind_core::shared_core();
        let mut core = core.borrow_mut();
        core.last_stand = false;
        core.challenge_id = None;
        core.set_challenge(false);
        if let Some(world) = world {
            core.game_map = world;
        }
        Ok(0)
    });
    // The tutorial keeps the camera between these.
    global(thread, "setZoomLevels", |c| {
        let mut levels: Vec<f32> = (0..c.nargs()).filter_map(|i| c.arg(i).as_num()).map(|n| n as f32).filter(|l| *l > 0.0).collect();
        levels.sort_by(|a, b| b.total_cmp(a));
        if !levels.is_empty() {
            crate::bind_core::shared_core().borrow_mut().offscreen_buffer.zoom_levels = Some(levels);
        }
        Ok(0)
    });
    global(thread, "getGameVersion", |c| {
        let core = call_global(c.thread, "getCore", &[])?;
        let v = call(c.thread, &core, "getVersion", &[])?;
        Ok(c.push(v))
    });
    global(thread, "getCurrentSaveName", |c| {
        let core = crate::bind_core::shared_core();
        let name = core.borrow().game_save_world.clone();
        Ok(c.push(Value::str(&name)))
    });
    global(thread, "getGametimeTimestamp", |c| {
        let gt = call_global(c.thread, "getGameTime", &[])?;
        let cal = call(c.thread, &gt, "getCalender", &[])?;
        let ms = call(c.thread, &cal, "getTimeInMillis", &[])?.as_num().unwrap_or(0.0);
        Ok(c.push((ms / 1000.0).trunc()))
    });
    // The clock on the wall of the person playing: "9:05".
    global(thread, "getHourMinute", |c| {
        let cal = call_static(c.thread, "Calendar", "getInstance", &[])?;
        let hour = call(c.thread, &cal, "get", &[Value::from(11)])?.as_num().unwrap_or(0.0) as i32;
        let minute = call(c.thread, &cal, "get", &[Value::from(12)])?.as_num().unwrap_or(0.0) as i32;
        Ok(c.push(format!("{hour}:{minute:02}")))
    });
    // The rate the game aims at: the real one is on the engine's overlay.
    global(thread, "getAverageFPS", |c| {
        let core = crate::bind_core::shared_core();
        let v = core.borrow().performance.lock_fps;
        Ok(c.push(v))
    });
    // Not measured separately: the game's own overlay reads zero.
    for name in ["getCPUTime", "getCPUWait", "getGPUTime", "getGPUWait"] {
        global(thread, name, |c| Ok(c.push(0)));
    }
    for name in ["getStreamModeActive", "getRemotePlayModeActive", "isFloatingGamepadTextInputVisible"] {
        global(thread, name, |c| Ok(c.push(false)));
    }
    global(thread, "getOnlineUsername", |c| Ok(c.push(Value::str(""))));
    global(thread, "getLoosingXpValue", |c| Ok(c.push(10)));
    global(thread, "renderIsoLine", |c| {
        // The same line without its thickness (argument 6).
        let mut args: Vec<Value> = (0..6).map(|i| c.arg(i)).collect();
        args.extend((7..11).map(|i| c.arg(i)));
        call_global(c.thread, "renderLine", &args)?;
        Ok(0)
    });
}

// ---- small language helpers ----------------------------------------------------------

/// A random (version 4) UUID.
fn random_uuid() -> String {
    let mut b = [0u8; 16];
    for x in &mut b {
        *x = crate::bind_misc::random_below(256) as u8;
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn register_helpers(thread: &mut Thread) {
    global(thread, "getRandomUUID", |c| Ok(c.push(random_uuid())));
    global(thread, "lineSeparator", |c| Ok(c.push(if cfg!(windows) { "\r\n" } else { "\n" })));
    global(thread, "toInt", |c| Ok(c.push(f64::from(num_arg(c, 0) as i32))));
    // Whether the object's own class (not a parent) has that simple name.
    global(thread, "istype", |c| {
        let v = c.arg(0);
        let name = call_global(c.thread, "getClassSimpleName", &[v.clone()])?;
        let same = !v.is_nil() && name.as_str() == str_arg(c, 1).as_deref();
        Ok(c.push(same))
    });
    // `java.lang.String.replaceAll`.
    global(thread, "replaceWith", |c| {
        let (s, pattern, by) = (text(c, 0), text(c, 1), text(c, 2));
        let out = regex::Regex::new(&pattern)
            .map(|re| re.replace_all(&s, by.as_str()).into_owned())
            .map_err(|e| pz_kahlua::LuaError::runtime(format!("replaceWith: {e}")))?;
        Ok(c.push(out))
    });
    global(thread, "javaListRemoveAt", |c| {
        let v = call(c.thread, &c.arg(0), "remove", &[c.arg(1)])?;
        Ok(c.push(v))
    });
    global(thread, "debugLuaTable", |c| {
        fn walk(t: &mut Thread, v: &Value, depth: usize, left: usize) {
            let Value::Table(tab) = v else { return };
            for (k, val) in tab.entries() {
                (t.out)(&format!("{}{} : {}", "  ".repeat(depth), show(&k), show(&val)));
                if left > 0 {
                    walk(t, &val, depth + 1, left - 1);
                }
            }
        }
        fn show(v: &Value) -> String {
            match v {
                Value::Str(s) => s.to_string(),
                Value::Num(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                v => v.type_name().to_string(),
            }
        }
        let depth = if c.nargs() > 1 { int_arg(c, 1).clamp(0, 8) as usize } else { 0 };
        let v = c.arg(0);
        walk(c.thread, &v, 0, depth);
        Ok(0)
    });
    // An item transfer the server would confirm: singleplayer has none
    // pending, so it is always done and never refused.
    for (name, v) in [
        ("isItemTransactionDone", true),
        ("isItemTransactionRejected", false),
        ("isActionDone", true),
        ("isActionRejected", false),
    ] {
        global(thread, name, move |c| Ok(c.push(v)));
    }
    for name in ["getItemTransactionDuration", "getActionDuration", "startFishingAction"] {
        global(thread, name, |c| Ok(c.push(0)));
    }
    global(thread, "getPickedUpFish", |c| Ok(c.push(Value::Nil)));
    // Packets to a server, and switches of the original's debugger.
    for name in [
        "replaceItemInContainer",
        "syncItemModData",
        "sendItemsInContainer",
        "sendVisual",
        "sendAttachedItem",
        "sendAddObjectToMap",
        "sendForageSpot",
        "sendForagePool",
        "sendForageRequestZone",
        "sendIconFound",
        "sendCorpse",
        "sendPlayerEffects",
        "sendPlayerNutrition",
        "sendPlayerStat",
        "sendRequestInventory",
        "SyncXp",
        "addVariableToSyncList",
        "setProgressBarValue",
        "getServerModData",
        "invalidateLighting",
        "configureLighting",
        "updateFire",
        "sendHitPlayer",
        "sendHitVehicle",
        "sendHitZombie",
        "breakpoint",
        "setPlayerMouse",
        "revertToKeyboardAndMouseFromMainMenu",
        "activateJoypadOnSteamDeck",
    ] {
        global(thread, name, |_| Ok(0));
    }
}

// ---- files ---------------------------------------------------------------------------

/// The names of the files (not folders) of a directory, sorted.
fn file_names(dir: &std::path::Path) -> Vec<Value> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.iter().map(|n| Value::str(n)).collect()
}

fn outside(path: &str) -> bool {
    path.split(['/', '\\']).any(|p| p == "..") || std::path::Path::new(path).is_absolute()
}

fn register_files(mgr: &mut LuaManager) {
    let fs = mgr.fs.clone();
    let thread = &mut mgr.thread;
    let f = fs.clone();
    global(thread, "listFilesInZomboidLuaDirectory", move |c| {
        let dir = text(c, 0);
        let list = if outside(&dir) {
            Vec::new()
        } else {
            file_names(&f.borrow().cache_dir().join("Lua").join(dir))
        };
        Ok(c.push(Value::Object(Rc::new(JavaList::new(list)))))
    });
    let f = fs.clone();
    global(thread, "listFilesInModDirectory", move |c| {
        let (id, dir) = (text(c, 0), text(c, 1));
        let root = f.borrow_mut().mod_dir(&id).map(std::path::PathBuf::from);
        let list = match root {
            Some(root) if !outside(&dir) => file_names(&root.join(dir)),
            _ => Vec::new(),
        };
        Ok(c.push(Value::Object(Rc::new(JavaList::new(list)))))
    });
    let f = fs.clone();
    global(thread, "spawnpointsExistsForMod", move |c| {
        let (id, map) = (text(c, 0), text(c, 1));
        let root = f.borrow_mut().mod_dir(&id).map(std::path::PathBuf::from);
        let there = root.is_some_and(|r| {
            !outside(&map)
                && ["", "42", "common"]
                    .iter()
                    .any(|v| r.join(v).join("media/maps").join(&map).join("spawnpoints.lua").is_file())
        });
        Ok(c.push(there))
    });
    // The folders of `media/maps`.
    global(thread, "getMapDirectoryTable", move |c| {
        let dir = fs.borrow().base.join("media/maps");
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        let t = TableRef::new();
        for (i, n) in names.iter().enumerate() {
            t.rawset(Value::from(i as i32 + 1), Value::str(n));
        }
        Ok(c.push(Value::Table(t)))
    });
}

pub fn register(mgr: &mut LuaManager) {
    let thread = &mut mgr.thread;
    register_commands(thread);
    register_items(thread);
    register_world(thread);
    register_session(thread);
    register_helpers(thread);
    register_files(mgr);
}

#[cfg(test)]
#[path = "bind_everyday_globals/tests.rs"]
mod tests;
