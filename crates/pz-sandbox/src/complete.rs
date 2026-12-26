//! Options the installed game's own preset has and [`defs`](crate::defs)
//! could not read from its code. `Sandbox/Apocalypse.lua` gives every option
//! a value, which is enough to know what kind of option it is; without them
//! the settings screens stop at the first one they ask for.

use pz_core::config::ConfigOption;
use pz_kahlua::{TableRef, Value};

use crate::{parse_name, SandboxOption, SandboxOptions};

/// The far ends of an option whose limits are not known.
const FAR: i32 = 1_000_000;

impl SandboxOptions {
    /// Adds the options `preset` has and the list has not. `values_of(name)`
    /// is how many values an enum option called `name` has, 0 when it is not
    /// one. Returns the names added.
    pub fn complete_from(&mut self, preset: &TableRef, values_of: &dyn Fn(&str) -> i32) -> Vec<String> {
        let mut found = Vec::new();
        for (key, value) in preset.entries() {
            let Value::Str(key) = key else { continue };
            match value {
                Value::Table(group) => {
                    for (inner, value) in group.entries() {
                        if let Value::Str(inner) = inner {
                            found.push((format!("{key}.{inner}"), value));
                        }
                    }
                }
                _ if key.eq_ignore_ascii_case("version") => {}
                value => found.push((key.to_string(), value)),
            }
        }
        found.retain(|(name, _)| self.option_by_name(name).is_none());
        let mut added = Vec::new();
        for (name, value) in found {
            let (table_name, short_name) = parse_name(&name);
            let values = values_of(&short_name);
            let config = match value {
                Value::Bool(b) => ConfigOption::boolean(&name, b),
                Value::Str(s) => ConfigOption::string_max(&name, &s, 0),
                Value::Num(n) if values > 0 => ConfigOption::integer(&name, 1, values.max(n as i32), n as i32),
                Value::Num(n) if n.fract() != 0.0 => ConfigOption::double(&name, 0.0, f64::from(FAR), n),
                Value::Num(n) => ConfigOption::integer(&name, (n as i32).min(0), FAR, n as i32),
                _ => continue,
            };
            self.add_option(SandboxOption {
                config,
                is_enum: values > 0,
                enum_constants: None,
                translation: None,
                table_name,
                short_name,
                custom: false,
                page_name: None,
                value_translation: None,
            });
            added.push(name);
        }
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{OptionDef, OptionKind};

    #[test]
    fn what_the_code_did_not_say_comes_from_the_preset() {
        let known = OptionDef {
            name: "Zombies".into(),
            kind: OptionKind::Enum { num_values: 6, default: 4 },
            translation: None,
            value_translation: None,
        };
        let mut options = SandboxOptions::new(&[known]);
        let preset = TableRef::new();
        let lore = TableRef::new();
        for (name, value) in [("VERSION", 6.0), ("Zombies", 3.0), ("DayLength", 4.0), ("StartDay", 9.0), ("Loot", 0.6)] {
            preset.set_str(name, value);
        }
        preset.set_str("Fire", true);
        preset.set_str("Removal", "Base.Hat");
        lore.set_str("Speed", 2.0);
        preset.set_str("ZombieLore", lore);
        let values = |name: &str| match name {
            "DayLength" => 27,
            "Speed" => 4,
            _ => 0,
        };
        let mut added = options.complete_from(&preset, &values);
        added.sort();
        assert_eq!(added, ["DayLength", "Fire", "Loot", "Removal", "StartDay", "ZombieLore.Speed"]);
        assert!(options.complete_from(&preset, &values).is_empty());
        options.finish_init(Some(&preset));

        let kind = |name: &str| (options.option_by_name(name).unwrap().get_type(), options.option_by_name(name).unwrap().num_values());
        assert_eq!(kind("Zombies"), ("enum", 6));
        assert_eq!(kind("DayLength"), ("enum", 27));
        assert_eq!(kind("ZombieLore.Speed"), ("enum", 4));
        assert_eq!(kind("StartDay").0, "integer");
        assert_eq!(kind("Loot").0, "double");
        assert_eq!(kind("Fire").0, "boolean");
        assert_eq!(kind("Removal").0, "string");
        assert_eq!(options.option_by_name("DayLength").unwrap().config.get_int(), 4);
        assert_eq!(options.option_by_name("Zombies").unwrap().config.get_int(), 3);
        assert_eq!(options.option_by_name("ZombieLore.Speed").unwrap().table_name.as_deref(), Some("ZombieLore"));
    }
}
