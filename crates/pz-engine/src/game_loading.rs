//! `zombie.gameStates.LoadingQueueState` and `GameLoadingState`: the
//! screens between the main menu and the game, and the world load.
//!
//! The original runs `GameLoadingState`'s loader (`runInner`) on its own
//! thread, which waits twice for the main thread's asset loads
//! (`waitForAssetLoadingToFinish1/2`, released by `update`). The Lua state
//! is single threaded here, so each part of `runInner` runs in line in the
//! `update` that releases its lock, in the original's order of operations
//! and events.

use crate::game_state::{state, GameState, StateAction, StateCx, StateRef};
use crate::ingame::IngameState;
use crate::iso_world::{IsoWorld, WORLD_VERSION};
use pz_render::{DrawList, Rgba};
use pz_text::UIFont;
use pz_ui::TextAlign;
use std::time::Instant;

/// `SoundManager.instance.setMusicState(name)`.
fn set_music_state(name: &str) {
    pz_lua_api::bind_audio::sound_system().borrow_mut().with(|m, _| m.set_music_state(name));
}

/// `Translator.getText(key)`.
fn text(key: &str) -> String {
    pz_lua_api::bind_text::with_translator(|t| t.get_text(key, &[])).unwrap_or_else(|| key.to_string())
}

fn draw_centre(font: UIFont, x: f64, y: f64, s: &str, r: f32, g: f32, b: f32, a: f32) {
    pz_ui::draw::draw_string(Some(font), x, y, 1.0, s, Rgba(r, g, b, a), TextAlign::Centre, false);
}

fn draw_left(font: UIFont, x: f64, y: f64, s: &str, r: f32, g: f32, b: f32, a: f32) {
    pz_ui::draw::draw_string(Some(font), x, y, 1.0, s, Rgba(r, g, b, a), TextAlign::Left, false);
}

/// The texts of a new game: when each begins to show, begins to leave and
/// has left, in seconds.
const INTRO: [(&str, f32, f32, f32); 3] = [("UI_Intro1", 0.0, 5.0, 7.0), ("UI_Intro2", 7.0, 13.0, 15.0), ("UI_Intro3", 15.0, 31.0, 33.0)];

/// How visible one is: in over a second, out over two.
fn intro_alpha(stage: usize, time: f32) -> f32 {
    let (_, start, full_end, end) = INTRO[stage];
    if time <= start || time >= end {
        0.0
    } else {
        (time - start).min(1.0).min(1.0 - (time - full_end) / 2.0)
    }
}

/// The dots after "Loading" at a time: none to three, two thirds of a second
/// each.
fn loading_dots(time: f32) -> usize {
    (time * 1.5) as usize % 4
}

fn draw_intro(cx: &StateCx<'_>, stage: usize, alpha: f32) {
    let y = cx.screen_h as f64 / 2.0 - (pz_ui::draw::font_height(Some(UIFont::Intro)) / 2) as f64;
    draw_centre(UIFont::Intro, (cx.screen_w / 2) as f64, y.floor(), &text(INTRO[stage].0), 1.0, 1.0, 1.0, alpha);
}

fn draw_loading(cx: &StateCx<'_>, words: bool, dots: usize) {
    let loading = text("UI_Loading").replace('.', "");
    let y = (cx.screen_h as f32 - BOTTOM_SCREEN - pz_ui::draw::font_height(Some(UIFont::NewSmall)) as f32 - 5.0) as f64;
    if words {
        draw_centre(UIFont::NewSmall, cx.screen_w as f64 / 2.0, y, &loading, 0.5, 0.5, 0.5, 1.0);
    }
    let x = cx.screen_w / 2 + pz_ui::draw::measure_string_x(Some(UIFont::Small), &loading) / 2 + 1;
    draw_left(UIFont::NewSmall, x as f64, y, &"..."[..dots], 0.5, 0.5, 0.5, 1.0);
}

fn draw_tip(cx: &StateCx<'_>, tip: &str) {
    draw_centre(UIFont::NewMedium, cx.screen_w as f64 / 2.0, (cx.screen_h as f32 - BOTTOM_SCREEN) as f64, tip, 0.5, 0.5, 0.5, 1.0);
}

/// `SpriteRenderer.instance.renderi(null, 0, 0, w, h, 0, 0, 0, 1, null)`
/// and the queued UI draws, lowered into the frame's list.
fn flush_ui(out: &mut DrawList) {
    pz_ui::with_ui(|m| m.sprite.lower_into(out));
    pz_ui::with_ui(|m| m.sprite.clear());
}

// ---- LoadingQueueState --------------------------------------------------------------

/// `zombie.gameStates.LoadingQueueState`: in a single-player game it hands
/// over to `GameLoadingState` on its first update (the queue is the
/// server's login queue).
#[derive(Default)]
pub struct LoadingQueueState {
    /// `cancel`.
    pub cancel: bool,
}

impl GameState for LoadingQueueState {
    fn class_name(&self) -> &'static str {
        "zombie.gameStates.LoadingQueueState"
    }

    fn enter(&mut self, _cx: &mut StateCx<'_>) {
        self.cancel = false;
        // TODO(port): `GameWindow.activatedJoyPad`'s A button.
        set_music_state("Loading");
        // TODO(network): `GameClient.sendLoginQueueRequest()`.
    }

    fn redirect_state(&mut self, _cx: &mut StateCx<'_>) -> Option<StateRef> {
        if self.cancel {
            return Some(state(crate::main_screen::MainScreenState::default()));
        }
        Some(state(GameLoadingState::default()))
    }

    fn render(&mut self, cx: &mut StateCx<'_>, out: &mut DrawList) {
        out.renderi(None, 0, 0, cx.screen_w, cx.screen_h, Rgba(0.0, 0.0, 0.0, 1.0));
        // `placeInQueue >= 0` (a server queue) draws the menu background,
        // the UI and the queue's UI.
    }

    fn update(&mut self, _cx: &mut StateCx<'_>) -> StateAction {
        // TODO(network): the client's queue.
        StateAction::Continue
    }
}

// ---- GameLoadingState ----------------------------------------------------------------

/// Where the in-line loader is (`runInner` and its two waits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loader {
    /// Not started (`loader == null`).
    None,
    /// Waiting on `assetLock1`.
    WaitAssets1,
    /// Waiting on `assetLock2`.
    WaitAssets2,
    /// `runInner` returned (or threw).
    Finished,
}

/// `zombie.gameStates.GameLoadingState`.
pub struct GameLoadingState {
    loader: Loader,
    /// `newGame` (static).
    pub new_game: bool,
    start_time: Instant,
    /// `worldVersionError`.
    pub world_version_error: bool,
    /// `unexpectedError`.
    pub unexpected_error: bool,
    /// `gameLoadingString`.
    pub game_loading_string: String,
    /// `playerWrongIP`.
    pub player_wrong_ip: bool,
    showed_ui: bool,
    showed_click_to_skip: bool,
    player_created: bool,
    /// `done`.
    pub done: bool,
    /// `convertingWorld`, `convertingFileCount`, `convertingFileMax`.
    pub converting_world: bool,
    pub converting_file_count: i32,
    pub converting_file_max: i32,
    wait_for_asset_loading_to_finish1: bool,
    wait_for_asset_loading_to_finish2: bool,
    time: f32,
    force_done: bool,
    stage: i32,
    /// Seconds of the intro the loading screen's thread already showed.
    ahead: f32,
    click_to_skip_alpha: f32,
    click_to_skip_fade_in: bool,
    quick_tips_timer: f32,
    quick_tips_text: Option<String>,
    quick_tips_list: Vec<String>,
    quick_tips_list_joke: Vec<String>,
}

/// `QUICK_TIP_MAX_TIMER`.
const QUICK_TIP_MAX_TIMER: f32 = 720.0;
/// `BOTTOM_SCREEN`.
const BOTTOM_SCREEN: f32 = 40.0;

impl Default for GameLoadingState {
    fn default() -> Self {
        GameLoadingState {
            loader: Loader::None,
            new_game: true,
            start_time: Instant::now(),
            world_version_error: false,
            unexpected_error: false,
            game_loading_string: String::new(),
            player_wrong_ip: false,
            showed_ui: false,
            showed_click_to_skip: false,
            player_created: false,
            done: false,
            converting_world: false,
            converting_file_count: -1,
            converting_file_max: -1,
            wait_for_asset_loading_to_finish1: false,
            wait_for_asset_loading_to_finish2: false,
            time: 0.0,
            force_done: false,
            stage: 0,
            ahead: 0.0,
            click_to_skip_alpha: 1.0,
            click_to_skip_fade_in: false,
            quick_tips_timer: QUICK_TIP_MAX_TIMER,
            quick_tips_text: None,
            quick_tips_list: Vec::new(),
            quick_tips_list_joke: Vec::new(),
        }
    }
}

impl GameLoadingState {
    /// `ZomboidFileSystem.getCurrentSaveDir()`.
    fn current_save_dir(cx: &StateCx<'_>) -> Result<std::path::PathBuf, String> {
        let mode = pz_lua_api::bind_save::game_mode_cache_name()
            .map_err(|error| format!("game mode cache directory: {error}"))?;
        let core = pz_lua_api::bind_core::shared_core();
        let c = core.borrow();
        Ok(cx.launch.cache_dir.join("Saves").join(mode).join(&c.game_save_world))
    }

    /// `loadQuickTipList()`.
    fn load_quick_tip_list(&mut self) {
        self.quick_tips_list.clear();
        self.quick_tips_list_joke.clear();
        pz_lua_api::bind_text::with_translator(|t| {
            for key in t.get_ui().keys() {
                if key.starts_with("UI_quick_tip_joke") {
                    self.quick_tips_list_joke.push(key.clone());
                } else if key.starts_with("UI_quick_tip") {
                    self.quick_tips_list.push(key.clone());
                }
            }
        });
    }

    /// `SendDone()` (single player).
    fn send_done(&mut self, cx: &mut StateCx<'_>) {
        println!("game loading took {} seconds", (self.start_time.elapsed().as_millis() + 999) / 1000);
        self.done = true;
        pz_lua_api::bind_input::set_no_events_while_loading(Some(&mut cx.lua.thread), false);
    }

    /// `runInner` up to `waitForAssetLoadingToFinish2`.
    fn run_inner_1(&mut self, cx: &mut StateCx<'_>) -> Result<(), String> {
        let mode = pz_lua_api::bind_save::game_mode_cache_name()
            .map_err(|error| format!("game mode cache directory: {error}"))?;
        let mode_dir = cx.launch.cache_dir.join("Saves").join(mode);
        let _ = std::fs::create_dir(&mode_dir);
        // TODO(port): `BaseVehicle.LoadAllVehicleTextures()`;
        // `TutorialManager.instance = new TutorialManager()`.
        pz_lua_api::bind_climate::install_game_time(std::rc::Rc::new(std::cell::RefCell::new(pz_core::game_time::GameTime::default())));
        pz_lua_api::bind_climate::new_climate_manager(&mut cx.lua.thread);
        let spawn_region = cx.world.as_ref().map(|w| w.spawn_region.clone()).unwrap_or_default();
        let mut world = IsoWorld::new(&cx.launch.game_dir, &cx.launch.cache_dir, Self::current_save_dir(cx)?);
        world.spawn_region = spawn_region;
        world.new_game_setup = cx.launch.start.new_game_setup();
        // `WorldDictionary.setIsNewGame(newGame)` from `enter`.
        world.dictionary_new_game = self.new_game;
        let r = world.init(cx.lua);
        *cx.world = Some(world);
        r?;
        // TODO(network): `GameWindow.serverDisconnected`; `playerWrongIP`.
        if self.world_version_error {
            return Ok(());
        }
        println!("triggerEvent OnGameTimeLoaded");
        cx.lua.trigger_event("OnGameTimeLoaded", &[]);
        // runInner initializes the server systems and their client initial
        // state before the client systems. No world/cell borrow crosses Lua.
        let events = cx.lua.events.clone();
        pz_lua_api::global_objects::init_server_systems(&mut cx.lua.thread, &events);
        pz_lua_api::global_objects::init_client_systems(&mut cx.lua.thread, &events);
        pz_lua_api::bind_tutorial_manager::init();
        pz_lua_api::bind_tutorial_manager::create_quests();
        pz_lua_api::bind_object_picker::init_picker();
        pz_lua_api::bind_type_util::init_default_clothing_from_lua(&cx.lua.thread);
        let saved = cx.world.as_ref().map_or(-1, |w| w.saved_world_version);
        let save_dir = Self::current_save_dir(cx)?;
        let new_game = !save_dir.join("map_ver.bin").exists();
        if new_game || saved != WORLD_VERSION {
            if !new_game {
                self.game_loading_string = "Saving converted world.".into();
            }
            if let Some(world) = cx.world.as_mut() {
                world
                    .save_during_play(cx.lua)
                    .map_err(|error| format!("initial world save: {error}"))?;
            }
        }
        // `ChatUtility.InitAllowedChatIcons()` (`Texture.collectAllIcons`),
        // `IsoGameCharacter.s_staticSounds`, then `ChatManager.init(true, player)`.
        let (icons, full) = pz_lua_api::bind_render::textures()
            .borrow()
            .collect_all_icons();
        pz_lua_api::chat::set_allowed_chat_icons(icons, full);
        if let Ok(jar) = pz_classfile::Jar::open(cx.launch.game_dir.join("projectzomboid.jar")) {
            pz_lua_api::chat::characters::set_static_sounds(
                pz_lua_api::chat::characters::static_sounds_from_jar(&jar),
            );
        }
        if let Some(p) = pz_lua_api::bind_players::player_instance() {
            if let Err(e) = pz_lua_api::chat::with_chat_manager(|m| m.init(true, p)) {
                eprintln!("ChatManager.init: {e:?}");
            }
        }
        // TODO(port): `Bullet.startLoadingPhysicsMeshes()`.
        for t in [
            "media/textures/NewShadow.png",
            "media/wallcutaways.png",
            "media/windowframe_cutaways.png",
            "media/windowframe_cutaways_2.png",
            "media/windowframe_cutaways_3.png",
        ] {
            let _ = pz_render::get_shared_texture(t);
        }
        if let Some(world) = cx.world.as_ref() {
            let textures = pz_lua_api::bind_render::textures();
            if let Err(e) = world.prepare_renderer(&mut cx.lua.fs.borrow_mut(), &textures) {
                // The first frame of the game tries again and tells.
                eprintln!("world renderer: {e:?}");
            }
        }
        if let (Some(world), Some(player)) = (cx.world.as_mut(), pz_lua_api::bind_players::player_instance()) {
            let female = pz_inventory::visual::human::HumanVisualOwner::is_female(&*player.borrow());
            world.read_characters_ahead(cx.lua, female);
        }
        println!("bWaitForAssetLoadingToFinish2 start");
        self.wait_for_asset_loading_to_finish2 = true;
        Ok(())
    }

    /// `runInner` after `waitForAssetLoadingToFinish2`.
    fn run_inner_2(&mut self, cx: &mut StateCx<'_>) {
        println!("bWaitForAssetLoadingToFinish2 end");
        // TODO(port): `FBORenderChunkManager.instance.gameLoaded()`,
        // `Bullet.initPhysicsMeshes()`, `RBTableStoryBase.initStories()`,
        // `IsoPlayer.visitAllPlayers(ECSEntity::onGameLoadingStateEnter)`.
        self.player_created = true;
        self.game_loading_string.clear();
        self.send_done(cx);
    }

    /// The loader's `run()`: `runInner` throwing sets `unexpectedError`;
    /// `finally` releases the UI.
    fn loader_result(&mut self, r: Result<(), String>) {
        if let Err(e) = r {
            self.unexpected_error = true;
            eprintln!("ERROR: GameLoadingState: {e}");
        }
        if self.unexpected_error || !self.wait_for_asset_loading_to_finish2 {
            self.loader = Loader::Finished;
            pz_ui::with_ui(|m| m.suspend = false);
        }
    }

    /// `getNewQuickTip()`.
    fn new_quick_tip(&self) -> Option<String> {
        if self.quick_tips_list.is_empty() || self.quick_tips_list_joke.is_empty() {
            return None;
        }
        let mut tip = &self.quick_tips_list[pz_core::random::next(self.quick_tips_list.len() as i32) as usize];
        // `Rand.NextBool(13)`.
        if pz_core::random::next(13) == 0 {
            tip = &self.quick_tips_list_joke[pz_core::random::next(self.quick_tips_list_joke.len() as i32) as usize];
        }
        Some(text(tip))
    }

    /// `doQuickTips()`.
    fn do_quick_tips(&mut self, cx: &StateCx<'_>) {
        if self.new_game {
            return;
        }
        if self.quick_tips_timer > QUICK_TIP_MAX_TIMER {
            self.quick_tips_text = self.new_quick_tip();
            self.quick_tips_timer = 0.0;
        }
        self.quick_tips_timer += cx.multiplier;
        if let Some(t) = self.quick_tips_text.as_deref().filter(|t| !t.is_empty()) {
            draw_tip(cx, t);
        }
    }

    /// The rest of `enter`: what comes before the loader starts.
    fn begin(&mut self, cx: &mut StateCx<'_>) {
        pz_lua_api::worldmap::reset_images();
        pz_lua_api::worldmap::visited::reset();
        pz_lua_api::bind_video::release_all_video_textures();
        pz_lua_api::bind_game_window::set_loaded_as_client(Some(&mut cx.lua.thread), false);
        pz_lua_api::bind_game_window::set_ok_to_save_on_exit(Some(&mut cx.lua.thread), false);
        self.showed_ui = false;
        pz_lua_api::bind_type_util::clear_chunk_map_filenames();
        let core = pz_lua_api::bind_core::shared_core();
        println!("Savefile name is \"{}\"", core.borrow().game_save_world);
        self.game_loading_string.clear();
        crate::world_render::load_tile_packs(
            &cx.lua.fs.borrow(),
            &mut pz_lua_api::bind_render::textures().borrow_mut(),
        );
        cx.lua.load_dir_base("server");
        // TODO(port): `LuaManager.finishChecksum()`.
        pz_lua_api::bind_registry::shared_script_manager().loaded_after_lua();
        // TODO(port): `Core.initFBOs()`, `initShaders()`, `SkyBox.getInstance()`,
        // `IsoPuddles.getInstance()`, `IsoWater.getInstance()`.
        let mode = match pz_lua_api::bind_save::game_mode_cache_name() {
            Ok(mode) => mode,
            Err(error) => {
                crate::failure::record_first(cx.error, format!("game mode cache directory: {error}").into());
                return;
            }
        };
        let (save_world, no_save, tutorial, last_stand, multiplayer) = {
            let c = core.borrow();
            let multiplayer = match c.is_game_mode_constant("MULTIPLAYER") {
                Ok(value) => value,
                Err(error) => {
                    crate::failure::record_first(cx.error, format!("GameLoadingState multiplayer mode: {error}").into());
                    return;
                }
            };
            (c.game_save_world.clone(), c.is_no_save(), c.tutorial, c.is_last_stand(), multiplayer)
        };
        if save_world.is_empty() {
            // The original shows this and exits the process.
            println!("No savefile directory was specified.  It's a bug.");
            self.unexpected_error = true;
            return;
        }
        let save_dir = match Self::current_save_dir(cx) {
            Ok(path) => path,
            Err(error) => {
                crate::failure::record_first(cx.error, error.into());
                return;
            }
        };
        if !save_dir.exists() && !no_save {
            println!("The savefile directory doesn't exist.  It's a bug.");
            self.unexpected_error = true;
            return;
        }
        if !no_save {
            if let Err(e) = pz_lua_api::world_save::ensure_subdirectories_exist(&save_dir) {
                eprintln!("ERROR: {e}");
            }
        }
        if !(tutorial || last_stand || multiplayer) {
            let ini = format!("{save_world}\r\n{mode}\r\n");
            if let Err(e) = std::fs::write(cx.launch.cache_dir.join("latestSave.ini"), ini) {
                eprintln!("ERROR: latestSave.ini: {e}");
            }
        }
        self.done = false;
        self.force_done = false;
        // TODO(port): `IsoChunkMap.CalcChunkWidth()` is the streamer's
        // (`IsoWorld.init`); `Core.setInitialSize()`, `LosUtil.init`.
        self.stage = 0;
        self.click_to_skip_alpha = 1.0;
        self.click_to_skip_fade_in = false;
        self.start_time = Instant::now();
        cx.lua.trigger_event("OnPreMapLoad", &[]);
        self.new_game = !save_dir.join("map_ver.bin").exists();
        self.world_version_error = false;
        self.unexpected_error = false;
        self.player_created = false;
        self.converting_world = false;
        self.converting_file_count = 0;
        self.converting_file_max = -1;
        if !self.new_game {
            self.stage = -1;
            // TODO(port): `screenFader.startFadeFromBlack()`.
        }
        // `WorldDictionary.setIsNewGame(newGame)`: the loader hands
        // `newGame` to `IsoWorld` (`dictionary_new_game`).
        pz_lua_api::bind_input::set_no_events_while_loading(Some(&mut cx.lua.thread), true);
        // `loader.start()`: `runInner` waits on `assetLock1` first.
        self.wait_for_asset_loading_to_finish1 = true;
        self.loader = Loader::WaitAssets1;
        pz_ui::with_ui(|m| m.suspend = true);
    }

    /// The loader's two parts, each after its wait.
    fn load(&mut self, cx: &mut StateCx<'_>) {
        if std::mem::take(&mut self.wait_for_asset_loading_to_finish1) && self.loader == Loader::WaitAssets1 {
            let r = self.run_inner_1(cx);
            if self.wait_for_asset_loading_to_finish2 && r.is_ok() {
                self.loader = Loader::WaitAssets2;
            }
            self.loader_result(r);
        }
        // TODO(port): `ModelManager.isLoadingAnimations()`,
        // `GameWindow.fileSystem.hasWork()`; then every
        // `RuntimeAnimationScript.exec()`.
        if std::mem::take(&mut self.wait_for_asset_loading_to_finish2) && self.loader == Loader::WaitAssets2 {
            self.run_inner_2(cx);
            self.loader_result(Ok(()));
        }
    }

    /// What the loading screen shows while this thread loads, by layers.
    fn layers(&mut self, cx: &StateCx<'_>, new_game: bool) -> Vec<(DrawList, pz_gpu::loading::Glow)> {
        let mut layers: Vec<(DrawList, pz_gpu::loading::Glow)> = Vec::new();
        let mut layer = |glow: pz_gpu::loading::Glow| {
            let mut list = DrawList::default();
            flush_ui(&mut list);
            layers.push((list, glow));
        };
        if new_game {
            for stage in 0..INTRO.len() {
                draw_intro(cx, stage, 1.0);
                layer(Box::new(move |time| intro_alpha(stage, time)));
            }
        } else {
            if self.quick_tips_text.is_none() {
                self.quick_tips_text = self.new_quick_tip();
                self.quick_tips_timer = 0.0;
            }
            if let Some(tip) = self.quick_tips_text.as_deref() { draw_tip(cx, tip); }
            layer(Box::new(|_| 1.0));
        }
        draw_loading(cx, true, 0);
        layer(Box::new(|_| 1.0));
        for dots in 1..4 {
            draw_loading(cx, false, dots);
            layer(Box::new(move |time| if loading_dots(time) == dots { 1.0 } else { 0.0 }));
        }
        layers
    }

    /// Counts a frame's time, but for what was counted already.
    fn pass(&mut self, time: f32) {
        let counted = time.min(self.ahead);
        self.ahead -= counted;
        self.time += time - counted;
    }

    /// Runs `load`, the window alive meanwhile.
    fn behind_the_screen<R>(&mut self, cx: &mut StateCx<'_>, new_game: bool, load: impl FnOnce(&mut Self, &mut StateCx<'_>) -> R) -> R {
        let time = self.time;
        let begun = Instant::now();
        let screen = if cx.gpu.is_some() {
            let layers = self.layers(cx, new_game);
            let textures = pz_lua_api::bind_render::textures();
            let mut textures = textures.borrow_mut();
            cx.gpu.as_mut().and_then(|gpu| gpu.show_loading(layers, time, &mut textures))
        } else {
            None
        };
        let result = load(self, cx);
        if screen.is_some() {
            drop(screen);
            let shown = begun.elapsed().as_secs_f32();
            self.time = time + shown;
            self.ahead += shown;
        }
        result
    }
}

impl GameState for GameLoadingState {
    fn class_name(&self) -> &'static str {
        "zombie.gameStates.GameLoadingState"
    }

    fn enter(&mut self, cx: &mut StateCx<'_>) {
        self.load_quick_tip_list();
        pz_lua_api::bind_audio::sound_system().borrow_mut().with(|m, ctx| {
            m.purge(ctx);
            m.set_music_state("Loading");
            m.update(false, ctx);
        });
        self.time = 0.0;
        self.ahead = 0.0;
        let new_game = Self::current_save_dir(cx).is_ok_and(|dir| !dir.join("map_ver.bin").exists());
        self.behind_the_screen(cx, new_game, Self::begin);
    }

    fn redirect_state(&mut self, _cx: &mut StateCx<'_>) -> Option<StateRef> {
        Some(state(IngameState::default()))
    }

    fn exit(&mut self, cx: &mut StateCx<'_>) {
        // TODO(port): the blocking fade to black (`screenFader`), which
        // renders frames from inside `exit`.
        pz_lua_api::hud::init_ui(&mut cx.lua.thread);
        let p0 = pz_lua_api::bind_players::player(0).map(|p| pz_lua_api::bind_character_sim::character_value(&p)).unwrap_or_default();
        cx.lua.trigger_event("OnCreatePlayer", &[0.0.into(), p0]);
        self.loader = Loader::None;
        self.done = false;
        self.stage = 0;
        pz_lua_api::bind_input::set_no_events_while_loading(Some(&mut cx.lua.thread), false);
        // TODO(port): `IsoCamera.SetCharacterToFollow(IsoPlayer.getInstance())`.
        pz_lua_api::bind_audio::sound_system().borrow_mut().with(|m, ctx| m.stop_music(Some(""), ctx.backend));
        // TODO(port): `AmbientStreamManager.instance.init()`.
        let p0_asleep = pz_lua_api::bind_players::player(0)
            .or_else(pz_lua_api::bind_players::player_instance)
            .is_some_and(|p| p.borrow().is_asleep());
        if p0_asleep {
            pz_ui::with_ui(|m| {
                m.fade_before_ui = true;
                m.fade_in_time_max = 1;
                m.set_fade_in_time(0.0);
                m.fading_out = true;
                m.set_fade_alpha(1.0);
                let pf = &mut m.player_fade_info[0];
                pf.fade_before_ui = true;
                pf.fade_time_max = 1;
                pf.fade_time = 0;
                pf.fading_out = true;
                pf.fade_alpha = 1.0;
            });
            pz_lua_api::hud::set_game_speed(4);
        }
        let core = pz_lua_api::bind_core::shared_core();
        let no_save = core.borrow().is_no_save();
        let mods = pz_lua_api::savefile::active_mods_by_id("currentGame");
        // TODO(port): `checkMissingMods` / `checkMissingMaps`.
        pz_lua_api::savefile::set_active_mods("loaded", mods.clone());
        let path = match Self::current_save_dir(cx) {
            Ok(path) => path.join("mods.txt"),
            Err(error) => {
                crate::failure::record_first(cx.error, error.into());
                return;
            }
        };
        pz_lua_api::savefile::write_active_mods(no_save, &path.to_string_lossy(), &mods);
        println!("Game Mode: {}", core.borrow().game_mode_name().unwrap_or("null"));
        println!("Sandbox Options:");
        if let Ok(pz_kahlua::Value::Object(o)) = pz_lua_api::bind_sandbox::instance(&mut cx.lua.thread) {
            if let Some(s) = o.as_any().downcast_ref::<pz_lua_api::bind_sandbox::SandboxObj>() {
                let s = s.0.borrow();
                for i in 0..s.num_options() {
                    if let Some(o) = s.option_by_index(i) {
                        println!("{} {}", o.name(), o.config.get_value_as_string());
                    }
                }
            }
        }
        pz_lua_api::bind_game_window::set_ok_to_save_on_exit(Some(&mut cx.lua.thread), true);
    }

    fn render(&mut self, cx: &mut StateCx<'_>, out: &mut DrawList) {
        let font_small = pz_ui::draw::font_height(Some(UIFont::NewSmall)) as f32;
        self.pass(cx.time_delta);
        while self.stage >= 0 && INTRO.get(self.stage as usize).is_some_and(|text| self.time >= text.3) {
            self.stage += 1;
        }
        let (sw, sh) = (cx.screen_w, cx.screen_h);
        out.renderi(None, 0, 0, sw, sh, Rgba(0.0, 0.0, 0.0, 1.0));
        if self.stage == -1 {
            // TODO(port): `renderProgressIndicator()` (the walking
            // `AnimatedTexture`) and the `ScreenFader`.
        }
        let (cxm, cym) = (sw as f64 / 2.0, sh as f64 / 2.0);
        if self.unexpected_error {
            let medium = pz_ui::draw::font_height(Some(UIFont::Medium)) as f64;
            let small = pz_ui::draw::font_height(Some(UIFont::Small)) as f64;
            let dy = medium + 8.0 + small + 2.0 + small;
            let top = cym - dy / 2.0;
            draw_centre(UIFont::Medium, cxm, top, &text("UI_GameLoad_UnexpectedError1"), 0.8, 0.1, 0.1, 1.0);
            draw_centre(UIFont::Small, cxm, top + medium + 8.0, &text("UI_GameLoad_UnexpectedError2"), 1.0, 1.0, 1.0, 1.0);
            let console = cx.launch.cache_dir.join("console.txt");
            draw_centre(UIFont::Small, cxm, top + medium + 8.0 + small + 2.0, &console.to_string_lossy(), 1.0, 1.0, 1.0, 1.0);
            pz_ui::UIManager::render(&mut cx.lua.thread);
            flush_ui(out);
            return;
        }
        if self.world_version_error {
            // TODO(port): `WorldConverter.convertingVersion` picks the text.
            draw_centre(UIFont::Small, cxm, (sh - 100) as f64, &text("UI_CorruptedWorldVersion"), 0.8, 0.1, 0.1, 1.0);
        } else if self.converting_world {
            draw_centre(UIFont::Small, cxm, (sh - 100) as f64, &text("UI_ConvertWorld"), 0.5, 0.5, 0.5, 1.0);
            if self.converting_file_max != -1 {
                let y = (sh - 100) as f64 + pz_ui::draw::font_height(Some(UIFont::Small)) as f64 + 8.0;
                let s = format!("{} / {}", self.converting_file_count, self.converting_file_max);
                draw_centre(UIFont::Small, cxm, y, &s, 0.5, 0.5, 0.5, 1.0);
            }
        }
        let last_stand = pz_lua_api::bind_core::shared_core().borrow().is_last_stand();
        if !self.player_created && !last_stand {
            draw_loading(cx, true, loading_dots(self.time));
        }
        self.do_quick_tips(cx);
        if let Some(stage) = usize::try_from(self.stage).ok().filter(|&s| s < INTRO.len()) {
            draw_intro(cx, stage, intro_alpha(stage, self.time));
        }
        if pz_lua_api::bind_core::shared_core().borrow().get_debug() {
            self.showed_click_to_skip = true;
        }
        // The original has the player read the whole intro of a new game (33
        // seconds, which its loading fills); here whoever is ready can start.
        if self.done && self.player_created {
            let step = cx.multiplier / 30.0;
            if self.click_to_skip_fade_in {
                self.click_to_skip_alpha += step;
                if self.click_to_skip_alpha > 1.0 {
                    self.click_to_skip_alpha = 1.0;
                    self.click_to_skip_fade_in = false;
                }
            } else {
                self.showed_click_to_skip = true;
                self.click_to_skip_alpha -= step;
                if self.click_to_skip_alpha < 0.25 {
                    self.click_to_skip_fade_in = true;
                }
            }
            // TODO(port): the joypad's "press A" prompt
            // (`GameWindow.activatedJoyPad`).
            let y = (sh as f32 - BOTTOM_SCREEN - font_small - 5.0) as f64;
            draw_centre(UIFont::NewLarge, cxm.floor(), y, &text("UI_ClickToSkip"), 1.0, 1.0, 1.0, self.click_to_skip_alpha);
        }
        // TODO(port): `ActiveMods.renderUI()`.
        flush_ui(out);
    }

    fn update(&mut self, cx: &mut StateCx<'_>) -> StateAction {
        // TODO(port): `OutfitManager.isLoadingClothingItems()` (loads are
        // synchronous here); `OutfitManager.debugOutfits()` in debug.
        if self.wait_for_asset_loading_to_finish1 || self.wait_for_asset_loading_to_finish2 {
            // The frame this one ends is still to be counted.
            self.pass(cx.time_delta);
            self.ahead += cx.time_delta;
            self.behind_the_screen(cx, self.new_game, Self::load);
        }
        if self.unexpected_error || self.player_wrong_ip {
            if !self.showed_ui {
                self.showed_ui = true;
                pz_lua_api::bind_players::set_player_instance(None);
                pz_lua_api::bind_players::set_player(0, None);
                pz_ui::with_ui(|m| m.ui.clear());
                // TODO(port): `LuaEventManager.Reset()`.
                let f = cx.lua.thread.globals().get_str("ISGameLoadingUI_OnGameLoadingUI");
                if let Err((e, tr)) = cx.lua.thread.pcall(&f, &["".into()]) {
                    eprintln!("ISGameLoadingUI_OnGameLoadingUI: {e:?}\n{tr}");
                }
                pz_ui::with_ui(|m| m.suspend = false);
            }
            // TODO(port): Escape quits the process.
            return StateAction::Remain;
        }
        if !self.done {
            return StateAction::Remain;
        }
        if cx.world.as_ref().and_then(|w| w.streamer.as_ref()).is_some_and(|s| s.is_busy()) {
            return StateAction::Remain;
        }
        if !self.showed_click_to_skip {
            return StateAction::Remain;
        }
        if pz_ui::with_ui(|m| m.mouse.is_button_down(0)) || cx.launch.start.click_to_skip() {
            self.force_done = true;
        }
        // TODO(port): `GameWindow.activatedJoyPad.isAPressed()`.
        if self.force_done {
            pz_lua_api::bind_audio::sound_system().borrow_mut().with(|m, ctx| m.play_ui_sound("UIClickToStart", None, ctx));
            self.force_done = false;
            return StateAction::Continue;
        }
        StateAction::Remain
    }
}

#[cfg(test)]
mod loading_lifecycle_tests {
    use super::*;
    use crate::game_window::{Launch, Start};
    use pz_core::core::Core;
    use pz_lua_api::LuaManager;
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn exit_sets_ok_to_save_clears_loading_input_lock_and_applies_asleep_fade_and_speed() {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pz-engine-loading-lifecycle-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let save_dir = dir.join("Saves").join("Sandbox").join("test_save");
        std::fs::create_dir_all(&save_dir).unwrap();

        let old_core = pz_lua_api::bind_core::shared_core();
        let mut core = Core::default();
        let initializers = [("SANDBOX", "Sandbox"), ("TUTORIAL", "Tutorial"), ("TEST_LAST_STAND", "LastStand"), ("MULTIPLAYER", "Multiplayer")]
            .map(|(field, id)| pz_classfile::StaticInit {
                class: "zombie/core/GameMode".into(),
                field: field.into(),
                value: pz_classfile::Value::Call {
                    class: "zombie/core/GameMode".into(),
                    name: "registerBase".into(),
                    descriptor: "(Ljava/lang/String;)Lzombie/core/GameMode;".into(),
                    args: vec![pz_classfile::Value::Str(id.into())],
                },
            });
        let modes = Rc::new(
            pz_scripts::native_game_modes::NativeGameModeStatics::from_class_initializers(&initializers).unwrap(),
        );
        core.install_game_mode_statics(modes).unwrap();
        core.set_game_mode("Sandbox").unwrap();
        core.game_save_world = "test_save".into();
        let core = Rc::new(RefCell::new(core));
        pz_lua_api::bind_core::install_core(core);
        pz_lua_api::bind_players::reset();

        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&dir)));
        fs.borrow_mut().set_cache_dir(&dir);
        let mut lua = LuaManager::init(fs).unwrap();
        let sm = pz_lua_api::bind_registry::shared_script_manager();
        let player = Rc::new(RefCell::new(pz_lua_api::bind_character_sim::LuaGameCharacter::new(
            &sm,
            pz_characters::CharacterKind::Player,
        )));
        player.borrow_mut().asleep = true;
        pz_lua_api::bind_players::set_player(0, Some(player.clone()));
        pz_lua_api::bind_players::set_player_instance(Some(player));

        let launch = Launch {
            game_dir: dir.clone(),
            cache_dir: dir.clone(),
            start: Start::MainMenu,
        };
        let mut world = None;
        let mut error = None;
        let mut retired_models = Vec::new();
        let mut state = GameLoadingState::default();

        // Simulate loading lock & pre-exit state
        pz_lua_api::bind_input::set_no_events_while_loading(Some(&mut lua.thread), true);
        pz_lua_api::bind_game_window::set_ok_to_save_on_exit(Some(&mut lua.thread), false);
        assert!(pz_lua_api::bind_input::no_events_while_loading());
        assert!(!pz_lua_api::bind_game_window::ok_to_save_on_exit());

        {
            let mut cx = StateCx {
                lua: &mut lua,
                launch: &launch,
                screen_w: 1280,
                screen_h: 720,
                multiplier: 1.0,
                time_delta: 0.016,
                world: &mut world,
                shutdown: false,
                error: &mut error,
                retired_models: &mut retired_models,
                gpu: None,
            };
            state.exit(&mut cx);
        }

        assert!(error.is_none());
        assert!(!pz_lua_api::bind_input::no_events_while_loading());
        assert!(pz_lua_api::bind_game_window::ok_to_save_on_exit());
        assert_eq!(pz_ui::with_ui(|m| m.fade_alpha), 1.0);
        assert_eq!(pz_ui::with_ui(|m| m.player_fade_info[0].fade_alpha), 1.0);
        assert_eq!(
            pz_ui::with_ui(|m| {
                m.speed_controls
                    .as_ref()
                    .and_then(|e| e.ext::<pz_lua_api::hud::speed_controls::SpeedControls>())
                    .map(|sc| sc.get_current_game_speed())
            }),
            Some(4)
        );
        assert!(save_dir.join("mods.txt").is_file());

        pz_lua_api::bind_players::reset();
        pz_lua_api::bind_core::install_core(old_core);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
