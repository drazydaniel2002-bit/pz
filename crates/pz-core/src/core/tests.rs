use super::*;
use std::path::PathBuf;

fn mode_statics() -> NativeGameModeStaticsRef {
    let declarations = [("SANDBOX", "Sandbox"), ("TUTORIAL", "Tutorial")].map(|(field, id)| pz_classfile::StaticInit {
        class: "zombie/core/GameMode".into(), field: field.into(), value: pz_classfile::Value::Call {
            class: "zombie/core/GameMode".into(), name: "registerBase".into(), descriptor: String::new(),
            args: vec![pz_classfile::Value::Str(id.into())],
        },
    });
    Rc::new(pz_scripts::native_game_modes::NativeGameModeStatics::from_class_initializers(&declarations).unwrap())
}

/// Check Java's native line separators before comparing option contents.
fn option_contents(text: &str) -> String {
    let contents = text.replace("\r\n", "\n");
    let expected = if cfg!(windows) { contents.replace('\n', "\r\n") } else { contents.clone() };
    assert_eq!(text, expected, "options must use the platform's native line endings");
    contents
}

/// A fresh, empty directory under the system temp dir.
fn temp_dir(tag: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let d = std::env::temp_dir().join(format!(
        "pz-engine-core-{tag}-{}-{nanos}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Hand-written sample in the format the game writes (sorted
/// case-insensitively, `version=` first, no trailing newline).
const SAMPLE: &str = "version=8
3DGroundItem=false
ambientVolume=3
autozoom=true,false,false,false
badHighlightColor=1.0,0.0,0.0
bPerfReflections=false
chatFadeTime=2.5
codeFontSize=Large
controller=030000004c050000e60c000000010000
controllerButtonStyle=2
fontSize=3
frameRate=144
fullScreen=true
gamepadBindingPreset=Original
height=1080
language=EN
lightFPS=30
minChatOpaque=0.699999988079071
mpTextColor=0.6980392336845398,0.6549019813537598,0.6627451181411743
objHighlightColor=0.25,0.5,0.75
perfSkybox=2
screenFilter=linear
singleContextMenu=false,true,false,false
textureCompression=true
uncappedFPS=false
unknownOption=whatever
voiceRecordDeviceName=Some Mic
width=1920
zoomLevels1x=50;75;125;150;175;200
zoomLevels2x=250;225;200;175;150;125;75;50;25";

fn core_in(dir: &Path) -> Core {
    let mut c = Core::new();
    c.set_cache_dir(dir);
    c.system_language = "EN".into();
    c
}

#[test]
fn defaults() {
    let mut c = Core::new();
    c.install_game_mode_statics(mode_statics()).unwrap();
    assert_eq!(c.get_screen_width(), 1280);
    assert_eq!(c.get_screen_height(), 720);
    assert_eq!(c.game_mode_name(), Some("Sandbox"));
    assert!(!c.get_debug());
    assert_eq!(c.get_tile_scale(), 2);
    assert_eq!(c.get_version(), "42.21.0 4a0e9546ec");
    assert_eq!(c.get_version_number(), "42.21");
    assert_eq!(c.get_git_sha(), "4a0e9546ec");
    c.set_installed_version(GameVersion::new(42, 23, ""), 1);
    assert_eq!(c.get_game_and_build_version(), "42.23.1");
    assert_eq!(c.get_version_number(), "42.23");
    assert_eq!(c.get_option_count(), 136);
    assert_eq!(c.fake_options().len(), 21);
    assert_eq!(c.get_option_font_size(), 6);
    assert_eq!(c.get_option_moodle_size(), 7);
    assert_eq!(c.get_option_ambient_volume(), 5);
    assert_eq!(c.get_option_context_menu_font(), "Medium");
    assert_eq!(c.get_option_tooltip_font(), "Small");
    assert_eq!(c.get_option_chat_font_size(), "medium");
    assert_eq!(c.get_option_gamepad_binding_preset(), "Original");
    assert_eq!(c.get_option_controller_button_style_string(), "XBOX");
    assert_eq!(c.get_option_min_chat_opaque(), 1.0);
    assert_eq!(c.get_option_chat_fade_time(), 0.0);
    assert_eq!(c.get_option_precipitation_speed_multiplier(), 1.0);
    assert!(c.get_option_zoom());
    assert!(c.is_zoom_enabled());
    assert!(c.is_toggle_to_sprint());
    assert!(!c.is_toggle_to_run());
    assert!(c.is_option3_d_ground_item());
    assert_eq!(c.get_iso_cursor_visibility(), 5);
    assert_eq!(c.get_iso_cursor_alpha(), 0.5);
    assert_eq!(c.get_terms_of_service_version(), -1);
    assert!(c.option("zoomLevels1x").is_none());
    assert!(!c.is_option_show_connection_info());
    assert!(!c.is_option_show_server_info());
    assert_eq!(
        c.get_default_zoom_levels(),
        vec![250, 225, 200, 175, 150, 125, 100, 75, 50, 25]
    );
    assert_eq!(
        c.get_object_highlited_color(),
        ColorInfo::new(0.98, 0.56, 0.11, 1.0)
    );
    assert_eq!(
        c.get_world_item_highlight_color(),
        ColorInfo::new(0.5, 1.0, 1.0, 1.0)
    );
    assert_eq!(c.get_option_single_context_menu(3), Some(false));
    assert_eq!(c.get_option_single_context_menu(4), None);
    assert_eq!(c.get_auto_zoom(0), Some(false));
    assert_eq!(c.get_max_texture_size(), 256);
    assert_eq!(c.get_max_vehicle_texture_size(), 512);
    assert_eq!(c.get_option_reload_difficulty(), 2);
    assert_eq!(c.get_option_font_size_real(), 1);
    assert_eq!(c.get_key("Forward"), 0);
    assert!(!c.is_key("Forward", 0));
    assert!(c.is_default_options());
    assert_eq!(
        c.option("worldItemHighlightColor")
            .unwrap()
            .get_value_as_string(),
        "0.5,1.0,1.0"
    );
    assert_eq!(
        c.option("autozoom").unwrap().get_value_as_string(),
        "false,false,false,false"
    );
}

#[test]
fn no_options_path_writes_nothing() {
    let mut c = Core::new();
    assert!(!c.load_options().unwrap());
    c.save_options().unwrap();
    assert_eq!(c.get_option_zoom_levels2x(), "50;75;125;150;175;200");
}

#[test]
fn first_run_creates_options_ini() {
    let dir = temp_dir("first");
    let mut c = core_in(&dir);
    c.install_game_mode_statics(mode_statics()).unwrap();
    assert!(!c.load_options().unwrap());
    let text = option_contents(&std::fs::read_to_string(dir.join("options.ini")).unwrap());
    assert!(text.starts_with("version=8\n3DGroundItem=true\n"), "{text}");
    assert!(!text.contains("zoomLevels1x="));
    assert!(text.contains("\nshowConnectionInfo=false\n"));
    assert!(text.contains("\nshowServerInfo=false\n"));
    assert!(text.contains("\nlanguage=EN\n"));
    assert!(text.contains("\nwidth=1280\n"));
    assert!(text.ends_with("zoomLevels2x=50;75;125;150;175;200"));
    assert_eq!(
        text.contains("macosIgnoreMouseWheelAcceleration"),
        cfg!(target_os = "macos")
    );
    // No multi-line `controller=` entry without active controllers.
    assert!(!text.contains("controller="));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn round_trip_sample() {
    let dir = temp_dir("roundtrip");
    std::fs::write(dir.join("options.ini"), SAMPLE).unwrap();
    let mut c = core_in(&dir);
    c.install_game_mode_statics(mode_statics()).unwrap();
    assert!(c.load_options().unwrap());
    assert!(!c.is_default_options());
    assert_eq!(c.version, 8);
    assert_eq!((c.get_screen_width(), c.get_screen_height()), (1920, 1080));
    assert!(!c.is_option3_d_ground_item());
    assert_eq!(c.get_option_ambient_volume(), 3);
    assert_eq!(c.get_auto_zoom(0), Some(true));
    assert!(c.offscreen_buffer.auto_zoom[0]);
    assert!(!c.get_perf_reflections());
    assert!(!c.get_perf_reflections_on_load());
    assert_eq!(c.get_perf_skybox_on_load(), 2);
    assert_eq!(c.get_option_chat_fade_time(), 2.5);
    assert_eq!(c.get_option_min_chat_opaque(), 0.7);
    assert_eq!(c.get_option_code_font_size(), "Large");
    assert_eq!(c.current_code_font, "CodeLarge");
    assert_eq!(
        c.active_controller_guids,
        vec!["030000004c050000e60c000000010000".to_string()]
    );
    assert_eq!(c.get_option_controller_button_style(), 2);
    assert_eq!(c.get_option_controller_button_style_string(), "PS4");
    assert_eq!(c.get_option_font_size(), 3);
    assert_eq!(c.performance.lock_fps, 144);
    assert_eq!(c.performance.lighting_fps, 30);
    assert!(c.is_full_screen());
    assert_eq!(c.get_option_screen_filter(), "linear");
    assert_eq!(c.get_option_single_context_menu(1), Some(true));
    assert!(c.get_option_texture_compression() || !c.allow_option_texture_compression());
    assert_eq!(c.get_option_voice_record_device_name(), "Some Mic");
    assert_eq!(
        c.get_object_highlited_color(),
        ColorInfo::new(0.25, 0.5, 0.75, 1.0)
    );
    assert_eq!(
        c.get_option_zoom_levels2x(),
        "250;225;200;175;150;125;75;50;25"
    );
    // controllerButtonStyle changed on load: its on-change event fired.
    let events = c.take_events();
    assert!(events.contains(&CoreEvent {
        name: "OptionControllerButtonStyleChanged",
        args: vec![EventArg::Str("PS4".into())]
    }));

    // loadOptions saved; the result reloads to the same state and re-saves
    // identically.
    let first = std::fs::read_to_string(dir.join("options.ini")).unwrap();
    let contents = option_contents(&first);
    assert!(contents.starts_with("version=8\n3DGroundItem=false\n"));
    assert!(!contents.contains("unknownOption"));
    assert!(contents.contains("\nminChatOpaque=0.699999988079071\n"));
    assert!(contents.contains("\nchatFadeTime=2.5\n"));
    assert!(
        contents.contains("\nmpTextColor=0.6980392336845398,0.6549019813537598,0.6627451181411743\n")
    );
    assert!(contents.contains("\ncontroller=030000004c050000e60c000000010000\n"));
    for retired in ["doneNewSaveFolder", "texture2x", "zoomLevels1x"] {
        assert!(!contents.contains(&format!("\n{retired}=")));
    }
    let mut c2 = core_in(&dir);
    c2.install_game_mode_statics(mode_statics()).unwrap();
    assert!(c2.load_options().unwrap());
    let second = std::fs::read_to_string(dir.join("options.ini")).unwrap();
    assert_eq!(first, second);
    for o in c.options().iter().chain(c.fake_options()) {
        assert_eq!(
            o.get_value_as_string(),
            c2.option(o.name()).unwrap().get_value_as_string(),
            "option {}",
            o.name()
        );
    }

    // Setters are saved.
    c2.set_option_ambient_volume(9);
    c2.set_option_min_chat_opaque(0.25);
    c2.set_option_language_name(Some("FR"));
    c2.set_screen_size(1600, 900);
    c2.save_options().unwrap();
    let mut c3 = core_in(&dir);
    c3.install_game_mode_statics(mode_statics()).unwrap();
    c3.load_options().unwrap();
    assert_eq!(c3.get_option_ambient_volume(), 9);
    assert_eq!(c3.get_option_min_chat_opaque(), 0.25);
    assert_eq!(c3.get_option_language_name(), "FR");
    assert_eq!((c3.get_screen_width(), c3.get_screen_height()), (1600, 900));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn version_migration() {
    let dir = temp_dir("migrate");
    std::fs::write(
        dir.join("options.ini"),
        "version=7\r\ntextureCompression=true\r\ndoWindSpriteEffects=true\r\nzoom=false\r\n",
    )
    .unwrap();
    let mut c = core_in(&dir);
    c.load_options().unwrap();
    assert_eq!(c.version, 7);
    assert!(!c.option("textureCompression").unwrap().get_bool());
    assert!(!c.get_option_do_wind_sprite_effects());
    assert!(!c.get_option_zoom());
    let text = option_contents(&std::fs::read_to_string(dir.join("options.ini")).unwrap());
    assert!(text.starts_with("version=8\n"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn uncapped_fps_is_reset_on_load() {
    let dir = temp_dir("uncapped");
    std::fs::write(
        dir.join("options.ini"),
        "version=8\nuncappedFPS=true\nframeRate=244\n",
    )
    .unwrap();
    let mut c = core_in(&dir);
    c.load_options().unwrap();
    assert!(!c.performance.uncapped_fps);
    assert_eq!(c.performance.lock_fps, 60);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Load and re-save a copy of the real game's `options.ini` (if present on
/// this machine) in a temp dir: the game's own output must round-trip
/// byte for byte. The original file is only read.
#[test]
fn real_options_ini_round_trips() {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let real = Path::new(&home).join("Zomboid").join("options.ini");
    let Ok(original) = std::fs::read_to_string(&real) else {
        return;
    };
    let dir = temp_dir("real");
    std::fs::write(dir.join("options.ini"), &original).unwrap();
    let mut c = core_in(&dir);
    // This optional fixture may have been written by either supported game.
    if original.lines().any(|line| line.starts_with("showConnectionInfo=")) {
        c.install_game_mode_statics(mode_statics()).unwrap();
    }
    if let Some(lang) = original.lines().find_map(|l| l.strip_prefix("language=")) {
        c.system_language = lang.to_string();
    }
    c.load_options().unwrap();
    let saved = std::fs::read_to_string(dir.join("options.ini")).unwrap();
    if cfg!(target_os = "macos") {
        // Native loadOptions caps an uncapped configuration at 60 FPS before saving.
        let uncapped = original.lines().any(|line| line == "uncappedFPS=true");
        let mut expected = String::new();
        for line in original.split_inclusive('\n') {
            let key_value = line.trim_end_matches(['\r', '\n']);
            let normalized = if uncapped && key_value.starts_with("frameRate=") {
                "frameRate=60"
            } else if uncapped && key_value == "uncappedFPS=true" {
                "uncappedFPS=false"
            } else {
                key_value
            };
            expected.push_str(normalized);
            expected.push_str(&line[key_value.len()..]);
        }
        assert_eq!(saved, expected);
        c.load_options().unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("options.ini")).unwrap(), saved);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn current_options_persist_information_flags_and_retire_removed_keys() {
    let dir = temp_dir("current-schema");
    std::fs::write(
        dir.join("options.ini"),
        "version=8\nshowConnectionInfo=true\nshowServerInfo=true\ntexture2x=false\nzoomLevels1x=50\ndoneNewSaveFolder=false",
    ).unwrap();
    let old_save = dir.join("Sandbox").join("fixture-world");
    std::fs::create_dir_all(&old_save).unwrap();
    let mut core = core_in(&dir);
    core.install_game_mode_statics(mode_statics()).unwrap();
    core.load_options().unwrap();
    assert!(core.is_option_show_connection_info());
    assert!(core.is_option_show_server_info());
    assert!(old_save.exists(), "current loadOptions does not migrate legacy save folders");
    let text = option_contents(&std::fs::read_to_string(dir.join("options.ini")).unwrap());
    assert!(text.contains("\nshowConnectionInfo=true\n"));
    assert!(text.contains("\nshowServerInfo=true\n"));
    for retired in ["texture2x", "zoomLevels1x", "doneNewSaveFolder"] {
        assert!(core.option(retired).is_none());
        assert!(!text.contains(&format!("\n{retired}=")));
    }
    core.set_option_show_connection_info(false);
    core.set_option_show_server_info(false);
    core.save_options().unwrap();
    let mut reloaded = core_in(&dir);
    reloaded.install_game_mode_statics(mode_statics()).unwrap();
    reloaded.load_options().unwrap();
    assert!(!reloaded.is_option_show_connection_info());
    assert!(!reloaded.is_option_show_server_info());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn key_bindings() {
    let mut c = Core::new();
    c.add_key_binding("Forward", 17, 200, false, false, false);
    c.add_key_binding("Shout", 44, 0, false, false, false);
    c.add_key_binding("Crouch", 44, 0, false, true, false);
    assert_eq!(c.get_key("Forward"), 17);
    assert_eq!(c.get_alt_key("Forward"), 200);
    assert!(c.is_key("Forward", 17));
    assert!(c.is_key("Forward", 200));
    assert!(!c.is_key("Forward", 18));
    assert!(c.is_key("Shout", 44));
    // Crouch needs ctrl.
    assert!(!c.is_key("Crouch", 44));
    c.keys_down_raw.insert(29);
    assert!(c.is_key("Crouch", 44));
    // Shout's modifiers don't match while Crouch's do.
    assert!(!c.is_key("Shout", 44));
    c.keys_down_raw.clear();
    // Rebinding moves the key.
    c.add_key_binding("Forward", 18, 0, false, false, false);
    assert_eq!(c.get_key_binding_by_key(17), KeyBinding::empty());
    assert_eq!(c.get_key_binding_by_key(18).name, "Forward");
    assert_eq!(c.get_key_binding_by_key(44).name, "Shout");
    c.reinit_key_maps();
    assert_eq!(c.get_key("Forward"), 0);
    assert_eq!(
        KeyBinding::empty().to_string(),
        "KeyBinding[name=empty, keyValue=0, altKey=0, shift=false, ctrl=false, alt=false]"
    );
}

#[test]
fn zoom_and_screen() {
    let mut c = Core::new();
    c.set_option_zoom_levels2x(Some("50;75;125;300;abc;75"));
    assert_eq!(c.get_option_zoom_levels2x(), "");
    c.set_option_zoom_levels2x(Some("50;75;125"));
    c.init_fbos();
    assert!(c.offscreen_buffer.created);
    assert_eq!(
        c.offscreen_buffer.zoom_levels.as_deref(),
        Some(&[1.25f32, 1.0, 0.75, 0.5][..])
    );
    assert_eq!(c.get_max_zoom(), 1.25);
    assert_eq!(c.get_min_zoom(), 0.5);
    assert_eq!(c.get_next_zoom(0, 1), 1.25);
    assert_eq!(c.get_next_zoom(0, -1), 0.75);
    c.do_zoom_scroll(0, -1);
    assert_eq!(c.offscreen_buffer.target_zoom[0], 0.75);
    assert_eq!(c.get_zoom(0), 1.0);
    c.set_screen_size(1920, 1080);
    assert_eq!(
        c.take_events(),
        vec![CoreEvent {
            name: "OnResolutionChange",
            args: vec![
                EventArg::Num(1280.0),
                EventArg::Num(720.0),
                EventArg::Num(1920.0),
                EventArg::Num(1080.0)
            ]
        }]
    );
    c.set_screen_size(1920, 1080);
    assert!(c.take_events().is_empty());
    assert_eq!(c.get_option_font_size_real(), 2);
    c.set_screen_size(1920, 1600);
    assert_eq!(c.get_option_font_size_real(), 4);
    assert_eq!(c.get_x_angle(100, 0.0), 0);
    assert_eq!(c.get_y_angle(100, 90.0), 0);
}

#[test]
fn setters_validate_like_java() {
    let mut c = Core::new();
    c.install_game_mode_statics(mode_statics()).unwrap();
    c.set_option_ambient_volume(11);
    assert_eq!(c.get_option_ambient_volume(), 5);
    c.set_option_context_menu_font(Some("Huge"));
    assert_eq!(c.get_option_context_menu_font(), "Medium");
    c.set_option_min_chat_opaque(0.7);
    assert_eq!(
        c.option("minChatOpaque").unwrap().get_value_as_string(),
        "0.699999988079071"
    );
    c.set_option_gamepad_binding_preset(Some("Custom"));
    assert_eq!(
        c.take_events(),
        vec![CoreEvent {
            name: "OptionGamepadBindingPresetChanged",
            args: vec![EventArg::Str("Custom".into())]
        }]
    );
    c.set_option_gamepad_binding_preset(Some("Custom"));
    assert!(c.take_events().is_empty());
    c.set_mp_text_color(ColorInfo::new(0.5, 0.25, 1.0, 1.0));
    assert_eq!(c.get_mp_text_color(), ColorInfo::new(0.5, 0.25, 1.0, 1.0));
    assert_eq!(
        c.option("mpTextColor").unwrap().get_value_as_string(),
        "0.5,0.25,1.0"
    );
    c.set_game_mode("Tutorial").unwrap();
    assert!(!c.add_zombie_on_cell_load);
    c.set_console_dot_txt_size_kb(1);
    assert_eq!(c.get_console_dot_txt_size_kb(), 512);
    c.init_poisonous_berry();
    assert!(c.get_poisonous_berry().unwrap().starts_with("Base.Berry"));
    c.set_framerate(5);
    assert_eq!(c.performance.lock_fps, 144);
    assert!(c.take_full_screenshot(Some("../x.png")).is_err());
}

#[test]
fn game_mode_field_preserves_identity_null_and_constructor_authority() {
    let statics = mode_statics();
    let mut core = Core::new();
    assert!(core.uses_named_game_mode());
    assert!(!core.is_tutorial().unwrap());
    core.install_game_mode_statics(statics.clone()).unwrap();
    assert!(Rc::ptr_eq(&core.get_game_mode_ref().unwrap(), statics.constant("SANDBOX").unwrap()));
    core.set_game_mode("base:TUTORIAL").unwrap();
    assert!(core.is_tutorial().unwrap());
    assert!(core.skips_world_save_for_mode());
    assert!(!core.add_zombie_on_cell_load);
    let tutorial = statics.constant("TUTORIAL").unwrap();
    let same_name = Rc::new(RegistryKey { location: tutorial.location.clone(), name: tutorial.name.clone(), item_key: None });
    core.set_game_mode_ref(Some(same_name.clone())).unwrap();
    assert!(Rc::ptr_eq(&core.get_game_mode_ref().unwrap(), &same_name));
    assert!(!core.is_tutorial().unwrap());
    assert!(!core.skips_world_save_for_mode());
    assert!(core.add_zombie_on_cell_load);
    core.set_game_mode_ref(None).unwrap();
    assert!(core.get_game_mode_ref().is_none());
    assert!(!core.is_tutorial().unwrap());
    core.install_game_mode_statics(statics).unwrap();
    assert!(core.get_game_mode_ref().is_none());
    assert!(core.install_game_mode_statics(mode_statics()).is_err());
    core.set_game_mode("fixture:unknown").unwrap();
    assert!(core.get_game_mode_ref().is_none());
    let sandbox = core.game_mode_sandbox_ref().unwrap();
    core.set_game_mode_ref(Some(sandbox)).unwrap();
    assert!(core.set_game_mode("").is_err());
    assert_eq!(core.game_mode_name(), Some("Sandbox"));
}

#[test]
fn build_42_21_options_keep_zoom_settings_and_migrate_old_save_directories() {
    let dir = temp_dir("legacy-options");
    std::fs::write(dir.join("options.ini"), "version=8\ntexture2x=false\nzoomLevels1x=50;100\ndoneNewSaveFolder=false\n").unwrap();
    let save = dir.join("Sandbox/fixture-world");
    std::fs::create_dir_all(&save).unwrap();
    std::fs::write(save.join("map_ver.bin"), b"world").unwrap();
    let mut core = core_in(&dir);
    core.load_options().unwrap();
    assert!(core.is_done_new_save_folder());
    assert_eq!(core.get_option_zoom_levels1x(), "50;100");
    assert_eq!(core.opt("texture2x").get_bool(), false);
    assert!(core.option("showConnectionInfo").is_none());
    assert_eq!(std::fs::read(dir.join("Saves/Sandbox/fixture-world/map_ver.bin")).unwrap(), b"world");
    assert!(!save.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn render_context_receives_vsync_changes_without_consuming_other_core_requests() {
    let mut core = Core::new();
    core.pending_requests.push(CoreRequest::Exit);
    core.set_option_vsync(false);
    core.pending_requests.push(CoreRequest::FullScreenshot(None));
    core.set_option_vsync(true);
    core.set_option_vsync(true);
    assert!(core.get_option_v_sync());
    assert_eq!(core.take_vsync_requests(), [false, true, true]);
    assert!(core.take_vsync_requests().is_empty());
    assert_eq!(core.take_requests(), [CoreRequest::Exit, CoreRequest::FullScreenshot(None)]);
}

#[test]
fn frame_capture_only_drains_screenshots_in_call_order() {
    let mut core = Core::new();
    core.set_option_vsync(false);
    core.take_full_screenshot(Some("winter.png")).unwrap();
    core.pending_requests.push(CoreRequest::Exit);
    core.take_screenshot_at(-1, 2, 3, 4, 1028);
    assert!(core.screenshot_requested());
    assert_eq!(core.take_screenshot_requests(), [
        CoreRequest::FullScreenshot(Some("winter.png".into())),
        CoreRequest::Screenshot { x: -1, y: 2, width: 3, height: 4, read_buffer: 1028 },
    ]);
    assert!(!core.screenshot_requested());
    assert_eq!(core.take_requests(), [CoreRequest::VSync(false), CoreRequest::Exit]);
}

/// The wheel asks for the next level, and the camera goes there without a
/// leap and without passing it.
#[test]
fn the_camera_reaches_the_zoom_it_was_told() {
    let levels = vec![2.5, 1.0, 0.5];
    let mut b = OffscreenBuffer { zoom_levels: Some(levels), ..Default::default() };
    b.do_zoom_scroll(0, 1);
    assert_eq!((b.zoom[0], b.target_zoom[0]), (1.0, 2.5));
    let mut last = 1.0;
    let mut frames = 0;
    while b.zoom[0] != 2.5 {
        b.update_zoom(0, 1.0 / 60.0);
        assert!(b.zoom[0] > last && b.zoom[0] <= 2.5, "{last} {}", b.zoom[0]);
        assert!(b.zoom[0] - last < 0.2, "a leap from {last} to {}", b.zoom[0]);
        last = b.zoom[0];
        frames += 1;
        assert!(frames < 120, "two seconds are too many");
    }
    b.do_zoom_scroll(0, -1);
    b.update_zoom(0, 1.0 / 60.0);
    assert!(b.zoom[0] < 2.5);
    // The other players' stay.
    assert_eq!(b.zoom[1], 1.0);
    b.zoom_enabled = false;
    b.update_zoom(0, 1.0 / 60.0);
    assert_eq!(b.zoom[0], 1.0);
}
