use super::*;
use pz_kahlua::{stdlib, TableRef};

fn fake_game() -> Jar {
    Jar::open(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip")).unwrap()
}

fn run(t: &mut Thread, src: &str) {
    let src = format!("local function check(v, what) if not v then error('failed: ' .. tostring(what)) end end\n{src}");
    let f = stdlib::load_string(&src, Some("test"), t.globals().clone()).unwrap();
    t.call(&f, &[]).unwrap();
}

/// A folder of its own for each test, gone at the end.
struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn thread(tag: &str) -> (Thread, Folder, Rc<RefCell<GameFs>>) {
    let mut t = Thread::new(TableRef::new());
    stdlib::install(&mut t, None).unwrap();
    crate::bind_java_util::register(&mut t);
    let dir = std::env::temp_dir().join(format!("pz-game-file-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("user")).unwrap();
    let mut fs = GameFs::new(dir.join("game"));
    fs.set_cache_dir(dir.join("user"));
    let fs = Rc::new(RefCell::new(fs));
    let events = crate::events::EventManager::register(&t.globals().clone(), "Events", &[]);
    crate::bind_misc::register(&mut t, fs.clone(), events);
    (t, Folder(dir), fs)
}

#[test]
fn the_files_are_the_installed_games() {
    let files = read(&fake_game());
    let of = |c: &str| files.iter().find(|f| f.constant == c).unwrap().file.clone();
    assert_eq!(files.len(), 4);
    assert_eq!(of("KEYS"), "keys.ini");
    assert_eq!(of("NOTES"), "folder/notes.txt");
    // Without a readable name, the one it always had.
    assert_eq!(of("SAVED_BUILDS"), "saved_builds.txt");
    // Never outside the folder.
    assert_eq!(of("ESCAPES"), "escapes.ini");
}

#[test]
fn what_lua_writes_in_a_game_file_is_read_back() {
    let (mut t, dir, fs) = thread("files");
    register(&mut t, fs, &read(&fake_game()));
    run(&mut t, r#"
        check(not GameFile.NOTES:exists(), "not there yet")
        check(GameFile.NOTES:lines():size() == 0, "no lines")
        local w = GameFile.NOTES:writer()
        w:write("one\r\n")
        w:write("two")
        w:close()
        check(GameFile.NOTES:exists(), "there")
        local lines = GameFile.NOTES:lines()
        check(lines:size() == 2 and lines:get(0) == "one" and lines:get(1) == "two", "lines")
        check(GameFile.KEYS:name() == "KEYS" and GameFile.valueOf("KEYS") == GameFile.KEYS, "an enum")
    "#);
    assert_eq!(std::fs::read_to_string(dir.0.join("user/Lua/folder/notes.txt")).unwrap(), "one\r\ntwo");
}

#[test]
fn a_mod_keeps_its_files_in_its_own_folder() {
    let (mut t, dir, fs) = thread("mods");
    register(&mut t, fs, &[]);
    std::fs::create_dir_all(dir.0.join("user/mods")).unwrap();
    std::fs::write(dir.0.join("user/mods/readme.txt"), "hello\n").unwrap();
    run(&mut t, r#"
        check(getModFileReader(nil, "readme.txt"):readLine() == "hello", "a file of the mods folder")
        check(getModFileReader(nil, "../options.ini") == nil and getModFileReader("Nobody", "a.txt") == nil, "no file")
        check(getModStorage() == nil and getCallingModId() == nil, "no mod is running")
        check(getModStorage("bad name") == nil and getModStorage("..") == nil and getModStorage("a--b") == nil, "names")
        local s = getModStorage("My_Mod-2.0")
        check(not s:exists("data.txt") and s:reader("data.txt") == nil and s:list(""):size() == 0, "empty")
        local w = s:writer("data.txt"); w:write("first\n"); w:close()
        w = s:appender("data.txt"); w:write("second\n"); w:close()
        local r = s:reader("data.txt")
        check(r:readLine() == "first" and r:readLine() == "second" and r:readLine() == nil, "read")
        check(s:list(""):size() == 1 and s:list(""):get(0) == "data.txt", "list")
        check(s:writer("../other.txt") == nil and not s:exists("../../options.ini"), "stays inside")
        check(s:delete("data.txt") and not s:exists("data.txt"), "delete")
    "#);
    assert!(dir.0.join("user/Lua/ModStorage/My_Mod-2.0").is_dir());
}

#[test]
fn keys_and_cheats_of_a_newer_build_are_there() {
    let (mut t, _dir, _fs) = thread("keys");
    let jar = fake_game();
    let _core = crate::bind_core::register(&mut t, None, Rc::new(RefCell::new(pz_core::core::Core::new())));
    crate::bind_core::keybind_ids::register(&mut t, &jar);
    crate::expose::expose_enum(&mut t, "zombie.characters.Capability", &["FLY", "SHINE"]);
    crate::bind_cheat_type::register_from_jar(&mut t, Some(&jar));
    run(&mut t, r#"
        check(KeybindId.AIM:getId() == "Aim", "a known key")
        check(KeybindId.WAVE_HAND:getId() == "WaveHand", "a new key")
        check(KeybindId.STRANGE_ONE:getId() == "Strange One", "a new key whose id cannot be read")
        check(getCheatTypes():size() == 2 and CheatType.FLYING:getTooltip() == "Fly", "cheats")
        check(CheatType.FLYING:getRequiredSelfCapability() == Capability.FLY and CheatType.FLYING:isSetOnGrant(), "who may")
        check(not CheatType.SHINING:isSetOnGrant(), "not on grant")
    "#);
}
