//! A weapon swung at doors, windows, barricades and trees.

use pz_characters::character::state::cx::{BlowLanded, ObjectBlow};

use super::*;

const WEST: (f32, f32) = (-1.0, 0.0);
const NORTH: (f32, f32) = (0.0, -1.0);

fn someone(x: f32, y: f32) -> Thumper {
    Thumper { zombie: false, ..Thumper::of(&zombie(x, y, 0)) }
}

fn axe() -> ObjectBlow {
    ObjectBlow { door_damage: 20, tree_damage: 35, door_sound: Some("AxeHitDoor".into()) }
}

fn swing(w: &mut World, at: (f32, f32), look: (f32, f32), blow: &ObjectBlow) -> BlowLanded {
    w.adapter().blow_ahead(&someone(at.0, at.1), look, true, blow)
}

#[test]
fn an_axe_opens_a_way_through_a_door() {
    let mut w = World::new();
    let d = w.add(12, 12, "door_w_mat", door(false, 50), true);
    let health = |w: &World| match &w.object(d)?.borrow().kind {
        ObjectKind::Door(d) => Some(d.health),
        _ => None,
    };
    // Looking at another side, or from too far: nothing.
    assert_eq!(swing(&mut w, (12.5, 12.5), NORTH, &axe()), BlowLanded::Nothing);
    assert_eq!(swing(&mut w, (14.5, 12.5), WEST, &axe()), BlowLanded::Nothing);
    assert_eq!(health(&w), Some(50));
    // From inside, then from the other side of the edge.
    assert_eq!(swing(&mut w, (12.5, 12.5), WEST, &axe()), BlowLanded::Thumpable);
    assert_eq!(health(&w), Some(30));
    assert_eq!(w.engine.played, ["AxeHitDoor"]);
    assert_eq!(swing(&mut w, (11.5, 12.5), (1.0, 0.0), &axe()), BlowLanded::Thumpable);
    assert_eq!(health(&w), Some(10));
    assert_eq!(swing(&mut w, (12.5, 12.5), WEST, &axe()), BlowLanded::Thumpable);
    assert_eq!(health(&w), None);
    assert!(w.engine.items.iter().any(|i| i == "Base.UnusableWood"));
}

#[test]
fn a_window_breaks_and_a_barricade_goes_first() {
    let mut w = World::new();
    let kind = window(&w, 50);
    let win = w.add(12, 12, "window_w", kind, true);
    w.barricade(12, 12, IsoDirections::W, &[150]);
    let smashed = |w: &World| matches!(&w.object(win).unwrap().borrow().kind, ObjectKind::Window(w) if w.destroyed);
    // Two blows for the plank, one for the glass.
    for _ in 0..2 {
        assert_eq!(swing(&mut w, (12.5, 12.5), WEST, &axe()), BlowLanded::Thumpable);
        assert!(!smashed(&w));
    }
    assert_eq!(swing(&mut w, (12.5, 12.5), WEST, &axe()), BlowLanded::Thumpable);
    assert!(smashed(&w));
    // Broken already, a swing passes through it.
    assert_eq!(swing(&mut w, (12.5, 12.5), WEST, &axe()), BlowLanded::Nothing);
}

#[test]
fn a_felled_tree_leaves_its_logs() {
    let mut w = World::new();
    let tree = pz_world::objects::IsoTree { size: 3, log_yield: 2, damage: 80 };
    let r = w.add(12, 11, "tree_a", ObjectKind::Tree(tree), false);
    // A knife does nothing to it.
    let knife = ObjectBlow { door_damage: 1, ..Default::default() };
    assert_eq!(swing(&mut w, (12.5, 12.5), NORTH, &knife), BlowLanded::Nothing);
    for _ in 0..2 {
        assert_eq!(swing(&mut w, (12.5, 12.5), NORTH, &axe()), BlowLanded::Tree);
        assert!(w.object(r).is_some());
    }
    assert_eq!(swing(&mut w, (12.5, 12.5), NORTH, &axe()), BlowLanded::Tree);
    assert!(w.object(r).is_none());
    assert_eq!(w.engine.items.iter().filter(|i| *i == "Base.Log").count(), 2);
    assert!(w.engine.played.iter().any(|s| s == "ChopTree"));
}
