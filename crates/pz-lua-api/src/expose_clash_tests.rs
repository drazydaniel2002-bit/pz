//! Every binding registered together, as the game has them: one module
//! must not take over the methods of another one's objects.
use crate::lua_manager::LuaManager;
use pz_fs::GameFs;
use pz_erosion::season::ErosionSeason;
use pz_kahlua::{stdlib, Value};
use std::cell::RefCell;
use std::rc::Rc;

fn all_bindings() -> LuaManager {
    let dir = std::env::temp_dir().join(format!("pz-expose-clash-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    LuaManager::init(Rc::new(RefCell::new(GameFs::new(&dir)))).unwrap()
}

fn run(lua: &mut LuaManager, code: &str) -> Vec<Value> {
    let env = lua.thread.globals().clone();
    let f = stdlib::load_string(code, Some("clash_test"), env).unwrap();
    lua.thread.pcall(&f, &[]).unwrap_or_else(|e| panic!("{e:?}"))
}

#[test]
fn game_options_keep_their_name_type_and_default() {
    let mut lua = all_bindings();
    let r = run(
        &mut lua,
        r#"
        local o = getCore():getOptionByIndex(0)
        local before = o:getValueAsString()
        o:parse("1")
        o:resetToDefault()
        local m = WorldMapSettings.getInstance():getOptionByName("WorldMap.Isometric")
        return o:getName(), o:getType(), o:getValueAsString() == before, m:getName(), m:getType()
        "#,
    );
    let text: Vec<_> = [0, 1, 3, 4].iter().map(|&i| r[i].as_str().unwrap_or("").to_string()).collect();
    assert_eq!(text, ["reticleMode", "integer", "WorldMap.Isometric", "boolean"]);
    assert!(matches!(r[2], Value::Bool(true)));
}

#[test]
fn the_erosion_season_answers_beside_the_climate_one() {
    let mut lua = all_bindings();
    let perm: std::sync::Arc<[i32]> = (0..256).map(|i| (i * 37 + 11) % 256).collect::<Vec<i32>>().into();
    let names = (0..6).map(|i| format!("n{i}")).collect();
    let season = crate::bind_erosion::SeasonRef::Own(Rc::new(RefCell::new(ErosionSeason::new(perm, names, None))));
    lua.thread.globals().set_str("S", Value::Object(Rc::new(crate::bind_erosion::LuaErosionSeason(season))));
    let r = run(
        &mut lua,
        "S:init(50, 20, -10, 7, 0, 12.5, 1, 2, 3)
         S:setDay(15, 0, 1994)
         return S:getLat(), S:isSeason(S:getSeason())",
    );
    assert_eq!(r[0].as_num(), Some(50.0));
    assert!(matches!(r[1], Value::Bool(true)));
}

/// Writes everything Lua can reach to the file named by `PZ_API_DUMP`:
/// `global NAME`, `class FQN SUPER`, `method FQN NAME`, `static FQN NAME`.
/// Compared by hand with a public listing of the game's API to find what
/// is still missing.
#[test]
#[ignore = "a listing, not a check"]
fn list_the_exposed_api() {
    let Ok(path) = std::env::var("PZ_API_DUMP") else { return };
    let lua = all_bindings();
    let mut out = String::new();
    let keys = |t: &pz_kahlua::TableRef| {
        let mut names: Vec<(String, Value)> =
            t.keys().iter().filter_map(|k| Some((k.as_str()?.to_string(), t.get_own(k)))).collect();
        names.sort_by(|a, b| a.0.cmp(&b.0));
        names
    };
    let is_function = |v: &Value| matches!(v, Value::Native(_) | Value::Closure(_));
    for (name, v) in keys(lua.thread.globals()) {
        if is_function(&v) {
            out += &format!("global {name}\n");
        }
    }
    for (fqn, meta) in keys(&lua.thread.class_metatables) {
        let Value::Table(meta) = meta else { continue };
        let Value::Table(methods) = meta.get_str("__index") else { continue };
        let superclass = methods
            .metatable()
            .and_then(|s| keys(&lua.thread.class_metatables).into_iter().find(|(_, m)| matches!(m, Value::Table(m) if m.ptr_eq(&s))))
            .map_or(String::from("-"), |(n, _)| n);
        out += &format!("class {fqn} {superclass}\n");
        for (name, v) in keys(&methods) {
            if is_function(&v) {
                out += &format!("method {fqn} {name}\n");
            }
        }
        let mut statics = lua.thread.globals().clone();
        for part in fqn.replace('$', ".").split('.') {
            match statics.get_own(&Value::str(part)) {
                Value::Table(t) => statics = t,
                _ => break,
            }
        }
        for (name, v) in keys(&statics) {
            if !matches!(v, Value::Table(_)) {
                out += &format!("static {fqn} {name}\n");
            }
        }
    }
    std::fs::write(path, out).unwrap();
}
