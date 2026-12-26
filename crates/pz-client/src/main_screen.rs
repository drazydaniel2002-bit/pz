//! Boot sequence and `MainScreenState` frame loop.

use pz_lua_api::LuaManager;
use pz_ui::UIManager;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use std::rc::Rc;


/// `GameWindow.init` + `MainScreenState.enter`, then `frames` iterations
/// of `MainScreenState.update`/`render`.
pub fn run_headless(game_dir: &Path, cache_dir: &Path, frames: u32) -> Result<(), String> {
    let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(game_dir)));
    // Never fall back to the original game's ~/Zomboid.
    fs.borrow_mut().set_cache_dir(cache_dir);
    pz_lua_api::bind_core::shared_core().borrow_mut().set_cache_dir(cache_dir);
    let errors: Rc<RefCell<BTreeMap<String, usize>>> = Rc::default();
    // GameWindow.init: "Loading Mods", then the UI texture packs and lookup.
    let mods_enabled = pz_lua_api::bind_core::shared_core().borrow().get_option_mods_enabled();
    pz_engine::boot::load_default_mods(&mut fs.borrow_mut(), mods_enabled);
    pz_lua_api::bind_render::textures()
        .borrow_mut()
        .load_ui_packs(&fs.borrow());
    pz_engine::boot::load_scripts(game_dir, &fs)?;
    let mut mgr = LuaManager::init(fs).map_err(|e| format!("LuaManager.init failed: {e}"))?;
    let e2 = errors.clone();
    mgr.thread.log = Box::new(move |s| {
        let first = s.lines().next().unwrap_or("").to_string();
        *e2.borrow_mut().entry(first).or_default() += 1;
    });
    mgr.thread.out = Box::new(|s| println!("LOG  : {s}"));
    // GameWindow.init: Translator.loadFiles and TextManager.Init.
    {
        let core = pz_lua_api::bind_core::shared_core();
        let fs = mgr.fs.borrow();
        pz_lua_api::bind_text::boot(&fs, &core.borrow())
            .map_err(|e| format!("text init failed: {e}"))?;
    }
    pz_lua_api::hud::init_ui(&mut mgr.thread);
    mgr.load_all_client();
    let load_failures = mgr.loader.borrow().errors.len();
    mgr.thread.log = Box::new(|s| eprintln!("LUAERR: {s}"));
    mgr.thread.on_missing_global = Some(Box::new(|n| eprintln!("MISSING-GLOBAL: {n}")));
    mgr.thread.on_missing_member = Some(Box::new(|c, k| {
        eprintln!("MISSING-MEMBER: {c}.{k}");
        None
    }));
    if std::env::var_os("PZ_AUTOSTUB").is_some() {
        // Discovery aid: unknown globals resolve to a chainable stub.
        let src = r#"
            local seen = {}
            local stubmt = {}
            local function mk(path) local s = setmetatable({__stubpath = path}, stubmt) return s end
            stubmt.__index = function(t, k) if k == "__stubpath" then return nil end local p = rawget(t, "__stubpath") .. "." .. tostring(k) if not seen[p] then seen[p] = true print("STUB " .. p) end return mk(p) end
            stubmt.__call = function(t, ...) return mk(rawget(t, "__stubpath") .. "()") end
            setmetatable(_G, {__index = function(t, k) if type(k) == "string" and k:sub(1,1):match("[A-Za-z]") then local p = k if not seen[p] then seen[p] = true print("STUB " .. p) end return mk(p) end end})
        "#;
        let f = pz_kahlua::stdlib::load_string(src, Some("autostub"), mgr.thread.globals().clone()).unwrap();
        mgr.thread.call(&f, &[]).unwrap();
    }
    mgr.trigger_event("OnGameBoot", &[]);
    // MainScreenState.enter
    mgr.trigger_event("OnMainMenuEnter", &[]);
    // Development harness, as for `--png`: `PZ_HEADLESS_LUA=<file>` runs a
    // Lua file before the frames (e.g. to open a screen).
    if let Some(path) = std::env::var_os("PZ_HEADLESS_LUA") {
        let src = std::fs::read_to_string(&path).map_err(|e| format!("PZ_HEADLESS_LUA: {e}"))?;
        let f = pz_kahlua::stdlib::load_string(&src, Some("headless"), mgr.thread.globals().clone())
            .map_err(|e| format!("PZ_HEADLESS_LUA: {e:?}"))?;
        if let Err((e, tr)) = mgr.thread.pcall(&f, &[]) {
            eprintln!("PZ_HEADLESS_LUA: {e:?}\n{tr}");
        }
    }
    for _ in 0..frames {
        // MainScreenState.update
        mgr.trigger_event("OnFETick", &[0.0.into()]);
        // UIManager.update starts with UITransition.UpdateAll().
        pz_lua_api::bind_misc::ui_transition_update_all();
        UIManager::update(&mut mgr.thread)
            .map_err(|error| format!("UIManager.update: {error:?}"))?;
        // MainScreenState.render
        UIManager::render(&mut mgr.thread);
    }
    let (n_ui, n_cmds) = pz_ui::with_ui(|m| (m.ui.len(), m.sprite.cmds.len()));
    println!("script files failing at load: {load_failures}");
    println!("UI elements: {n_ui}, draw commands last frame: {n_cmds}");
    let mut errs: Vec<_> = errors.borrow().clone().into_iter().collect();
    errs.sort_by_key(|e| std::cmp::Reverse(e.1));
    println!("distinct Lua errors: {}", errs.len());
    for (e, n) in errs.iter().take(100000) {
        println!("{n:5}  {e}");
    }
    Ok(())
}
