use super::*;
use crate::bind_character_sim::tests::{run, setup_with};
use pz_scripts::script_type::{ScriptLoadMode, ScriptType};
use pz_scripts::ScriptManager;

const ITEMS: &str = r#"
module Base {
    item Apple { DisplayName = Apple, ItemType = base:food, Icon = Apple, DaysFresh = 5, Weight = 0.2, Count = 1, }
    item Nails { DisplayName = Nails, ItemType = base:normal, Icon = Nails, Weight = 0.01, Count = 5, }
}
"#;

fn world() -> Thread {
    let sm = ScriptManager::new();
    sm.parse_script(ScriptLoadMode::Init, ITEMS).unwrap();
    sm.get_module("Base").unwrap().bucket(ScriptType::Item).load_scripts(&sm, ScriptLoadMode::Init);
    let (mut thread, _, _) = setup_with(sm);
    crate::bind_globals::register(&mut thread);
    register_commands(&mut thread);
    register_items(&mut thread);
    register_world(&mut thread);
    register_session(&mut thread);
    register_helpers(&mut thread);
    thread
}

#[test]
fn items_are_described_by_their_type_name() {
    let mut thread = world();
    run(
        &mut thread,
        r#"
        assert(getItemName("Base.Apple") == "Apple", tostring(getItemName("Base.Apple")))
        assert(getItemCount("Base.Nails") == 5 and getItemCount("Base.Nothing") == 0)
        assert(getItemTextureName("Base.Apple") == "Item_Apple")
        assert(getItemName("Base.Nothing") == nil)
        assert(isItemFresh("Base.Nails", 0) == false)
        "#,
    )
    .unwrap();
}

#[test]
fn a_command_arrives_later_with_its_own_copy_of_the_arguments() {
    let mut thread = world();
    reset_session_handles();
    run(
        &mut thread,
        r#"
        local args = { x = 5, inner = { "a" } }
        sendClientCommand(player, "trap", "place", args)
        args.x, args.inner[1] = 6, "b"
        sendServerCommand("trap", "placed", { ok = true })
        "#,
    )
    .unwrap();
    let sent = take_client_commands();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].module.as_str(), sent[0].command.as_str()), ("trap", "place"));
    let args = sent[0].args.as_table().unwrap();
    assert_eq!(args.get_str("x").as_num(), Some(5.0));
    assert_eq!(args.get_str("inner").as_table().unwrap().rawget(&Value::from(1)).as_str(), Some("a"));
    let back = take_server_commands();
    assert_eq!((back[0].module.as_str(), back[0].command.as_str()), ("trap", "placed"));
    assert!(take_client_commands().is_empty() && take_server_commands().is_empty());
}

#[test]
fn small_helpers_behave_like_the_java_ones() {
    let mut thread = world();
    run(
        &mut thread,
        r#"
        assert(toInt(3.9) == 3 and toInt(-3.9) == -3)
        assert(replaceWith("a1b22", "[0-9]+", "-") == "a-b-")
        local a, b = getRandomUUID(), getRandomUUID()
        assert(#a == 36 and a ~= b and string.sub(a, 15, 15) == "4")
        assert(isItemTransactionDone(3) and not isItemTransactionRejected(3))
        setJoypadIgnoreAim(0, true)
        "#,
    )
    .unwrap();
}
