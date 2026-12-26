//! The option reader against `tests/juego-falso/falso.zip`, whose source is next to it.

use pz_sandbox::defs::{scan, OptionKind};

fn options() -> pz_sandbox::defs::Scan {
    let jar = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip");
    scan(&pz_classfile::Jar::open(jar).unwrap()).unwrap()
}

#[test]
fn every_way_of_declaring_an_option_is_read() {
    let scan = options();
    let names: Vec<&str> = scan.options.iter().map(|o| o.name.as_str()).collect();
    assert_eq!(names, [
        "Plain", "PlainEnum", "FromConstant", "Real", "Counted", "Strong", "Direct", "Chosen", "Helped",
        "Lore.Speed", "Lore.Doors", "Text", "Rest",
    ]);
    let kind = |name: &str| scan.options.iter().find(|o| o.name == name).unwrap().kind.clone();
    let whole = |min, max, default| OptionKind::Integer { min, max, default };
    let one_of = |num_values, default| OptionKind::Enum { num_values, default };
    assert_eq!(kind("Plain"), OptionKind::Boolean { default: true });
    assert_eq!(kind("PlainEnum"), one_of(6, 2));
    assert_eq!(kind("FromConstant"), whole(1, 27, 4));
    assert_eq!(kind("Real"), OptionKind::Double { min: 0.01, max: 4.0, default: 1.0 });
    assert_eq!(kind("Counted"), one_of(3, 2));
    assert_eq!(kind("Strong"), OptionKind::StrongEnum {
        constants: ["SLOW", "NORMAL", "FAST"].map(String::from).to_vec(),
        default: "FAST".into(),
    });
    assert_eq!(kind("Direct"), one_of(5, 3));
    assert_eq!(kind("Chosen"), whole(0, 100, 10));
    assert_eq!(kind("Helped"), one_of(9, 1));
    assert_eq!(kind("Lore.Speed"), one_of(4, 2));
    assert_eq!(kind("Lore.Doors"), OptionKind::Boolean { default: false });
    assert_eq!(kind("Text"), OptionKind::String { default: "later".into(), max_length: 40 });
    assert_eq!(kind("Rest"), whole(-20, 20, 0));
}

#[test]
fn translations_are_kept_and_what_cannot_be_read_is_named() {
    let scan = options();
    let of = |name: &str| scan.options.iter().find(|o| o.name == name).unwrap();
    assert_eq!(of("PlainEnum").translation.as_deref(), Some("PlainName"));
    assert_eq!(of("PlainEnum").value_translation.as_deref(), Some("PlainValues"));
    assert_eq!(of("Rest").translation.as_deref(), Some("RestName"));
    assert_eq!(scan.problems.len(), 1);
    assert!(scan.problems[0].starts_with("newBooleanOption"), "{:?}", scan.problems);
}
