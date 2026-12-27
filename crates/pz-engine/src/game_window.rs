//! `zombie.GameWindow`: window, event loop and the per-frame
//! logic/render sequence, rendering through `pz-gpu`.

mod frame_pacer;
mod frame_stats;
use frame_pacer::FramePacer;
use frame_stats::FrameStats;

use crate::game_loading::LoadingQueueState;
use crate::game_state::{state, GameStateMachine, StateCx};
use crate::iso_world::{IsoWorld, NewGameSetup};
use crate::main_screen::MainScreenState;
use pz_core::core::Core;
use pz_core::thumbnail::stbi_write_png;
use pz_lua_api::LuaManager;
use pz_ui::UIManager;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::window::{Window, WindowId};

pub struct Launch {
    pub game_dir: PathBuf,
    /// Cache directory (the original's `~/Zomboid`).
    pub cache_dir: PathBuf,
    pub start: Start,
}

pub use pz_gpu::UpscaleQuality;

/// The most images shown for each frame drawn.
pub const MAX_IMAGES_PER_FRAME: u32 = pz_gpu::MAX_MULTIPLIER;

/// How the window shows the game: what the launcher sets on top of the
/// game's own options.
#[derive(Clone, Copy, Debug)]
pub struct Display {
    /// Images on the screen for each frame of the world the engine draws;
    /// above 1 the ones between are generated ([`pz_gpu::Gpu::set_frame_generation`]).
    /// `None` leaves it to the card: 2, or 1 for the processor's own
    /// graphics, which have nothing to spare for them.
    pub images_per_frame: Option<u32>,
    /// The world's pixels a side for each one of the screen, below 1 drawn
    /// small and enlarged ([`pz_gpu::Gpu::set_world_scale`]).
    pub world_scale: f32,
    /// Go below `world_scale` while the card cannot keep the frame rate
    /// ([`pz_gpu::Gpu::set_dynamic_scale`]).
    pub dynamic_scale: bool,
    /// Draw the world small and enlarge it with DLSS, instead of with
    /// `world_scale`, where there is an NVIDIA RTX card.
    pub dlss: Option<pz_gpu::UpscaleQuality>,
    /// Frames per second in the window title.
    pub show_fps: bool,
    /// Borderless over the whole monitor.
    pub fullscreen: bool,
    /// The window's size in pixels instead of the one in the game's options.
    pub size: Option<(u32, u32)>,
    /// Wait for the monitor, instead of what the game's options say.
    pub vsync: Option<bool>,
    /// Frames of the world per second at most (0: no limit), instead of the
    /// game's options.
    pub max_fps: Option<u32>,
    /// Show everything around ([`pz_world_render::lighting::set_full_view`]),
    /// not only what the character sees.
    pub full_view: bool,
}

impl Default for Display {
    fn default() -> Self {
        Self { images_per_frame: Some(1), world_scale: 1.0, dynamic_scale: false, dlss: None, show_fps: false, fullscreen: false, size: None, vsync: None, max_fps: None, full_view: true }
    }
}

impl Display {
    /// Put the launcher's choices over the options just loaded.
    fn apply(&self, core: &mut Core) {
        pz_world_render::lighting::set_full_view(self.full_view);
        if let Some((width, height)) = self.size {
            core.set_screen_size(width as i32, height as i32);
        }
        if let Some(on) = self.vsync {
            core.set_option_vsync(on);
        }
        if let Some(fps) = self.max_fps {
            core.limit_frame_rate(fps);
        }
    }
}

/// Where the state machine starts.
#[derive(Clone, Debug, Default)]
pub enum Start {
    /// The title screen (`MainScreenState`).
    #[default]
    MainMenu,
    /// Development entry: what the main menu's Lua does before it calls
    /// `forceChangeState(LoadingQueueState.new())` (`setGameMode`,
    /// `createWorld`, `initWorld`'s player setup), without the menu.
    Game(DevGame),
}

/// A game the development entry starts.
#[derive(Clone, Debug)]
pub struct DevGame {
    /// `Core.gameMode` (`getWorld():setGameMode`).
    pub game_mode: String,
    /// The save folder's name (`Core.gameSaveWorld`).
    pub world: String,
    /// `Some` for a new game: `createWorld(world)` and the player setup;
    /// `None` loads the existing save.
    pub new_game: Option<NewGameSetup>,
    /// `Core.gameMap` for a new game (`getWorld():setMap`).
    pub map: String,
}

impl Start {
    /// The player setup `IsoWorld.init` uses for a new game.
    pub fn new_game_setup(&self) -> Option<NewGameSetup> {
        match self {
            Start::Game(g) => g.new_game.clone(),
            Start::MainMenu => None,
        }
    }

    /// Whether `GameLoadingState` takes the "click to start" by itself
    /// (the development entry runs without anyone to click).
    pub fn click_to_skip(&self) -> bool {
        matches!(self, Start::Game(_))
    }
}

/// `LuaManager.GlobalObject.createWorld(worldName)`
/// ([`pz_lua_api::world_save::create_world`]).
pub fn create_world(cache_dir: &std::path::Path, world_name: &str) -> Result<(), String> {
    pz_lua_api::world_save::create_world(cache_dir, Some(world_name)).map_err(|e| {
        let name = pz_lua_api::bind_core::shared_core().borrow().game_save_world.clone();
        format!("createWorld {name}: {e}")
    })
}

const WINDOW_TITLE: &str = "Project Zomboid";

struct App {
    launch: Launch,
    display: Display,
    window: Option<Arc<Window>>,
    gpu: Option<pz_gpu::Gpu>,
    lua: Option<LuaManager>,
    core: Rc<RefCell<Core>>,
    /// `GameWindow.states`.
    states: GameStateMachine,
    /// `IsoWorld.instance` once a game loads.
    world: Option<IsoWorld>,
    error: Option<crate::failure::EngineError>,
    retired_models: Vec<crate::world_models::WorldModels>,
    /// The last frame's list of draw commands, emptied: a big one is not
    /// asked of the system again every frame.
    draw_room: Vec<pz_render::DrawCmd>,
    last_frame: Instant,
    frame_pacer: FramePacer,
    stats: FrameStats,
    /// `Controllers` backend (gilrs); `None` when unavailable.
    gamepads: Option<pz_input::gamepads::Gamepads>,
    /// The audio device stream (windowed runs only).
    audio: Option<crate::sound::Sound>,
    option_volumes: crate::sound::OptionVolumes,
    /// `UI3DModel` avatars (installed at boot).
    ui_models: Option<Rc<RefCell<crate::ui_models::UiModels>>>,
}

fn launch_core(launch: &Launch) -> crate::failure::EngineResult<Rc<RefCell<Core>>> {
    let core = pz_lua_api::bind_core::shared_core();
    {
        let mut c = core.borrow_mut();
        let path = launch.game_dir.join("projectzomboid.jar");
        if path.is_file() {
            let jar = pz_classfile::Jar::open(path).map_err(|e| format!("open game JAR: {e}"))?;
            crate::boot::install_game_mode_class(&jar, &mut c)?;
        }
        c.set_cache_dir(&launch.cache_dir);
        let _ = c.load_options();
        // The levels of the zoom come from the options.
        c.init_fbos();
    }
    Ok(core)
}

/// How long a frame may take: what the option for the frame rate says, or 60
/// per second without a limit.
fn frame_budget(settings: &pz_core::core::PerformanceSettings) -> Duration {
    let fps = if settings.uncapped_fps { 60 } else { settings.lock_fps.clamp(24, 240) };
    Duration::from_secs(1) / fps as u32
}

/// Loading the game takes longer than Windows waits before it covers a
/// window with a white copy of it.
fn keep_own_picture() {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        extern "system" {
            fn DisableProcessWindowsGhosting();
        }
        // SAFETY: it takes nothing, and only changes how windows that do
        // not answer are drawn.
        unsafe { DisableProcessWindowsGhosting() };
    }
}

/// Boot (`GameWindow.init`) and run the main menu until the window closes.
pub fn run(launch: Launch, display: Display) -> crate::failure::EngineResult<()> {
    let _retirement_boundary = HostRetirementBoundary;
    crate::guard::contain_faults();
    crate::guard::times::start();
    pz_gpu::tolerate_wrong_draws();
    keep_own_picture();
    let event_loop = EventLoop::new().map_err(|e| e.to_string())?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let core = launch_core(&launch)?;
    display.apply(&mut core.borrow_mut());
    let mut app = App {
        launch,
        display,
        window: None,
        gpu: None,
        lua: None,
        core,
        states: GameStateMachine::default(),
        world: None,
        error: None,
        retired_models: Vec::new(),
        draw_room: Vec::new(),
        last_frame: Instant::now(),
        frame_pacer: FramePacer::new(Instant::now()),
        stats: FrameStats::new(Instant::now()),
        gamepads: None,
        audio: None,
        option_volumes: Default::default(),
        ui_models: None,
    };
    event_loop.run_app(&mut app).map_err(|e| e.to_string())?;
    if let Some(summary) = app.stats.summary() {
        println!("frame rate: {summary}");
    }
    if let Some(parts) = crate::guard::times::summary() {
        println!("frame parts: {parts}");
    }
    if let Some(bytes) = pz_jobs::peak_memory() {
        println!("memory: {} MB at most", bytes >> 20);
    }
    app.error.take().map_or(Ok(()), Err)
}

impl App {
    /// A native window close saves an active session through the same
    /// quit path as the menu, then stops its owners before the GPU goes.
    fn close(&mut self) {
        let collection_deferral = pz_kahlua::gc::defer_collection();
        let current = self.states.current.take();
        let in_game = current
            .as_ref()
            .is_some_and(|s| s.borrow().class_name() == "zombie.gameStates.IngameState");
        let (screen_w, screen_h) = self.screen_size();
        let Some(lua) = self.lua.as_mut() else {
            crate::floor_world::retire_installed_floor_world();
            drop(collection_deferral);
            drain_retired_host_owners();
            return;
        };
        if in_game
            && pz_lua_api::bind_game_window::ok_to_save_on_exit()
            && !self.core.borrow().process_exit_requested()
        {
            if let Some(world) = self.world.as_mut() {
                let mut capture = |player: usize| {
                    let gpu = self.gpu.as_mut()?;
                    let num_players = pz_lua_api::bind_players::num_players().max(1) as usize;
                    crate::save_thumbnail::capture_for_player(gpu, player, num_players, screen_w, screen_h)
                };
                if let Err(error) = world.save_on_window_close_with_thumbnail(lua, Some(&mut capture)) {
                    crate::failure::record_first(&mut self.error, (format!("PlayerDB save host failure: {error}")).into());
                } else if pz_lua_api::bind_world::look_at_world(|w| w.cell.is_some()) {
                    // Native exit rereads currentCell before this second
                    // block: the first callback may clear or replace it.
                    lua.trigger_event("OnPostSave", &[]);
                }
            }
        }
        if let Some(current) = current {
            current.borrow_mut().exit(&mut StateCx {
                lua,
                launch: &self.launch,
                screen_w,
                screen_h,
                multiplier: 0.0,
                time_delta: 0.0,
                world: &mut self.world,
                shutdown: true,
                error: &mut self.error,
                retired_models: &mut self.retired_models,
                gpu: None,
            });
        }
        // A partially loaded world may have no current IngameState yet.
        if let Some(world) = self.world.as_mut() {
            if let Some(models) = world.models.take() {
                self.retired_models.push(models);
            }
            world.stop();
        }
        self.world = None;
        crate::floor_world::retire_installed_floor_world();
        // A close during loading does not pass through IngameState.KillCell.
        // Retire the in-process host's current cell after its owners stop.
        pz_lua_api::bind_world::set_cell(None);
        pz_lua_api::bind_sprites::install_sprite_manager(None);
        pz_lua_api::bind_world::square_queries::install_square_light(None);
        for mut models in self.retired_models.drain(..) {
            models.clear();
            if let Some(gpu) = self.gpu.as_mut() {
                models.prepare(gpu);
                gpu.clear_character_mesh_cache();
            }
        }
        // Error-only and partially booted sessions may never reach a frame
        // tail. Retire their pins after world teardown has ended every guard.
        drop(collection_deferral);
        drain_retired_host_owners();
    }

    /// A bar on black while the game loads: `done` of 1.
    fn show_loading(&mut self, done: f32) {
        let Some(gpu) = self.gpu.as_mut().filter(|_| self.window.is_some()) else { return };
        let (w, h) = gpu.size();
        let mut dl = pz_render::DrawList::default();
        let (bw, bh) = ((w / 5).max(120) as i32, (h / 270).max(3) as i32);
        let (x, y) = ((w as i32 - bw) / 2, h as i32 * 9 / 10);
        dl.renderi(None, x, y, bw, bh, pz_render::Rgba(1.0, 1.0, 1.0, 0.15));
        dl.renderi(None, x, y, (bw as f32 * done.clamp(0.0, 1.0)) as i32, bh, pz_render::Rgba(0.75, 0.1, 0.1, 1.0));
        let params = pz_gpu::FrameParams { clear: Some([0.0, 0.0, 0.0, 1.0]), ..pz_gpu::FrameParams::ui(w, h) };
        gpu.render_frame(&[(params, &dl)], &mut pz_lua_api::bind_render::textures().borrow_mut());
    }

    fn boot(&mut self) -> crate::failure::EngineResult<()> {
        let _collection_deferral = pz_kahlua::gc::defer_collection();
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&self.launch.game_dir)));
        fs.borrow_mut().set_cache_dir(&self.launch.cache_dir);
        // GameWindow.init: "Loading Mods" before initShared's UI packs.
        let mods_enabled = self.core.borrow().get_option_mods_enabled();
        crate::boot::load_default_mods(&mut fs.borrow_mut(), mods_enabled);
        self.show_loading(0.1);
        crate::boot::load_ui_packs(&fs.borrow());
        self.show_loading(0.2);
        // GameWindow.init: Languages.init and Translator.loadFiles come
        // before initShared loads the scripts.
        pz_lua_api::bind_text::load_translator(&fs.borrow(), &self.core.borrow())
            .map_err(|e| format!("text init: {e}"))?;
        crate::boot::load_scripts(&self.launch.game_dir, &fs)?;
        self.show_loading(0.4);
        // SoundManager.init / FMODManager.init (windowed runs; headless
        // runs keep the silent system).
        if let Some(file) = std::env::var_os("PZ_SOUND_TRACE") {
            if let Err(e) = crate::sound::install_trace(file.as_ref(), &self.launch.cache_dir, fs.clone(), &self.core.borrow()) {
                eprintln!("sound: {e}");
            }
        } else if self.window.is_some() {
            match crate::sound::install(
                &self.launch.game_dir,
                &self.launch.cache_dir,
                fs.clone(),
                &self.core.borrow(),
            ) {
                Ok(o) => self.audio = Some(o),
                Err(e) => eprintln!("sound: {e}"),
            }
        }
        self.ui_models = Some(crate::ui_models::install(&self.launch.game_dir, fs.clone()));
        // Controllers.create (GameWindow.init, before LuaManager.init).
        pz_lua_api::bind_joypad::set_cache_dir(&self.launch.cache_dir);
        self.gamepads = pz_input::with_controllers(|c| {
            pz_input::gamepads::Gamepads::new(&self.launch.game_dir, &self.launch.cache_dir, c)
        });
        self.show_loading(0.5);
        let mut lua = LuaManager::init(fs).map_err(|error| crate::failure::EngineError::lua("LuaManager.init", error))?;
        // GameWindow.init: Translator.loadFiles and TextManager.Init.
        pz_lua_api::bind_text::boot(&lua.fs.borrow(), &self.core.borrow())
            .map_err(|e| format!("text init: {e}"))?;
        pz_lua_api::hud::init_ui(&mut lua.thread);
        self.show_loading(0.7);
        lua.load_all_client();
        self.show_loading(0.9);
        pz_lua_api::bind_character_sim::load_zomboid_globals(lua.thread.globals());
        lua.trigger_event("OnGameBoot", &[]);
        self.lua = Some(lua);
        self.init_states()
    }

    /// The end of `GameWindow.init`: the listed states (entered by the
    /// first `states.update()`), or the development entry's game.
    fn init_states(&mut self) -> crate::failure::EngineResult<()> {
        match self.launch.start.clone() {
            Start::MainMenu => {
                // TODO(port): `TISLogoState` and `TermsOfServiceState` come
                // first (`loopToState = 1` outside debug, the terms screen).
                self.states.states.push(state(MainScreenState::default()));
            }
            Start::Game(g) => {
                // The main menu normally registers the shipped/default
                // and saved key bindings through MainOptions.loadKeys.
                // Development game entry bypasses that screen.
                crate::boot::load_key_bindings(self.lua.as_mut().ok_or("no Lua")?)?;
                {
                    let mut c = self.core.borrow_mut();
                    c.set_game_mode(&g.game_mode)
                        .map_err(|error| format!("set game mode: {error}"))?;
                    c.game_save_world = g.world.clone();
                    if g.new_game.is_some() {
                        c.game_map = g.map.clone();
                    }
                }
                if g.new_game.is_some() {
                    create_world(&self.launch.cache_dir, &g.world)?;
                }
                // `GameWindow.doRenderEvent(false)`;
                // `forceChangeState(LoadingQueueState.new())`.
                self.states
                    .force_next_state(state(LoadingQueueState::default()));
            }
        }
        Ok(())
    }

    /// The current state's class name (`GameWindow.states.current`).
    pub fn current_state(&self) -> Option<&'static str> {
        self.states.current_name()
    }

    fn screen_size(&self) -> (i32, i32) {
        let c = self.core.borrow();
        (c.get_screen_width().max(1), c.get_screen_height().max(1))
    }

    fn schedule_window_frame(&mut self, el: &ActiveEventLoop, redraw: bool) {
        let wake = self.frame_pacer.step(Instant::now(), &self.core.borrow().performance, redraw);
        match wake {
            Err(error) => {
                crate::failure::record_first(&mut self.error, error.into());
                el.exit();
            }
            Ok(Some(deadline)) => el.set_control_flow(ControlFlow::WaitUntil(deadline)),
            Ok(None) if redraw => {
                if !self.advance_frame() {
                    el.exit();
                }
            }
            Ok(None) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                el.set_control_flow(ControlFlow::Wait);
            }
        }
    }

    fn desktop_exit_requested(&self) -> bool {
        let core = self.core.borrow();
        core.close_requested || core.process_exit_requested()
    }

    /// Both event loops service Lua exit requests at a frame boundary. A
    /// startup script can request a close before the first frame is drawn.
    fn advance_frame(&mut self) -> bool {
        if !self.desktop_exit_requested() {
            crate::guard::times::of("lo demas", || self.frame());
            crate::guard::times::end_of_frame();
        }
        if self.desktop_exit_requested() {
            self.close();
            return false;
        }
        self.error.is_none()
    }

    fn frame(&mut self) {
        if self.error.is_some() {
            drain_retired_host_owners();
            return;
        }
        let Some(lua) = self.lua.as_mut() else { return };
        // While playing an error stops what was being done, as in the
        // original; the menus and what is made on loading go on.
        lua.thread.forgive.on = lua.thread.forgive.name_missing;
        let collection_deferral = pz_kahlua::gc::defer_collection();
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_frame);
        let dt = elapsed.as_secs_f32();
        self.last_frame = now;
        if self.states.current_name() == Some("zombie.gameStates.IngameState") {
            crate::guard::times::frame();
        }
        if let (Some(window), Some(gpu)) = (&self.window, &self.gpu) {
            if let Some(rates) = self.stats.frame(now, elapsed, gpu.images_shown()) {
                if self.display.show_fps {
                    window.set_title(&format!("{WINDOW_TITLE} - {rates}"));
                }
            }
        }
        if let (true, Some(gpu)) = (self.display.dynamic_scale, &mut self.gpu) {
            gpu.set_dynamic_scale(frame_budget(&self.core.borrow().performance));
        }
        // GameTime multiplier at 30 FPS reference, clamped like the original.
        let multiplier = (dt * 30.0).clamp(0.0, 5.0);
        // FPSTracking.frameStep: GameTime.fpsMultiplier = 60 / fps, at most 5.
        pz_lua_api::bind_climate::shared_game_time()
            .borrow_mut()
            .fps_multiplier = (dt * 60.0).min(5.0);
        // GameWindow.logic pumps the single-player server then client after
        // frame timing, before input/UI and pause capture, even while paused.
        pz_lua_api::global_objects::update_server(&mut lua.thread);
        pz_lua_api::global_objects::update_client(&mut lua.thread);
        pz_lua_api::bind_everyday_globals::deliver_commands(lua);
        let (w, h) = {
            let c = self.core.borrow();
            (c.get_screen_width().max(1), c.get_screen_height().max(1))
        };
        // GameWindow.logic: Controllers poll, Mouse/GameKeyboard/GameInput
        // updates, UIManager.update (with UITransition.UpdateAll), the
        // blocked-button and joypad pass after it, then states.update.
        if let Some(gp) = self.gamepads.as_mut() {
            pz_input::with_controllers(|c| gp.poll(c));
        }
        crate::iso_world::IsoWorld::with_zombies_at_hand(self.world.as_mut(), || pz_lua_api::bind_input::update(lua, dt));
        pz_lua_api::bind_misc::ui_transition_update_all();
        // The clicks of the menus are Lua too, and it may ask for the zombies.
        let updated = crate::guard::part("los menus", || {
            crate::iso_world::IsoWorld::with_zombies_at_hand(self.world.as_mut(), || UIManager::update(&mut lua.thread))
        })
        .unwrap_or(Ok(()));
        if let Err(error) = updated {
            crate::failure::play_on(&mut self.error, "los menus", crate::failure::EngineError::lua("UIManager.update", error));
            if self.error.is_some() {
                drop(collection_deferral);
                drain_retired_host_owners();
                return;
            }
        }
        crate::iso_world::IsoWorld::with_zombies_at_hand(self.world.as_mut(), || pz_lua_api::bind_input::after_ui_update(lua));
        if self.states.current_name() == Some("zombie.gameStates.IngameState") {
            crate::guard::part("construir", || {
                crate::iso_world::IsoWorld::with_zombies_at_hand(self.world.as_mut(), || crate::world_extras::build_cursor(lua))
            });
        }
        if self.states.current_name() == Some("zombie.gameStates.IngameState") { follow_zoom(&self.core, dt); }
        if let Some(w) = self.window.as_ref() {
            apply_window_requests(w, pz_lua_api::bind_input::take_window_requests());
        }
        // WorldMapImages.checkLoadingQueue() (after UIManager.resize).
        pz_lua_api::worldmap::check_loading_queue();
        // Lua's `forceChangeState` sets `states.forceNext` at once; the
        // machine reads it in its next update.
        if let Some(forced) = pz_lua_api::bind_game_window::take_forced_state() {
            self.states.force_next = forced.and_then(|s| match s {
                pz_lua_api::bind_game_window::ForcedState::LoadingQueue => {
                    Some(state(LoadingQueueState::default()))
                }
                // Debug/editor states are headless-noop transitions until
                // full editor UI states are ported.
                pz_lua_api::bind_game_window::ForcedState::Editor(_) => None,
            });
        }
        // MapCollisionData.instance.updateGameState().
        // GameWindow.logic snapshots this after UI/input callbacks. Paused
        // frames still update UI/audio/rendering, but never the game states.
        let game_paused = pz_lua_api::bind_climate::is_game_paused();
        if let Some(world) = self.world.as_mut() {
            let no_save = self.core.borrow().is_no_save();
            world.update_game_state(no_save, game_paused);
        }
        if game_paused {
            // TODO(port): IsoCamera.updateAll(). The paused event carries
            // the original constant zero and runs only in the ingame state.
            if self.states.current_name() == Some("zombie.gameStates.IngameState") {
                lua.trigger_event("OnTickEvenPaused", &[pz_kahlua::Value::Num(0.0)]);
            }
        } else {
            let mut cx = StateCx {
                lua: &mut *lua,
                launch: &self.launch,
                screen_w: w,
                screen_h: h,
                multiplier,
                time_delta: dt,
                world: &mut self.world,
                shutdown: false,
                error: &mut self.error,
                retired_models: &mut self.retired_models,
                gpu: self.gpu.as_mut(),
            };
            self.states.update(&mut cx);
        }
        // Direct game entry is a startup request. Once a session returns
        // to the menu, future loads use the choices made by the menu.
        if self.world.is_none()
            && self.states.current_name() == Some("zombie.gameStates.MainScreenState")
        {
            self.launch.start = Start::MainMenu;
        }
        // GameWindow.logic, after the states and `RunQueuedEvents`: with
        // `Core.debug`, `TOGGLE_LUA_CONSOLE` flips the debug console.
        // TODO(port): `TOGGLE_LUA_DEBUGGER` (the Lua debugger).
        // `isKeyPressed(KeybindId)` is `isKeyPressed(keybindId.getId())`.
        let debug = self.core.borrow().debug;
        if debug
            && pz_lua_api::bind_input::is_key_down_named("ToggleLuaConsole")
            && !pz_lua_api::bind_input::was_key_down_named("ToggleLuaConsole")
        {
            if let Some(console) = pz_ui::with_ui(|m| m.debug_console.clone()) {
                console.set_visible(!console.is_visible());
            }
        }
        for mut models in self.retired_models.drain(..) {
            models.clear();
            if let Some(gpu) = self.gpu.as_mut() {
                models.prepare(gpu);
                gpu.clear_character_mesh_cache();
            }
        }
        if self.error.is_some() {
            drop(collection_deferral);
            drain_retired_host_owners();
            return;
        }
        // SoundManager.instance.Update() (GameWindow.logic, "Sound").
        let toggle_music = pz_lua_api::bind_input::is_key_down_named("Toggle Music")
            && !pz_lua_api::bind_input::was_key_down_named("Toggle Music");
        crate::guard::part("el sonido", || pz_lua_api::bind_audio::sound_system()
            .borrow_mut()
            .with(|m, ctx| {
                m.set_music_inputs(crate::sound::music_inputs(&self.core.borrow()));
                self.option_volumes.follow(&self.core.borrow(), m, ctx.backend);
                let markers = m.update_with_ambient_context(toggle_music, ctx, |ctx, count| {
                    if !game_paused {
                        if let Some(world) = &mut self.world {
                            world.ambient_parameters.update(ctx, count, &self.core.borrow());
                        }
                    }
                });
                if let Some(world) = &self.world {
                    for (id, name, _) in markers {
                        world.ambient_parameters.timeline_marker(id, &name);
                    }
                }
            }));
        if let Some(sound) = self.audio.as_mut() { sound.follow(); }
        if let Some(world) = self.world.as_mut() { world.update_house_alarms(lua); }
        pz_ui::with_ui(|m| m.mouse.end_frame());
        // The avatars' texture jobs (ModelInstanceTextureCreator) before
        // the UI draws them.
        if let Some(u) = self.ui_models.as_ref() {
            // GameTime.getTimeDelta(): the 30 FPS multiplier over 30.
            u.borrow_mut().set_time_delta(multiplier / 30.0);
            if let Some(gpu) = self.gpu.as_mut() {
                crate::guard::part("los personajes de los menus", || u.borrow_mut().prepare(gpu));
            }
        }
        // GameWindow.render: states.render.
        if let (Some(world), Some(gpu)) = (self.world.as_mut(), self.gpu.as_mut()) {
            if let Some(models) = world.models.as_mut() {
                crate::guard::part("los modelos", || models.prepare(gpu));
            }
        }
        // The commands' room is kept from one frame to the next.
        let mut dl = pz_render::DrawList { cmds: std::mem::take(&mut self.draw_room) };
        {
            let mut cx = StateCx {
                lua: &mut *lua,
                launch: &self.launch,
                screen_w: w,
                screen_h: h,
                multiplier,
                time_delta: dt,
                world: &mut self.world,
                shutdown: false,
                error: &mut self.error,
                retired_models: &mut self.retired_models,
                gpu: self.gpu.as_mut(),
            };
            // SpriteRenderer brackets the frame holding the UI's map draws
            // with WorldMapImages.startFrame/endFrame.
            pz_lua_api::worldmap::start_frame();
            crate::guard::times::of("preparar el dibujo", || self.states.render(&mut cx, &mut dl));
            pz_lua_api::worldmap::end_frame();
        }
        if self.error.is_some() {
            drop(collection_deferral);
            drain_retired_host_owners();
            return;
        }
        if self.states.current_name() == Some("zombie.gameStates.IngameState") {
            crate::effort::frame(now.elapsed(), frame_budget(&self.core.borrow().performance));
        }
        let vsync_changes = self.core.borrow_mut().take_vsync_requests();
        if let Some(gpu) = self.gpu.as_mut() {
            for enabled in vsync_changes {
                gpu.set_vsync(enabled);
            }
            let tm = pz_lua_api::bind_render::textures();
            let params = pz_gpu::FrameParams {
                clear: Some([0.0, 0.0, 0.0, 1.0]),
                ..pz_gpu::FrameParams::ui(w as u32, h as u32)
            };
            let frame = [(params, &dl)];
            if self.core.borrow().screenshot_requested() {
                match gpu.render_frame_capture(&frame, &mut tm.borrow_mut()) {
                    Ok(pixels) => {
                        let save_dir = self.world.as_ref().map(|world| world.save_dir.as_path());
                        for request in self.core.borrow_mut().take_screenshot_requests() {
                            if let Err(error) = crate::screenshot::save(request, gpu.size(), &pixels, &self.launch.cache_dir, save_dir) {
                                eprintln!("ERROR: saving screenshot: {error}");
                            }
                        }
                    }
                    Err(error) => eprintln!("ERROR: capturing screenshot: {error}"),
                }
            } else {
                crate::guard::part("la grafica", || gpu.render_frame(&frame, &mut tm.borrow_mut()));
            }
            if record_gpu_fault(&mut self.error, gpu.error()) {
                drop(collection_deferral);
                drain_retired_host_owners();
                return;
            }
        }
        dl.cmds.clear();
        self.draw_room = dl.cmds;
        // `if (doRenderEvent) onRender()`: OnRenderTick after the frame.
        if pz_lua_api::bind_game_window::render_event_enabled() {
            lua.trigger_event("OnRenderTick", &[]);
        }
        // Core.DoFrameReady -> Core.updateKeyboard: focused text entry.
        pz_lua_api::bind_uitextbox2::update_keyboard(&mut lua.thread);
        // Interpreter call boundaries can occur inside WORLD/sprite scopes.
        // Only this outer boundary permits final host destructors to reenter.
        drop(collection_deferral);
        drain_retired_host_owners();
    }
}

/// Stop the frame at the same first-failure boundary as other engine errors.
fn record_gpu_fault(
    slot: &mut Option<crate::failure::EngineError>,
    fault: Option<pz_gpu::GpuError>,
) -> bool {
    if let Some(fault) = fault {
        crate::failure::record_first(slot, format!("graphics frame failed: {fault}").into());
        true
    } else {
        false
    }
}

/// Outermost frame/error/close boundary, after all world, sprite and entity
/// guards have ended. Retired payloads can reenter host registration on drop.
fn drain_retired_host_owners() {
    crate::iso_world::drain_retired_world_objects();
    pz_inventory::component_host::drain_retired_components();
    drop(pz_scripts::objects::entity::components::attributes::take_retired_attribute_templates());
    drop(pz_scripts::texture_capture::take_retired_textures());
    drop(pz_render::take_retired_texture_loaders());
    pz_kahlua::gc::drain_retired_table_values();
    pz_lua_api::component_gc::retry_pending();
    for fault in pz_lua_api::component_gc::take_registration_faults() {
        eprintln!("component registration: {fault}");
    }
    for fault in pz_lua_api::bind_world_object::take_native_class_faults() {
        eprintln!("world native class registration: {fault}");
    }
    for fault in pz_lua_api::bind_designation::take_native_class_faults() {
        eprintln!("designation native class registration: {fault}");
    }
    let _ = pz_kahlua::gc::collect_pending();
}

/// Declared before App so unwinding and boot failures release host pins only
/// after the application's fields and all scoped guards have been dropped.
struct HostRetirementBoundary;
impl Drop for HostRetirementBoundary {
    fn drop(&mut self) {
        drain_retired_host_owners();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let (w, h) = self.screen_size();
        let attrs = Window::default_attributes()
            .with_title(WINDOW_TITLE)
            // Shown once there is something in it: Windows paints it white.
            .with_visible(false)
            .with_fullscreen(self.display.fullscreen.then_some(winit::window::Fullscreen::Borderless(None)))
            .with_inner_size(winit::dpi::PhysicalSize::new(w as u32, h as u32));
        let window = match el.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                eprintln!("window: {e}");
                el.exit();
                return;
            }
        };
        let size = window.inner_size();
        self.core
            .borrow_mut()
            .set_screen_size(size.width as i32, size.height as i32);
        let graphics = match self.display.dlss {
            Some(quality) => pz_gpu::Gpu::with_dlss(window.clone(), size.width, size.height, quality),
            None => pz_gpu::Gpu::new(window.clone(), size.width, size.height),
        };
        match graphics {
            Ok(mut g) => {
                println!("graphics: {}", g.adapter());
                match g.dlss() {
                    Some(Ok(())) => println!("DLSS: on"),
                    Some(Err(why)) => println!("DLSS: off, {why}"),
                    None => {}
                }
                g.set_vsync(self.core.borrow().get_option_v_sync());
                let images = self.display.images_per_frame.unwrap_or(if g.is_discrete() { 2 } else { 1 });
                println!("images per frame: {images}");
                g.set_frame_generation(images);
                g.set_world_scale(self.display.world_scale);
                // Those of the other times are built while the menu loads.
                g.remember_pipelines(self.launch.cache_dir.join("pipelines.txt"));
                pz_lua_api::bind_render::textures().borrow_mut().card_compression = g.has_compression();
                self.gpu = Some(g);
            }
            Err(e) => eprintln!("graphics: {e}"),
        }
        self.window = Some(window.clone());
        self.show_loading(0.0);
        window.set_visible(true);
        window.focus_window();
        self.show_loading(0.0);
        if let Err(e) = self.boot() {
            crate::failure::record_first(&mut self.error, e);
            el.exit();
        } else {
            // Loading is not part of the frame rate.
            self.last_frame = Instant::now();
            self.frame_pacer = FramePacer::new(self.last_frame);
            self.stats = FrameStats::new(self.last_frame);
        }
    }

    fn device_event(&mut self, _el: &ActiveEventLoop, _id: DeviceId, event: DeviceEvent) {
        if let DeviceEvent::MouseMotion { delta } = event {
            pz_input::add_mouse_motion(delta.0, delta.1);
        }
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        // GLFW's key, char, cursor, button and scroll callbacks.
        pz_input::with_input(|i| pz_input::winit::handle(i, &event));
        match event {
            WindowEvent::CloseRequested => {
                self.close();
                el.exit();
            }
            WindowEvent::Resized(size) => {
                if let Some(g) = self.gpu.as_mut() {
                    g.resize(size.width.max(1), size.height.max(1));
                }
                self.core
                    .borrow_mut()
                    .set_screen_size(size.width.max(1) as i32, size.height.max(1) as i32);
            }
            WindowEvent::RedrawRequested => {
                self.schedule_window_frame(el, true);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() && !el.exiting() {
            self.schedule_window_frame(el, false);
        }
    }
}

/// `UIManager.update`'s end and `MultiTextureFBO2.update`: the wheel no menu
/// took and the zoom keys choose a level, and the zoom goes to it.
fn follow_zoom(core: &RefCell<pz_core::core::Core>, seconds: f32) {
    use pz_lua_api::bind_input::{is_key_down_named, was_key_down_named};
    let mut steps = vec![pz_ui::with_ui(|m| std::mem::take(&mut m.mouse.zoom_scroll))];
    if !pz_lua_api::bind_climate::is_game_paused() {
        for (name, by) in [("Zoom in", -1), ("Zoom out", 1)] {
            if is_key_down_named(name) && !was_key_down_named(name) { steps.push(by); }
        }
    }
    let mut core = core.borrow_mut();
    for by in steps.into_iter().filter(|by| *by != 0) { core.do_zoom_scroll(0, by); }
    for player in 0..pz_lua_api::bind_players::MAX_PLAYERS { core.offscreen_buffer.update_zoom(player, seconds); }
}

/// `Mouse.setXY`, `Mouse.setCursorVisible` and grabbing, as GLFW does
/// them on the window.
fn apply_window_requests(w: &Window, requests: Vec<pz_input::WindowRequest>) {
    use pz_input::WindowRequest::*;
    for r in requests {
        match r {
            SetCursorPosition(x, y) => {
                let _ = w.set_cursor_position(winit::dpi::PhysicalPosition::new(x, y));
            }
            SetGrabbed(g) => {
                let mode = if g {
                    winit::window::CursorGrabMode::Confined
                } else {
                    winit::window::CursorGrabMode::None
                };
                if w.set_cursor_grab(mode).is_err() && g {
                    let _ = w.set_cursor_grab(winit::window::CursorGrabMode::Locked);
                }
            }
            SetCursorVisible(v) => w.set_cursor_visible(v),
            SetMouseLook(on) => {
                use winit::window::CursorGrabMode;
                if on {
                    if w.set_cursor_grab(CursorGrabMode::Locked).is_err() {
                        let _ = w.set_cursor_grab(CursorGrabMode::Confined);
                    }
                } else {
                    let _ = w.set_cursor_grab(CursorGrabMode::None);
                }
                w.set_cursor_visible(!on);
            }
        }
    }
}

/// Boot headless, run `frames` frames and return the last frame as RGBA
/// pixels (width, height, data).
pub fn render_headless(launch: Launch, frames: u32) -> crate::failure::EngineResult<(u32, u32, Vec<u8>)> {
    let _retirement_boundary = HostRetirementBoundary;
    let mut app = headless_app(launch)?;
    let (w, h) = app.screen_size();
    let mut gpu = pz_gpu::Gpu::new_headless(w as u32, h as u32).map_err(|e| e.to_string())?;
    // Development harness: `PZ_HEADLESS_UPSCALE=<ratio>` and
    // `PZ_HEADLESS_IMAGES=<n>` draw as with DLSS and generated images.
    let env = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<f32>().ok());
    gpu.rehearse(env("PZ_HEADLESS_UPSCALE"), env("PZ_HEADLESS_IMAGES").map_or(1, |n| n as u32));
    if env("PZ_HEADLESS_TIMES").is_some() {
        // As on a window.
        pz_lua_api::bind_render::textures().borrow_mut().card_compression = gpu.has_compression();
    }
    app.gpu = Some(gpu);
    app.boot()?;
    run_headless_lua(&mut app)?;
    let running = run_frames(&mut app, frames);
    if let Some(error) = app.error.take() {
        return Err(error);
    }
    let pixels = app.gpu.as_ref().ok_or_else(|| "missing offscreen GPU".to_owned())
        .and_then(|gpu| gpu.try_read_pixels().map_err(|e| format!("offscreen readback: {e}")));
    let shutdown = if running { close_headless(&mut app) } else { Ok(()) };
    let pixels = pixels?;
    shutdown?;
    Ok((w as u32, h as u32, pixels))
}

/// Boot headless without a GPU and run `frames` frames (logic and the
/// draw lists, nothing presented); returns the state the machine is in.
pub fn run_headless(launch: Launch, frames: u32) -> crate::failure::EngineResult<Option<&'static str>> {
    let _retirement_boundary = HostRetirementBoundary;
    let mut app = headless_app(launch)?;
    app.boot()?;
    run_headless_lua(&mut app)?;
    let running = run_frames(&mut app, frames);
    if let Some(error) = app.error.take() {
        return Err(error);
    }
    let state = app.current_state();
    if running {
        close_headless(&mut app)?;
    }
    Ok(state)
}

/// The end of a headless run is the window closing: `GameWindow.exit`
/// saves a game in progress (the local players, `GameWindow.save(true)`).
fn close_headless(app: &mut App) -> crate::failure::EngineResult<()> {
    app.close();
    match app.error.take() {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn headless_app(launch: Launch) -> crate::failure::EngineResult<App> {
    let core = launch_core(&launch)?;
    // `PZ_HEADLESS_VIEW=all`: as somebody plays it, not only what is seen.
    if std::env::var_os("PZ_HEADLESS_VIEW").is_some_and(|v| v == "all") {
        pz_world_render::lighting::set_full_view(true);
    }
    Ok(App {
        launch,
        display: Display::default(),
        window: None,
        gpu: None,
        lua: None,
        core,
        states: GameStateMachine::default(),
        world: None,
        error: None,
        retired_models: Vec::new(),
        draw_room: Vec::new(),
        last_frame: Instant::now(),
        frame_pacer: FramePacer::new(Instant::now()),
        stats: FrameStats::new(Instant::now()),
        gamepads: None,
        audio: None,
        option_volumes: Default::default(),
        ui_models: None,
    })
}

/// Development harness: `PZ_HEADLESS_LUA=<file>` runs a Lua file after
/// boot (e.g. to open a screen before the frames).
fn run_headless_lua(app: &mut App) -> crate::failure::EngineResult<()> {
    let _collection_deferral = pz_kahlua::gc::defer_collection();
    if let Some(path) = std::env::var_os("PZ_HEADLESS_LUA").filter(|p| !p.is_empty()) {
        let src = std::fs::read_to_string(&path).map_err(|e| format!("PZ_HEADLESS_LUA: {e}"))?;
        let lua = app.lua.as_mut().ok_or("no Lua")?;
        run_headless_source(lua, &src)?;
    }
    Ok(())
}

fn run_headless_source(lua: &mut LuaManager, source: &str) -> crate::failure::EngineResult<()> {
    let f = pz_kahlua::stdlib::load_string(source, Some("headless"), lua.thread.globals().clone())
        .map_err(|error| crate::failure::EngineError::lua("PZ_HEADLESS_LUA compile", error))?;
    lua.thread.pcall_ex(&f, &[])
        .map_err(|(_, _, error)| crate::failure::EngineError::lua("PZ_HEADLESS_LUA run", error))?;
    Ok(())
}

/// Returns true if the frame limit was reached with the session still open.
fn run_frames(app: &mut App, frames: u32) -> bool {
    let script = headless_input_script();
    let env = |name: &str| std::env::var(name).ok().and_then(|n| n.parse::<u32>().ok());
    let trace = env("PZ_HEADLESS_TRACE");
    // How long each frame says it took, in milliseconds.
    let step = u64::from(env("PZ_HEADLESS_MS").unwrap_or(33));
    // From which frame on to count what each part of it costs.
    let timed = env("PZ_HEADLESS_TIMES");
    let began = pz_ui::manager::now_ms();
    for frame in 0..frames {
        if timed.is_some() {
            // The menus go by the clock, and what the software graphics
            // card takes is not the game's.
            pz_ui::with_ui(|m| m.time_override_ms = Some(began + i64::from(frame) * step as i64));
        }
        if timed == Some(frame) {
            crate::guard::times::start();
        }
        if app.error.is_some() {
            return false;
        }
        for (_, todo) in script.iter().filter(|(at, _)| *at == frame) {
            match todo {
                HeadlessStep::Key(key, status) => pz_input::with_input(|s| s.key(*key, *status)),
                HeadlessStep::MouseMove(x, y) => pz_input::with_input(|s| s.cursor_moved(*x, *y)),
                HeadlessStep::MouseButton(button, down) => pz_input::with_input(|s| s.mouse_button(*button as usize, *down)),
                HeadlessStep::Wheel(steps) => pz_input::with_input(|s| s.scroll(*steps)),
                HeadlessStep::Png(path) => {
                    let Some(gpu) = app.gpu.as_ref() else { continue };
                    let (w, h) = gpu.size();
                    let save = |path: &str, p: &[u8]| std::fs::write(path, stbi_write_png(p, w as usize, h as usize, 4, false)).map_err(|e| e.to_string());
                    let mut saved = gpu.try_read_pixels().map_err(|e| e.to_string()).and_then(|p| save(path, &p));
                    for (i, p) in gpu.read_generated().iter().enumerate() {
                        saved = saved.and_then(|()| save(&format!("{path}.{}.png", i + 1), p));
                    }
                    if let Err(error) = saved { eprintln!("PZ_HEADLESS_INPUT: {path}: {error}"); }
                }
            }
        }
        app.last_frame = Instant::now() - Duration::from_millis(step);
        if !app.advance_frame() {
            return false;
        }
        if timed.is_some() {
            // A software graphics card would take the cores of the next frame.
            let _ = app.gpu.as_ref().map(|gpu| gpu.try_read_pixels());
        }
        if trace.is_some_and(|n| n > 0 && frame % n == 0) {
            trace_frame(app, frame);
        }
    }
    if let Some(parts) = crate::guard::times::summary() {
        eprintln!("frame parts: {parts}");
        if let Some(memory) = app.gpu.as_ref().and_then(|gpu| gpu.memory()) {
            eprintln!("graphics memory: {memory}");
        }
    }
    true
}

/// What a line of the `PZ_HEADLESS_INPUT` script does.
enum HeadlessStep {
    Key(i32, i32),
    MouseMove(f64, f64),
    MouseButton(i32, bool),
    /// Turn the wheel: up is one step closer.
    Wheel(f64),
    /// Save the last frame as a PNG, and those generated before it.
    Png(String),
}

/// Development harness: `PZ_HEADLESS_INPUT=<file>` feeds input to the
/// headless frames, one per line (`#` comments):
/// `<frame> <lwjgl key> down|up`, `<frame> mouse <x> <y>`,
/// `<frame> button <n> down|up`, `<frame> wheel <steps>` or
/// `<frame> png <file>`.
fn headless_input_script() -> Vec<(u32, HeadlessStep)> {
    let Some(path) = std::env::var_os("PZ_HEADLESS_INPUT").filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    let Ok(src) = std::fs::read_to_string(&path) else {
        eprintln!("PZ_HEADLESS_INPUT: cannot read {}", path.to_string_lossy());
        return Vec::new();
    };
    src.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim())
        .filter(|l| !l.is_empty())
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let frame = it.next()?.parse().ok()?;
            let down = |word: &str| match word {
                "down" => Some(1),
                "up" => Some(0),
                _ => None,
            };
            let step = match it.next()? {
                "mouse" => HeadlessStep::MouseMove(it.next()?.parse().ok()?, it.next()?.parse().ok()?),
                "button" => HeadlessStep::MouseButton(it.next()?.parse().ok()?, down(it.next()?)? == 1),
                "wheel" => HeadlessStep::Wheel(it.next()?.parse().ok()?),
                "png" => HeadlessStep::Png(it.next()?.to_string()),
                key => HeadlessStep::Key(key.parse().ok()?, down(it.next()?)?),
            };
            Some((frame, step))
        })
        .collect()
}

/// The clips a character is playing, each with its layer, how much it counts
/// and how far it is.
fn playing(app: &App, id: i32) -> String {
    let Some((player, _)) = app.world.as_ref().and_then(|w| w.models.as_ref()?.animation(id)) else { return String::new() };
    player.tracks().iter().filter(|t| t.blend_weight() > 0.01).fold(String::new(), |all, t| {
        all + &format!(" {}#{}:{:.0}%@{:.2}x{:.2}", t.name(), t.layer_depth, t.blend_weight() * 100.0, t.current_time_fraction(), t.speed_delta())
    })
}

/// Development harness: `PZ_HEADLESS_TRACE=<n>` prints the local player's
/// position and action state and the live zombie count every `n` frames.
fn trace_frame(app: &App, frame: u32) {
    let zombies = app.world.as_ref().map_or(0, |w| w.zombies.len());
    let player = pz_lua_api::bind_players::player(0).and_then(|p| {
        p.try_borrow().ok().map(|c| {
            format!(
                "player ({:.2},{:.2},{:.2}) state={} zoom={:.2}{}",
                c.vars.x,
                c.vars.y,
                c.vars.z,
                c.state.action_context.current_state_name(),
                app.core.borrow().get_zoom(0),
                playing(app, c.id)
            )
        })
    });
    eprintln!(
        "[trace {frame}] state={:?} paused={} zombies={zombies} {}",
        app.current_state(),
        pz_lua_api::bind_climate::is_game_paused(),
        player.unwrap_or_else(|| "no player".into())
    );
}

#[cfg(test)]
mod retirement_tests;
#[cfg(test)]
mod session_tests;

#[cfg(test)]
mod error_boundary_tests;

#[cfg(test)]
mod close_save_tests;

#[cfg(test)]
mod display_tests;

#[cfg(test)]
mod gpu_fault_tests {
    use super::record_gpu_fault;
    use pz_gpu::GpuError;

    #[test]
    fn gpu_fault_stops_frame_with_readable_cause() {
        let mut error = None;
        assert!(!record_gpu_fault(&mut error, None));
        assert!(error.is_none());
        assert!(record_gpu_fault(
            &mut error,
            Some(GpuError::DeviceLost("driver reset".into()))
        ));
        assert_eq!(
            error.unwrap().to_string(),
            "graphics frame failed: GPU device lost: driver reset"
        );
    }

    #[test]
    fn gpu_fault_preserves_first_engine_error() {
        let mut error = Some("earlier failure".into());
        assert!(record_gpu_fault(
            &mut error,
            Some(GpuError::Allocation("atlas".into()))
        ));
        assert_eq!(error.unwrap().to_string(), "earlier failure");
    }
}
