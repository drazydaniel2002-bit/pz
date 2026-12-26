use crate::bind_character_sim::tests::{run, setup_with};
use pz_scripts::ScriptManager;

#[test]
fn a_character_knows_what_it_read_and_learned() {
    let (mut thread, player, _) = setup_with(ScriptManager::new());
    run(
        &mut thread,
        r#"
        assert(player:learnRecipe("Make Jam") and not player:learnRecipe("Make Jam"))
        assert(player:getKnownRecipes():size() == 1 and player:getKnownRecipes():contains("Make Jam"))
        player:getKnownRecipes():add("Make Soap")
        assert(player:getKnownRecipes():size() == 2)
        player:setAlreadyReadPages("Base.BookCarpentry1", 40)
        assert(player:getAlreadyReadPages("Base.BookCarpentry1") == 40)
        assert(player:getAlreadyReadPages("Base.BookCarpentry2") == 0)
        assert(not player:isKnownMediaLine("RM_1"))
        player:addKnownMediaLine("RM_1")
        assert(player:isKnownMediaLine("RM_1"))
        player:removeKnownMediaLine("RM_1")
        assert(not player:isKnownMediaLine("RM_1"))
        player:forgetRecipes()
        assert(player:getKnownRecipes():isEmpty())
        "#,
    )
    .unwrap();
    assert!(player.borrow().known_recipes.is_empty());
}

#[test]
fn a_character_can_be_moved_and_looks_where_it_is_told() {
    let (mut thread, player, _) = setup_with(ScriptManager::new());
    run(
        &mut thread,
        r#"
        player:teleportTo(50.5, 60.5, 0)
        assert(player:getX() == 50.5 and player:getY() == 60.5 and player:getZ() == 0)
        assert(math.abs(player:DistToSquared(53.5, 64.5) - 25) < 0.001)
        player:setPosition(51.5, 60.5, 0)
        assert(player:getX() == 51.5)
        player:facePosition(60, 60)
        assert(not player:isGettingUp() and not player:isNpc() and player:isCharacter())
        "#,
    )
    .unwrap();
    assert_eq!((player.borrow().vars.x, player.borrow().vars.y), (51.5, 60.5));
}

#[test]
fn what_the_menus_ask_of_a_character_has_an_answer() {
    let (mut thread, player, _) = setup_with(ScriptManager::new());
    crate::bind_leftovers::register(&mut thread);
    run(
        &mut thread,
        r#"
        assert(not player:isDriving())
        player:setAuthorizeShoveStomp(false)
        player:setAuthorizeMeleeAction(false)
        assert(not player:isAuthorizeMeleeAction())
        player:setAuthorizeMeleeAction(true)
        assert(player:isAuthorizeMeleeAction())
        assert(player:getClimbLadder() == nil)
        player:resetHairGrowingTime()
        assert(IsoUtils.DistanceTo(0, 0, 3, 4) == 5)
        assert(IsoUtils.DistanceToSquared(0, 0, 0, 1, 2, 2) == 9)
        assert(IsoPlayer.getAllSavedPlayers():isEmpty())
        "#,
    )
    .unwrap();
    assert!(!player.borrow().is_dead());
}
