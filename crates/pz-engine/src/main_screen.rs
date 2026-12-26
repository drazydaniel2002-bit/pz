//! `zombie.gameStates.MainScreenState`: the title screen's own drawing
//! (background, lightning, logo) around the Lua main menu.

use std::cell::RefCell;
use std::rc::Rc;

use crate::game_state::{GameState, StateAction, StateCx};
use pz_kahlua::LuaError;
use pz_lua_api::bind_video::{VideoRef, VideoTexture};
use pz_lua_api::LuaManager;
use pz_render::{DrawList, Rgba, Texture};
use pz_text::UIFont;
use pz_ui::UIManager;

const GL_SRC_ALPHA: u32 = 770;
const GL_ONE_MINUS_SRC_ALPHA: u32 = 771;
const GL_ONE: u32 = 1;

/// `MainScreenState.ScreenElement`.
pub struct ScreenElement {
    pub tex: Option<Texture>,
    pub x: i32,
    pub y: i32,
    pub alpha: f32,
    pub target_alpha: f32,
    pub alpha_step: f32,
}

impl ScreenElement {
    fn update(&mut self, multiplier: f32) {
        if self.alpha < self.target_alpha {
            self.alpha = (self.alpha + self.alpha_step * multiplier).min(self.target_alpha);
        } else if self.alpha > self.target_alpha {
            self.alpha = (self.alpha - self.alpha_step * multiplier).max(self.target_alpha);
        }
    }
}

#[derive(Default)]
pub struct MainScreenState {
    pub elements: Vec<ScreenElement>,
    pub lightning_delta: f32,
    pub lightning_target_delta: f32,
    pub lightning_full_timer: f32,
    pub lightning_count: f32,
    pub lightning_time: f32,
    pub light_off_count: f32,
    pub show_logo: bool,
    pub fade_alpha: f32,
    pub total_scale: f32,
    /// `videoTex`: the title video (`title_screen_background.bik`).
    pub video_tex: Option<VideoRef>,
    /// Why the game's Lua could not make the menu, when it could not: said
    /// on the screen, which would otherwise stay empty.
    pub menu_failure: Vec<String>,
}

fn tex(path: &str) -> Option<Texture> {
    pz_render::get_shared_texture(path)
}

/// What Lua said while the menu was being made.
#[derive(Default)]
struct Said {
    /// The last exception logged.
    error: String,
    /// The exception of the first failure inside `LoadMainScreenPanel`, and
    /// the line of Lua it comes from.
    first: Vec<String>,
    /// Whether it got out of `LoadMainScreenPanel`: there is no menu.
    fatal: bool,
}

impl Said {
    fn hear(&mut self, text: &str) {
        if !text.contains("LoadMainScreenPanel") {
            return;
        }
        if !text.starts_with("dumping Lua stack trace") {
            self.fatal = true;
        } else if self.first.is_empty() {
            // The innermost function comes first.
            let place = text.lines().map(str::trim).find(|l| l.starts_with("Lua("));
            self.first = std::iter::once(self.error.clone()).chain(place.map(str::to_string)).collect();
        }
    }
}

/// `OnMainMenuEnter`, and what stopped the menu if something did.
fn enter_menu(lua: &mut LuaManager) -> Vec<String> {
    let said: Rc<RefCell<Said>> = Rc::default();
    let nothing = || (Box::new(|_: &LuaError| {}), Box::new(|_: &str| {}));
    let (no_exception, no_log) = nothing();
    let log_exception = Rc::new(RefCell::new(std::mem::replace(&mut lua.thread.log_exception, no_exception)));
    let log = Rc::new(RefCell::new(std::mem::replace(&mut lua.thread.log, no_log)));
    let (heard, on) = (said.clone(), log_exception.clone());
    lua.thread.log_exception = Box::new(move |e| {
        heard.borrow_mut().error = pz_kahlua::error_log::throwable_string(e);
        (on.borrow_mut())(e);
    });
    let (heard, on) = (said.clone(), log.clone());
    lua.thread.log = Box::new(move |text| {
        heard.borrow_mut().hear(text);
        (on.borrow_mut())(text);
    });
    lua.trigger_event("OnMainMenuEnter", &[]);
    // Dropping the hooks above leaves these the only owners.
    let (no_exception, no_log) = nothing();
    lua.thread.log_exception = no_exception;
    lua.thread.log = no_log;
    if let Some(hook) = Rc::into_inner(log_exception) {
        lua.thread.log_exception = hook.into_inner();
    }
    if let Some(hook) = Rc::into_inner(log) {
        lua.thread.log = hook.into_inner();
    }
    let mut said = said.borrow_mut();
    if said.fatal { std::mem::take(&mut said.first) } else { Vec::new() }
}

/// Names once, in the log, what the installed game's Lua uses and is not
/// here yet.
fn report_missing(lua: &mut LuaManager) {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if !lua.thread.forgive.name_missing || DONE.replace(true) {
        return;
    }
    let jar = pz_classfile::Jar::open(lua.fs.borrow().base.join("projectzomboid.jar")).ok();
    pz_lua_api::lua_census::report(&mut lua.thread, jar.as_ref());
}

impl MainScreenState {
    /// `enter()`.
    pub fn enter(&mut self, lua: &mut LuaManager, screen_w: i32, screen_h: i32) {
        self.elements.clear();
        self.total_scale = screen_h as f32 / 1080.0;
        let logo = tex("media/ui/PZ_Logo.png");
        let lw = logo.as_ref().map_or(0, |t| t.width) as f32;
        let y = (screen_h as f32 * 0.7) as i32;
        self.elements.push(ScreenElement {
            x: screen_w / 2 - (lw * self.total_scale) as i32 / 2,
            y: y - (350.0 * self.total_scale) as i32,
            tex: logo,
            alpha: 0.0,
            target_alpha: 1.0,
            alpha_step: 0.2 * 0.9,
        });
        self.menu_failure = enter_menu(lua);
        report_missing(lua);
        if !self.menu_failure.is_empty() {
            println!("menu: {}", self.menu_failure.join(" "));
        }
        pz_lua_api::bind_game_window::set_main_screen_instance();
    }

    /// `update()`.
    pub fn update(&mut self, lua: &mut LuaManager, multiplier: f32) {
        lua.trigger_event("OnFETick", &[0.0.into()]);
        for e in &mut self.elements {
            e.update(multiplier);
        }
    }

    /// `render()`: black fill, background, then the UI.
    pub fn render(&mut self, lua: &mut LuaManager, out: &mut DrawList, screen_w: i32, screen_h: i32, multiplier: f32) {
        self.lightning_time += multiplier;
        out.blend_func(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        out.renderi(None, 0, 0, screen_w, screen_h, Rgba(0.0, 0.0, 0.0, 1.0));
        out.blend_func(GL_SRC_ALPHA, GL_SRC_ALPHA);
        self.render_background(out, screen_w, screen_h, multiplier);
        UIManager::render(&mut lua.thread);
        pz_ui::with_ui(|m| m.sprite.lower_into(out));
        pz_ui::with_ui(|m| m.sprite.clear());
        self.render_failure(out, screen_w, screen_h);
        if self.fade_alpha > 0.0 {
            out.renderi(None, 0, 0, screen_w, screen_h, Rgba(0.0, 0.0, 0.0, self.fade_alpha));
        }
    }

    fn render_failure(&self, out: &mut DrawList, sw: i32, sh: i32) {
        if self.menu_failure.is_empty() {
            return;
        }
        let head = "El menú principal no se ha podido abrir con esta versión de Project Zomboid.";
        let tail = "Cierra la ventana y manda el registro completo (botón «registros» del launcher).";
        let lines = std::iter::once(head).chain(self.menu_failure.iter().map(String::as_str)).chain([tail]);
        out.blend_func(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        out.renderi(None, 0, sh / 2 - 70, sw, 140, Rgba(0.0, 0.0, 0.0, 0.8));
        let Some(text) = pz_lua_api::bind_text::text_manager() else { return };
        for (i, line) in lines.enumerate() {
            let y = f64::from(sh / 2 - 56 + 30 * i as i32);
            text.borrow().draw_string_centre(out, Some(UIFont::Medium), f64::from(sw / 2), y, line, 1.0, 1.0, 1.0, 1.0);
        }
    }

    /// `exit()`'s video part: closes the title video.
    pub fn exit_video(&mut self) {
        if let Some(v) = self.video_tex.take() {
            v.close_and_destroy();
        }
    }

    /// `renderVideo()`: the title video scaled to the largest 16:9 box
    /// centred on the screen; false when it cannot play.
    fn render_video(&mut self, out: &mut DrawList, sw: i32, sh: i32) -> bool {
        if self.video_tex.is_none() {
            self.video_tex = VideoTexture::get_or_create("title_screen_background.bik", 1920, 1080, true);
        }
        let Some(v) = self.video_tex.as_ref().filter(|v| v.is_valid()) else { return false };
        v.render_frame();
        let scale = (sw as f32 / 16.0).min(sh as f32 / 9.0);
        let width = (scale * 16.0) as i32;
        let height = (scale * 9.0) as i32;
        let x = (sw - width) / 2;
        let y = (sh - height) / 2;
        out.renderi(Some(&v.texture()), x, y, width, height, Rgba(1.0, 1.0, 1.0, 1.0));
        true
    }

    /// `renderBackground()`: the title video, or the stills when video
    /// effects are off or the video cannot play.
    fn render_background(&mut self, out: &mut DrawList, sw: i32, sh: i32, multiplier: f32) {
        if self.lightning_target_delta == 0.0 && self.lightning_delta != 0.0 && self.lightning_delta < 0.6 && self.lightning_count == 0.0 {
            self.lightning_target_delta = 1.0;
            self.lightning_count = 1.0;
        }
        if self.lightning_target_delta == 1.0
            && self.lightning_delta == 1.0
            && (self.lightning_full_timer > 1.0 && self.lightning_count == 0.0 || self.lightning_full_timer > 10.0)
        {
            self.lightning_target_delta = 0.0;
            self.lightning_full_timer = 0.0;
        }
        if self.lightning_target_delta == 1.0 && self.lightning_delta == 1.0 {
            self.lightning_full_timer += multiplier;
        }
        if self.lightning_delta != self.lightning_target_delta {
            if self.lightning_delta < self.lightning_target_delta {
                self.lightning_delta += 0.17 * multiplier;
                if self.lightning_delta > self.lightning_target_delta {
                    self.lightning_delta = self.lightning_target_delta;
                    if self.lightning_delta == 1.0 {
                        self.show_logo = true;
                    }
                }
            }
            if self.lightning_delta > self.lightning_target_delta {
                self.lightning_delta -= 0.025 * multiplier;
                if self.lightning_count == 0.0 {
                    self.lightning_delta -= 0.1;
                }
                if self.lightning_delta < self.lightning_target_delta {
                    self.lightning_delta = self.lightning_target_delta;
                    self.lightning_count = 0.0;
                }
            }
        }
        // TODO(rand): `Rand.Next(150) == 0` sets lightOffCount (unused here).
        let a = 1.0 - self.lightning_delta * 0.6;
        let video_effects = pz_lua_api::bind_core::shared_core().borrow().get_option_do_video_effects();
        if video_effects && self.render_video(out, sw, sh) {
            return;
        }
        self.render_original_background(out, sw, sh, a);
    }

    /// `renderOriginalBackground(a)`.
    fn render_original_background(&mut self, out: &mut DrawList, sw: i32, sh: i32, a: f32) {
        let (Some(l), Some(l2), Some(l3), Some(l4)) =
            (tex("media/ui/Title.png"), tex("media/ui/Title2.png"), tex("media/ui/Title3.png"), tex("media/ui/Title4.png"))
        else {
            return;
        };
        let he = sh as f32 / 1080.0;
        let wi = l.width as f32 * he;
        let wi2 = l2.width as f32 * he;
        let mut bigger = sw as f32 - (wi + wi2);
        if bigger >= 0.0 {
            bigger = 0.0;
        }
        let he1 = 1024.0 * he;
        let c = |al: f32| Rgba(1.0, 1.0, 1.0, al);
        let b = bigger as i32;
        out.renderi(Some(&l), b, 0, wi as i32, he1 as i32, c(a));
        out.renderi(Some(&l2), b + wi as i32, 0, wi as i32, he1 as i32, c(a));
        out.renderi(Some(&l3), b, he1 as i32, wi as i32, (l3.height as f32 * he) as i32, c(a));
        out.renderi(Some(&l4), b + wi as i32, he1 as i32, wi as i32, (l3.height as f32 * he) as i32, c(a));
        out.blend_func(GL_SRC_ALPHA, GL_ONE);
        let names = ["media/ui/Title_lightning.png", "media/ui/Title_lightning2.png", "media/ui/Title_lightning3.png", "media/ui/Title_lightning4.png"];
        let pos = [(b, 0), (b + wi as i32, 0), (b, he1 as i32), (b + wi as i32, he1 as i32)];
        for (n, (x, y)) in names.iter().zip(pos) {
            if let Some(t) = tex(n) {
                out.renderi(Some(&t), x, y, wi as i32, he1 as i32, c(self.lightning_delta));
            }
        }
        out.blend_func(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
    }
}

impl GameState for MainScreenState {
    fn class_name(&self) -> &'static str {
        "zombie.gameStates.MainScreenState"
    }

    fn enter(&mut self, cx: &mut StateCx<'_>) {
        MainScreenState::enter(self, cx.lua, cx.screen_w, cx.screen_h);
    }

    /// `exit()`: TODO(port): the blocking 250 ms fade (`fadeAlpha`, which
    /// renders frames from inside `exit`), `ServerBrowser.Release`, and
    /// the music stop and volume restore; then the video closes.
    fn exit(&mut self, _cx: &mut StateCx<'_>) {
        self.exit_video();
    }

    fn update(&mut self, cx: &mut StateCx<'_>) -> StateAction {
        // TODO(port): `connectToServerState`, `restartDebounceClickTimer`,
        // `DebugFileWatcher`.
        MainScreenState::update(self, cx.lua, cx.multiplier);
        StateAction::Remain
    }

    fn render(&mut self, cx: &mut StateCx<'_>, out: &mut DrawList) {
        MainScreenState::render(self, cx.lua, out, cx.screen_w, cx.screen_h, cx.multiplier);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The hooks are the thread's own again, and only a menu that was not
    /// made says why.
    #[test]
    fn a_menu_that_cannot_be_made_says_why() {
        let dir = std::env::temp_dir().join(format!("pz-menu-failure-{}", std::process::id()));
        let client = dir.join("media/lua/client");
        std::fs::create_dir_all(&client).unwrap();
        std::fs::write(
            client.join("MainScreen.lua"),
            "broken = false\n\
             function LoadKeys()\n  return broken and Missing.KEYS_B42 or nil\nend\n\
             function LoadMainScreenPanel()\n  LoadKeys()\n  made = true\nend\n\
             Events.OnMainMenuEnter.Add(LoadMainScreenPanel)\n",
        )
        .unwrap();
        let fs = Rc::new(RefCell::new(pz_fs::GameFs::new(&dir)));
        let mut lua = LuaManager::init(fs).unwrap();
        lua.load_all_client();
        let heard: Rc<RefCell<usize>> = Rc::default();
        let count = heard.clone();
        lua.thread.log = Box::new(move |_| *count.borrow_mut() += 1);
        assert!(enter_menu(&mut lua).is_empty());
        assert_eq!(*heard.borrow(), 0);

        lua.thread.globals().set_str("broken", true);
        let failure = enter_menu(&mut lua);
        assert_eq!(failure.len(), 2, "{failure:?}");
        assert!(failure[0].ends_with("attempted index: KEYS_B42 of non-table: null"), "{failure:?}");
        assert!(failure[1].contains("LoadKeys(MainScreen.lua:3)"), "{failure:?}");
        let before = *heard.borrow();
        assert!(before > 0, "the log still hears it");
        (lua.thread.log)("after");
        assert_eq!(*heard.borrow(), before + 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The keys as build 42.23 reads them, and an options panel that calls
    /// things that are not there: the menu is made all the same, with the
    /// rest of the panel, and the log names what is missing.
    #[test]
    fn the_menu_is_made_without_what_is_missing() {
        let dir = std::env::temp_dir().join(format!("pz-menu-missing-{}", std::process::id()));
        let client = dir.join("game/media/lua/client");
        std::fs::create_dir_all(&client).unwrap();
        std::fs::create_dir_all(dir.join("user/Lua")).unwrap();
        std::fs::write(dir.join("user/Lua/keys.ini"), "VERSION=2\nForward=17\nLeft=30\n").unwrap();
        let jar = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip");
        std::fs::copy(jar, dir.join("game/projectzomboid.jar")).unwrap();
        std::fs::write(
            client.join("MainScreen.lua"),
            "Options = { keys = {}, made = \"\" }\n\
             function Options.loadKeys()\n\
               for _, line in iter(GameFile.KEYS:lines()) do\n\
                 local parts = string.split(line, \"=\")\n\
                 Options.keys[parts[1]] = tonumber(parts[2])\n\
               end\n\
             end\n\
             function Options:addPanel() local style = nil; self.width = style.width end\n\
             function Options:create()\n\
               self.loadKeys()\n\
               self:addPanel()\n\
               for _, v in walkTogether(self.keys) do self.made = self.made .. v end\n\
               self:paintAll(newBuildOnly(3))\n\
               self.made = self.made .. \"end\"\n\
             end\n\
             function LoadMainScreenPanel() Options:create(); made = true end\n\
             Events.OnMainMenuEnter.Add(LoadMainScreenPanel)\n",
        )
        .unwrap();
        let mut fs = pz_fs::GameFs::new(dir.join("game"));
        fs.set_cache_dir(dir.join("user"));
        let mut lua = LuaManager::init(Rc::new(RefCell::new(fs))).unwrap();
        lua.load_all_client();
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let heard = log.clone();
        lua.thread.log = Box::new(move |s| heard.borrow_mut().push(s.to_string()));
        assert!(enter_menu(&mut lua).is_empty(), "{:?}", log.borrow());
        report_missing(&mut lua);
        let globals = lua.thread.globals();
        assert!(matches!(globals.get_str("made"), pz_kahlua::Value::Bool(true)));
        let options = globals.get_str("Options").as_table().unwrap().clone();
        assert_eq!(options.get_str("made").as_str(), Some("end"));
        let keys = options.get_str("keys").as_table().unwrap().clone();
        assert_eq!(keys.get_str("Forward").as_num(), Some(17.0));
        assert_eq!(keys.get_str("Left").as_num(), Some(30.0));
        let log = log.borrow();
        for what in ["walkTogether, que no existe (MainScreen.lua:12)", "newBuildOnly, que no existe", "(?):paintAll, que no existe"] {
            assert!(log.iter().any(|l| l.contains(what)), "{what}: {log:?}");
        }
        assert!(log.iter().any(|l| l.contains("falta (funciones):") && l.contains("newBuildOnly") && l.contains("walkTogether")), "{log:?}");
        assert!(log.iter().any(|l| l.contains("falta (metodos):") && l.contains("paintAll")), "{log:?}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
