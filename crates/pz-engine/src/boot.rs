//! Pieces of `GameWindow.init` shared by every client mode.

mod debug_catalog;

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use pz_core::core::GameVersion;

thread_local! {
    // Attribute's actual class-static registry survives menu/script reloads.
    // AttributeFactory's instance-pool reset is a separate native operation.
    static ATTRIBUTE_TYPES: RefCell<Option<pz_entity::AttributeTypes>> = const { RefCell::new(None) };
}

fn native_attribute_types(jar: &pz_classfile::Jar) -> Result<pz_entity::AttributeTypes, String> {
    if let Some(types) = ATTRIBUTE_TYPES.with(|slot| slot.borrow().clone()) {
        return Ok(types);
    }
    let types = pz_entity::AttributeTypes::from_jar(jar)
        .map_err(|error| format!("attribute registry: {error}"))?;
    ATTRIBUTE_TYPES.with(|slot| *slot.borrow_mut() = Some(types.clone()));
    Ok(types)
}

/// The development game entry skips `MainScreen.create`, which normally
/// runs `MainOptions.loadKeys` before a game can start. Run that same Lua
/// loader so defaults, the user's saved bindings and keyboard layout are
/// applied before the first gameplay input snapshot.
pub fn load_key_bindings(lua: &mut pz_lua_api::LuaManager) -> Result<(), String> {
    let options = lua.thread.globals().get_str("MainOptions");
    let options = options
        .as_table()
        .ok_or("MainOptions is unavailable while loading key bindings")?;
    let load = options.get_str("loadKeys");
    if load.is_nil() {
        return Err("MainOptions.loadKeys is unavailable while loading key bindings".into());
    }
    lua.thread
        .pcall(&load, &[])
        .map(|_| ())
        .map_err(|(error, trace)| format!("MainOptions.loadKeys: {error:?}\n{trace}"))
}

/// The release `GameWindow.init` resets the default mod list for.
const MODS_RESET_RELEASE: &str = "42_00";

/// The texture packs of Build 42.22, by how their names start.
const KNOWN_PACKS: [&str; 14] = [
    "UI", "UI2", "IconsMoveables", "RadioIcons", "ApComUI", "Mechanics", "WeatherFx", "Erosion", "Overlays", "Tiles",
    "JumboTrees", "B42ChunkCaching", "Clock", "Characters",
];

/// The packs of a newer build: those in its folder that the engine does not
/// know and its `GameWindow` names. Tiles (`true`) say which size they are.
pub(crate) fn new_packs(fs: &pz_fs::GameFs, tiles: bool) -> Vec<String> {
    use pz_classfile::class::Constant;
    let unknown: Vec<String> = std::fs::read_dir(fs.base.join("media/texturepacks"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".pack")?.to_string()))
        .filter(|name| !KNOWN_PACKS.iter().any(|known| name.starts_with(known)))
        .filter(|name| !name.contains("1x") && name.contains("2x") == tiles)
        .collect();
    if unknown.is_empty() {
        return unknown;
    }
    let named: Vec<String> = pz_classfile::Jar::open(fs.base.join("projectzomboid.jar"))
        .and_then(|jar| pz_classfile::load_class(&jar, "zombie/GameWindow"))
        .map(|class| {
            let texts = class.pool.iter().filter_map(|c| match c {
                Constant::String(text) => class.utf8(*text).ok(),
                _ => None,
            });
            // Where a piece of text goes, `javac` leaves a mark.
            texts.map(|text| text.replace('\u{1}', "")).collect()
        })
        .unwrap_or_default();
    // The size may be put after the name when it is loaded.
    let stem = |name: &str| name.split("2x").next().unwrap_or(name).to_string();
    let (new, unused): (Vec<String>, Vec<String>) =
        unknown.into_iter().partition(|name| named.contains(name) || named.contains(&stem(name)));
    println!("texture packs: new {new:?}, not used {unused:?}");
    new
}

/// `GameWindow.init`'s UI texture packs, and those of a newer build.
pub fn load_ui_packs(fs: &pz_fs::GameFs) {
    let textures = pz_lua_api::bind_render::textures();
    let mut tm = textures.borrow_mut();
    tm.load_ui_packs(fs);
    let new = new_packs(fs, false);
    for name in &new {
        tm.load_texture_pack(fs, name, pz_render::flags::FILTER_MAG_NEAREST, None);
    }
    if !new.is_empty() {
        tm.set_texture_pack_lookup(fs.mod_ids());
    }
}

/// The version the installed game says it is, and its patch number.
fn installed_version(jar: &pz_classfile::Jar) -> Option<(GameVersion, i32)> {
    use pz_classfile::Value;
    let version = "zombie/core/GameVersion";
    let args = pz_classfile::constructed_field(jar, "zombie/core/Core", "gameVersion", version).ok()??;
    let number = |i: usize| match args.get(i) {
        Some(Value::Int(n)) => i32::try_from(*n).ok().filter(|n| (0..=999).contains(n)),
        _ => None,
    };
    let suffix = args.last().and_then(Value::as_str).unwrap_or_default();
    // Only since Build 42.23 is the patch one of them.
    Some((GameVersion::new(number(0)?, number(1)?, suffix), number(2).unwrap_or(0)))
}

/// Which mods are for this game, which of their folders, and what the menu
/// says it is, all go by the version of the installed game.
fn install_game_version(fs: &mut pz_fs::GameFs) {
    let core = pz_lua_api::bind_core::shared_core();
    let found = pz_classfile::Jar::open(fs.base.join("projectzomboid.jar")).ok().and_then(|jar| installed_version(&jar));
    if let Some((version, patch)) = found {
        core.borrow_mut().set_installed_version(version, patch);
    }
    let version = core.borrow().get_game_version();
    println!("game version: {}", core.borrow().get_game_and_build_version());
    if let Ok(version) = pz_fs::GameVersion::new(version.major, version.minor, &version.suffix) {
        fs.game_version = version;
    }
}

/// `GameWindow.init`'s "Loading Mods" step (and `IngameState.exit`'s):
/// `resetDefaultModsForNewRelease("42_00")`, then `loadMods("default")`,
/// which reads `mods/default.txt` and loads its mods only when Core's mods
/// option is on, then `loadModPackFiles()`. Lua/data mods only.
pub fn load_default_mods(fs: &mut pz_fs::GameFs, mods_enabled: bool) {
    install_game_version(fs);
    if let Err(e) = pz_lua_api::bind_mods::reset_default_mods_for_new_release(fs, MODS_RESET_RELEASE) {
        eprintln!("resetDefaultModsForNewRelease: {e:?}");
    }
    if mods_enabled {
        let ids = pz_lua_api::bind_mods::read_default(fs);
        fs.load_mods(&ids);
    }
    load_mod_pack_files(fs);
}

/// `ZomboidFileSystem.loadModPackFiles()`: each loaded mod's texture packs
/// through `GameWindow.LoadTexturePack(name, flags, modID)`, then
/// `setTexturePackLookup()`. A pack file the texture manager already
/// holds is not loaded again (the original's `loadedPacks` outlives the
/// file-system resets that build a fresh `GameFs` here).
pub fn load_mod_pack_files(fs: &mut pz_fs::GameFs) {
    let packs = fs.mod_pack_files();
    let textures = pz_lua_api::bind_render::textures();
    let mut tm = textures.borrow_mut();
    for (name, flags, mod_id) in packs {
        let file = fs.get_string(&format!("media/texturepacks/{name}.pack"));
        if tm.packs.iter().any(|p| p.file_name == file) {
            continue;
        }
        tm.load_texture_pack(fs, &name, flags, Some(&mod_id));
    }
    tm.set_texture_pack_lookup(fs.mod_ids());
}

/// The mod folders `ScriptManager.Load` reads after the game's scripts:
/// each loaded mod with available details, its common then version dir.
pub fn mod_script_dirs(fs: &mut pz_fs::GameFs) -> Vec<pz_scripts::ModScriptDirs> {
    let ids = fs.mod_ids().to_vec();
    ids.into_iter()
        .filter_map(|id| {
            let dir = fs.available_mod_dir(&id)?;
            let info = fs.mod_info(&dir)?;
            Some(pz_scripts::ModScriptDirs {
                id,
                common_dir: Some(info.common_dir.clone().into()),
                version_dir: Some(info.version_dir.clone().into()),
            })
        })
        .collect()
}

/// Load the Core API before reading options or registering Lua methods.
pub(crate) fn install_game_mode_class(jar: &pz_classfile::Jar, core: &mut pz_core::core::Core)
    -> Result<Option<pz_scripts::native_game_modes::NativeGameModeStaticsRef>, String>
{
    let class = pz_classfile::load_class(jar, "zombie/core/Core")
        .map_err(|e| format!("read Core game mode signature: {e}"))?;
    match class.method("getGameMode").map(|method| method.descriptor.as_str()) {
        Some("()Ljava/lang/String;") if core.uses_named_game_mode() => Ok(None),
        Some("()Ljava/lang/String;") => Err("cannot switch the running Core to a different game mode type".into()),
        Some("()Lzombie/core/GameMode;") => {
            let modes = pz_scripts::native_game_modes::native_game_mode_statics(jar)
                .map_err(|e| format!("native game mode statics: {e}"))?;
            core.install_game_mode_statics(modes.clone())
                .map_err(|e| format!("install native game mode statics: {e}"))?;
            Ok(Some(modes))
        }
        other => Err(format!("unsupported Core.getGameMode signature: {other:?}")),
    }
}

/// The `Registries` bootstrap, `PerkFactory.init()`,
/// `ScriptManager.instance.Load()` and the clothing loads after it
/// (`ClothingDecals`, `BeardStyles`, `HairStyles`, `OutfitManager`,
/// `VoiceStyles`, with `ModelManager`'s `PopTemplateManager.init`) of
/// `GameWindow.initShared`, shared with the Lua API; then the `ClothingItem`
/// assets item visuals read, with the loaded mods' script folders.
/// TODO: `CustomPerks`.
pub fn load_scripts(game_dir: &Path, fs: &Rc<RefCell<pz_fs::GameFs>>) -> Result<(), String> {
    load_session_scripts(game_dir, fs, true)
}

fn load_session_scripts(game_dir: &Path, fs: &Rc<RefCell<pz_fs::GameFs>>, initial_boot: bool) -> Result<(), String> {
    // Same real asset owner before any Item.DoParam. The immutable load
    // scope permits nested provider reads; population gets a later mut scope.
    pz_lua_api::bind_render::install_texture_capture(fs.clone());
    let jar=pz_classfile::Jar::open(game_dir.join("projectzomboid.jar"))
        .map_err(|error|format!("native item key registry jar: {error}"))?;
    if initial_boot { debug_catalog::install(&jar, fs.borrow().cache_dir())?; }
    let native_keys=pz_scripts::native_item_keys::native_item_key_statics(&jar)
        .map_err(|error|format!("native item key statics: {error}"))?;
    let modes = install_game_mode_class(&jar, &mut pz_lua_api::bind_core::shared_core().borrow_mut())?;
    let sm = match modes {
        Some(modes) => pz_scripts::ScriptManager::with_native_key_statics(&native_keys, &modes),
        None => pz_scripts::ScriptManager::with_native_item_key_statics(&native_keys),
    };
    sm.load_builtin_registries(&game_dir.join("projectzomboid.jar"))
        .map_err(|e| format!("built-in registries: {e}"))?;
    let mut chars = pz_characters::Characters::default();
    {
        let tables = sm.builtin_tables.borrow();
        chars.perks = pz_characters::PerkFactory::from_tables(&tables)
            .map_err(|e| format!("PerkFactory.Perks: {e}"))?;
        chars
            .perks
            .init(&tables, &pz_characters::Characters::translate)
            .map_err(|e| format!("PerkFactory.init: {e}"))?;
        chars.sim = pz_characters::SimStatics::from_tables(&tables)
            .map_err(|e| format!("character statics: {e}"))?;
    }
    pz_lua_api::bind_characters::install_characters(Rc::new(RefCell::new(chars)));
    let attributes = native_attribute_types(&jar)?;
    pz_lua_api::attribute_templates::install(attributes.clone());
    let mods = {
        let mut fs = fs.try_borrow_mut().map_err(|_| "script mod file system is borrowed")?;
        mod_script_dirs(&mut fs)
    };
    let loaded = {
        let fs = fs.try_borrow().map_err(|_| "script texture file system is borrowed")?;
        sm.load_with_textures(&fs, &mods)
    };
    pz_lua_api::attribute_templates::flush_notices()
        .map_err(|error| format!("attribute template diagnostics: {error:?}"))?;
    loaded.map_err(|e| format!("ScriptManager.Load failed: {e}"))?;
    // The entity registries items' factory components (`FluidContainer`)
    // resolve against.
    let entity = Some(pz_entity::BasicContext {
        attributes,
        fluids: Some(pz_entity::FluidRegistry::from_scripts(&jar, &sm)
            .map_err(|error| format!("item fluid registry: {error}"))?),
        ..Default::default()
    });
    pz_lua_api::bind_registry::install_script_manager(Rc::new(sm));
    let mut pop = pz_characters::population::Population::default();
    {
        let mut fs = fs.try_borrow_mut().map_err(|_| "population file system is borrowed")?;
        pop.init(&mut fs);
    }
    pz_lua_api::bind_appearance::install_population(Rc::new(RefCell::new(pop)));
    // The `ClothingItem` assets item visuals read (`instanceItem`).
    let assets = pz_inventory::ItemAssets::load(game_dir)
        .map_err(|e| eprintln!("item assets: {e}"))
        .ok();
    pz_lua_api::bind_items::install_item_runtime(assets, entity);
    crate::designation::install_actual_designation_classes()
        .map_err(|error| format!("designation class statics: {error:?}"))?;
    crate::sound::scripts_loaded();
    Ok(())
}

/// `IngameState.exit` rebuilds the menu's script/Lua environment before
/// `MainScreenState.enter`. Dictionary ids belong to the discarded world;
/// fresh item/entity definitions start unregistered, retaining the normal
/// write-once `set_registry_id` contract.
/// On failure the caller must stop: shared hosts may already be retired.
pub fn reload_main_menu_environment(
    lua: &mut pz_lua_api::LuaManager,
    launch: &crate::game_window::Launch,
) -> Result<(), String> {
    let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&launch.game_dir)));
    fs.borrow_mut().set_cache_dir(&launch.cache_dir);
    // IngameState.exit: `Core.optionModsEnabled = true`, then
    // `loadMods("default")` and `loadModPackFiles()`.
    pz_lua_api::bind_core::shared_core().borrow_mut().set_option_mods_enabled(true);
    load_default_mods(&mut fs.borrow_mut(), true);
    // Read the installation before retiring the current Lua/UI owners.
    // Later failures retain the LuaManager value but cannot roll back
    // every shared host registry changed during initialization.
    load_session_scripts(&launch.game_dir, &fs, false)?;
    replace_menu_environment(lua, fs, |fresh| {
        pz_lua_api::bind_text::boot(
            &fresh.fs.borrow(),
            &pz_lua_api::bind_core::shared_core().borrow(),
        )
        .map_err(|e| format!("text init: {e}"))?;
        pz_lua_api::hud::init_ui(&mut fresh.thread);
        fresh.load_all_client();
        fresh.trigger_event("OnGameBoot", &[]);
        Ok(())
    })
}

/// Keep the old LuaManager value until initialization succeeds. Shared
/// session bindings are reset first; this is not a transactional rollback.
/// The initializer is also used by synthetic
/// lifecycle tests, which provide authored Lua rather than game assets.
fn replace_menu_environment(
    lua: &mut pz_lua_api::LuaManager,
    fs: Rc<RefCell<pz_fs::GameFs>>,
    initialize: impl FnOnce(&mut pz_lua_api::LuaManager) -> Result<(), String>,
) -> Result<(), String> {
    pz_lua_api::session_reset::reset_session_bindings();
    let mut fresh =
        pz_lua_api::LuaManager::init(fs).map_err(|e| format!("LuaManager.init: {e}"))?;
    initialize(&mut fresh)?;
    *lua = fresh;
    Ok(())
}

#[cfg(test)]
mod session_reset_tests {
    use super::*;
    use pz_inventory::dictionary::{DictionaryInfo, WorldDictionary};
    use pz_kahlua::{stdlib, Value};
    use pz_lua_api::LuaManager;
    use pz_scripts::{ScriptLoadMode, ScriptManager, ScriptType};

    fn eval(lua: &mut LuaManager, source: &str) {
        let function = stdlib::load_string(
            source,
            Some("menu-reset-fixture"),
            lua.thread.globals().clone(),
        )
        .unwrap();
        lua.thread.call(&function, &[]).unwrap();
    }

    fn scripts(sm: &ScriptManager) {
        sm.parse_script(
            ScriptLoadMode::Init,
            "module Example { item Pebble { Weight = 1, } entity Bench { } }",
        )
        .unwrap();
        let module = sm.get_module("Example").unwrap();
        for kind in [ScriptType::Item, ScriptType::Entity] {
            module.bucket(kind).load_scripts(sm, ScriptLoadMode::Init);
        }
    }

    fn temp_dir() -> std::path::PathBuf {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "pz-rs-menu-reset-{}-{stamp}-{number}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        path
    }

    /// The fake `GameWindow` loads `Emblems` and `Rungs` in both sizes.
    #[test]
    fn the_texture_packs_of_a_newer_build_are_found() {
        let game = temp_dir();
        let jar = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip");
        std::fs::copy(jar, game.join("projectzomboid.jar")).unwrap();
        let packs = game.join("media/texturepacks");
        std::fs::create_dir_all(&packs).unwrap();
        for name in ["UI", "Tiles2x", "Emblems", "Rungs1x", "Rungs2x", "Forgotten", "Forgotten2x"] {
            std::fs::write(packs.join(format!("{name}.pack")), b"").unwrap();
        }
        let fs = pz_fs::GameFs::new(&game);
        assert_eq!(new_packs(&fs, false), ["Emblems"]);
        assert_eq!(new_packs(&fs, true), ["Rungs2x"]);
        std::fs::remove_dir_all(game).unwrap();
    }

    /// `tests/juego-falso` says it is 42.230.7: a mod made for 42.229 has
    /// its folder for it, and the one for 42.231 is not for this game yet.
    #[test]
    fn the_game_is_the_version_that_is_installed() {
        let game = temp_dir();
        let jar = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip");
        std::fs::copy(jar, game.join("projectzomboid.jar")).unwrap();
        for folder in ["42.0", "42.229", "42.231"] {
            std::fs::create_dir_all(game.join("mod").join(folder)).unwrap();
        }
        let mut fs = pz_fs::GameFs::new(&game);
        fs.set_cache_dir(game.join("user"));
        load_default_mods(&mut fs, false);
        assert_eq!(fs.game_version.to_string(), "42.230 fake");
        assert_eq!(fs.mod_version_dir_name(&game.join("mod").to_string_lossy()), "42.229");
        let core = pz_lua_api::bind_core::shared_core();
        assert_eq!(core.borrow().get_game_and_build_version(), "42.230 fake.7");
        std::fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn menu_reset_reloads_definitions_and_isolates_lua_ui_and_world_dictionary_ids() {
        let game = temp_dir();
        let scripts_dir = game.join("media/lua/client");
        std::fs::create_dir_all(&scripts_dir).unwrap();
        std::fs::write(
            scripts_dir.join("menu.lua"),
            r#"
            newBootCount = 0
            newMenuCount = 0
            menuObservedBootCount = -1
            Events.OnGameBoot.Add(function() newBootCount = newBootCount + 1 end)
            Events.OnMainMenuEnter.Add(function()
                menuObservedBootCount = newBootCount
                newMenuCount = newMenuCount + 1
            end)
        "#,
        )
        .unwrap();
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&game)));
        let sm = Rc::new(ScriptManager::new());
        scripts(&sm);
        pz_lua_api::bind_registry::install_script_manager(sm.clone());
        let mut lua = LuaManager::init(fs.clone()).unwrap();
        eval(
            &mut lua,
            r#"
            legacyMarker = {}
            legacyBootCount = 0
            legacyMenuCount = 0
            Events.OnGameBoot.Add(function() legacyBootCount = legacyBootCount + 1 end)
            Events.OnMainMenuEnter.Add(function() legacyMenuCount = legacyMenuCount + 1 end)
        "#,
        );
        let old_globals = lua.thread.globals().clone();
        pz_ui::with_ui(|m| {
            m.ui.push(pz_ui::UIElement::new(Some(old_globals.clone())));
            m.to_add.push(pz_ui::UIElement::new(None));
        });
        let first_world = game.join("world-a");
        let first = crate::world_dictionary::init(&first_world, false, true, &sm, &[])
            .unwrap()
            .unwrap();
        assert_eq!(first.item_id("Example.Pebble"), Some(0));
        let old_item = pz_scripts::objects::items::get_all_items(&sm)
            .pop()
            .unwrap();
        assert_eq!(old_item.borrow().entity.registry_id(), 0);
        assert!(
            old_item.borrow_mut().entity.set_registry_id(7).is_err(),
            "the setter remains write-once"
        );

        // The original keeps ScriptManager.instance but discards all its
        // definitions during exit, then loads fresh ones for the menu.
        sm.reset();
        scripts(&sm);
        replace_menu_environment(&mut lua, fs, |fresh| {
            fresh.load_all_client();
            fresh.trigger_event("OnGameBoot", &[]);
            Ok(())
        })
        .unwrap();
        assert!(Rc::ptr_eq(
            &sm,
            &pz_lua_api::bind_registry::shared_script_manager()
        ));
        assert!(!Value::Table(old_globals.clone())
            .raw_equals(&Value::Table(lua.thread.globals().clone())));
        assert!(lua.thread.globals().get_str("legacyMarker").is_nil());
        assert_eq!(old_globals.get_str("legacyBootCount").as_num(), Some(0.0));
        assert!(pz_ui::with_ui(|m| m.ui.is_empty() && m.to_add.is_empty()));
        // UI-triggered events must also target the fresh EventManager.
        pz_ui::UIManager::trigger(&mut lua.thread, "OnMainMenuEnter", &[]);
        assert_eq!(
            lua.thread.globals().get_str("newBootCount").as_num(),
            Some(1.0)
        );
        assert_eq!(
            lua.thread.globals().get_str("newMenuCount").as_num(),
            Some(1.0)
        );
        assert_eq!(
            lua.thread
                .globals()
                .get_str("menuObservedBootCount")
                .as_num(),
            Some(1.0)
        );
        assert_eq!(old_globals.get_str("legacyMenuCount").as_num(), Some(0.0));
        let new_item = pz_scripts::objects::items::get_all_items(&sm)
            .pop()
            .unwrap();
        assert!(!Rc::ptr_eq(&old_item, &new_item));
        assert_eq!(new_item.borrow().entity.registry_id(), -1);

        let second_world = game.join("world-b");
        std::fs::create_dir(&second_world).unwrap();
        let mut second = WorldDictionary::new();
        second.items.insert(
            7,
            DictionaryInfo {
                registry_id: 7,
                module_name: "Example".into(),
                name: "Pebble".into(),
                full_type: "Example.Pebble".into(),
                mod_id: "pz-vanilla".into(),
                is_modded: false,
                exists_as_vanilla: true,
                obsolete: false,
                removed: false,
                mod_overrides: None,
            },
        );
        second.next_info_id = 8;
        std::fs::write(
            second_world.join("WorldDictionary.bin"),
            second.save().unwrap(),
        )
        .unwrap();
        let loaded = crate::world_dictionary::init(&second_world, false, false, &sm, &[])
            .unwrap()
            .unwrap();
        assert_eq!(loaded.item_id("Example.Pebble"), Some(7));
        assert_eq!(new_item.borrow().entity.registry_id(), 7);
        assert_eq!(old_item.borrow().entity.registry_id(), 0);
        std::fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn missing_installation_keeps_existing_lua_environment() {
        let game = temp_dir();
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&game)));
        let mut lua = LuaManager::init(fs).unwrap();
        eval(&mut lua, "oldEnvironment = 42");
        let launch = crate::game_window::Launch {
            game_dir: game.clone(),
            cache_dir: game.clone(),
            start: Default::default(),
        };
        assert!(reload_main_menu_environment(&mut lua, &launch).is_err());
        assert_eq!(
            lua.thread.globals().get_str("oldEnvironment").as_num(),
            Some(42.0)
        );
        std::fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn late_menu_initialization_failure_stops_before_entering_old_main_menu() {
        use crate::game_state::{state, GameState, GameStateMachine, StateCx, StateRef};
        use std::cell::Cell;

        struct FailingMenuRebuild {
            fs: Rc<RefCell<pz_fs::GameFs>>,
            initializer_called: Rc<Cell<bool>>,
        }

        impl GameState for FailingMenuRebuild {
            fn class_name(&self) -> &'static str {
                "fixture.FailingMenuRebuild"
            }

            fn exit(&mut self, cx: &mut StateCx<'_>) {
                crate::ingame::rebuild_main_menu_with(cx, |lua, _| {
                    replace_menu_environment(lua, self.fs.clone(), |fresh| {
                        self.initializer_called.set(true);
                        assert!(fresh.thread.globals().get_str("oldEnvironment").is_nil());
                        Err("forced late initializer failure".into())
                    })
                });
            }

            fn redirect_state(&mut self, _cx: &mut StateCx<'_>) -> Option<StateRef> {
                Some(state(crate::main_screen::MainScreenState::default()))
            }
        }

        let game = temp_dir();
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&game)));
        let mut lua = LuaManager::init(fs.clone()).unwrap();
        eval(&mut lua, r#"
            oldEnvironment = 42
            oldMainMenuCount = 0
            Events.OnMainMenuEnter.Add(function() oldMainMenuCount = oldMainMenuCount + 1 end)
        "#);
        let old_globals = lua.thread.globals().clone();
        pz_ui::with_ui(|ui| ui.ui.push(pz_ui::UIElement::new(Some(old_globals.clone()))));
        let initializer_called = Rc::new(Cell::new(false));
        let mut machine = GameStateMachine::default();
        machine.states.push(state(FailingMenuRebuild { fs, initializer_called: initializer_called.clone() }));
        let launch = crate::game_window::Launch { game_dir: game.clone(), cache_dir: game.clone(), start: Default::default() };
        let mut world = None;
        let mut error = None;
        let mut retired_models = Vec::new();
        let mut cx = StateCx {
            lua: &mut lua, launch: &launch, screen_w: 1, screen_h: 1,
            multiplier: 1.0, time_delta: 1.0 / 30.0, world: &mut world,
            shutdown: false, error: &mut error, retired_models: &mut retired_models, gpu: None,
        };
        machine.update(&mut cx);
        assert!(initializer_called.get(), "failure did not reach the late initialization boundary");
        assert_eq!(cx.error.as_ref().and_then(crate::failure::EngineError::report_text), Some("Unable to rebuild main menu: forced late initializer failure"));
        assert!(machine.current.is_none());
        assert!(!machine.looping);
        assert!(pz_ui::with_ui(|ui| ui.ui.is_empty()), "old UI was not retired before the forced failure");
        // Updating or rendering again cannot call the old environment's
        // menu callbacks after the shared owners have been replaced.
        machine.update(&mut cx);
        machine.render(&mut cx, &mut pz_render::DrawList::default());
        assert_eq!(old_globals.get_str("oldMainMenuCount").as_num(), Some(0.0));
        std::fs::remove_dir_all(game).unwrap();
    }
}

#[cfg(test)]
mod mod_loading_tests {
    use super::*;

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("pz-engine-mods-{tag}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Scratch(p)
        }
        fn file(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        fn fs(&self) -> pz_fs::GameFs {
            let mut fs = pz_fs::GameFs::new(self.0.join("game"));
            fs.set_cache_dir(self.0.join("user"));
            fs
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const DEFAULT_TXT: &str = "VERSION = 1,\n\nmods\n{\n    mod = ModA,\n}\n\nmaps\n{\n}\n";

    fn fixture(tag: &str) -> Scratch {
        let s = Scratch::new(tag);
        s.file("game/media/lua/shared/Base.lua", "");
        s.file("user/mods/ModA/common/mod.info", "name=Mod A\nid=ModA\npack=APack\n");
        s.file("user/mods/ModA/42/media/lua/shared/FromMod.lua", "");
        s.file("user/mods/ModA/42/media/scripts/mod_items.txt", "");
        s.file("user/mods/ModA/42/media/texturepacks/APack.pack", "");
        s
    }

    #[test]
    fn first_boot_of_the_release_empties_the_default_list() {
        let s = fixture("reset");
        s.file("user/mods/default.txt", DEFAULT_TXT);
        let mut fs = s.fs();
        load_default_mods(&mut fs, true);
        assert!(s.0.join("user/mods/reset-mods-42_00.txt").exists());
        assert!(fs.mod_ids().is_empty());
        assert!(fs.lookup("media/lua/shared/FromMod.lua").is_none());
        let text = std::fs::read_to_string(s.0.join("user/mods/default.txt")).unwrap();
        assert!(!text.contains("ModA"), "{text}");
    }

    #[test]
    fn enabled_mods_override_files_and_add_packs_and_script_dirs_once() {
        let s = fixture("enabled");
        s.file("user/mods/reset-mods-42_00.txt", "");
        s.file("user/mods/default.txt", DEFAULT_TXT);
        let mut fs = s.fs();
        load_default_mods(&mut fs, true);
        assert_eq!(fs.mod_ids(), ["ModA"]);
        assert!(fs.lookup("media/lua/shared/FromMod.lua").is_some());
        let dirs = mod_script_dirs(&mut fs);
        assert_eq!(dirs.len(), 1);
        assert_eq!(dirs[0].id, "ModA");
        assert!(dirs[0].version_dir.as_ref().unwrap().ends_with("42"));
        // A fresh file system (IngameState.exit) loads the same pack once.
        let mut again = s.fs();
        load_default_mods(&mut again, true);
        let tm = pz_lua_api::bind_render::textures();
        let packs = tm
            .borrow()
            .packs
            .iter()
            .filter(|p| p.pack_name == "APack" && p.mod_id.as_deref() == Some("ModA"))
            .count();
        assert_eq!(packs, 1);
    }

    #[test]
    fn mods_option_off_loads_nothing() {
        let s = fixture("disabled");
        s.file("user/mods/reset-mods-42_00.txt", "");
        s.file("user/mods/default.txt", DEFAULT_TXT);
        let mut fs = s.fs();
        load_default_mods(&mut fs, false);
        assert!(fs.mod_ids().is_empty());
        assert!(fs.lookup("media/lua/shared/FromMod.lua").is_none());
        assert!(mod_script_dirs(&mut fs).is_empty());
    }
}
