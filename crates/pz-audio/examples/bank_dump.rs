//! Prints how an event is put together for whoever has to find out why it
//! does not sound as it should: its instruments, buses, effects, automation
//! and modulators, and the mixer's buses it goes through.
//!
//! `cargo run -p pz-audio --release --example bank_dump -- <game dir> <event path | mixer | modulators>...`

use pz_audio::bank::{BankModel, InstrumentKind};
use pz_audio::BankFile;
use pz_audio::reader::Guid;
use pz_audio::strings::StringTable;
use std::collections::HashSet;
use std::path::PathBuf;

struct Banks(Vec<BankModel>, StringTable);

impl Banks {
    fn get<'a, T>(&'a self, f: impl Fn(&'a BankModel) -> Option<&'a T>) -> Option<&'a T> { self.0.iter().find_map(f) }
    fn name(&self, g: &Guid) -> String { self.1.path(g).map_or_else(|| g.to_string(), str::to_string) }

    fn properties(&self, pad: &str, owner: &Guid) {
        for p in self.get(|m| m.properties.get(owner)).into_iter().flatten() {
            println!("{pad}  property {} ({} {}) map {:?}", p.property, p.combine, p.unknown_b,
                self.get(|m| m.mappings.get(&p.mapping)).map(|m| format!("{:?}", m.points)));
            for c in &p.curves {
                let Some(curve) = self.get(|m| m.curves.get(c)) else { println!("{pad}    curve ?"); continue };
                let by = self.get(|m| m.parameter_sheets.values().find(|s| m.sheet_controllers.get(&s.id).is_some_and(|l| l.contains(&curve.controller))))
                    .and_then(|s| self.get(|m| m.parameters.get(&s.parameter))).map_or("timeline?".to_string(), |p| p.name.clone());
                println!("{pad}    by {by}: {}", curve.points.iter().map(|p| format!("({} {} s{} f{})", p.x, p.y, p.shape, p.flags)).collect::<Vec<_>>().join(" "));
            }
            for g in &p.modulators { self.modulator(&format!("{pad}    "), g); }
        }
    }

    fn modulator(&self, pad: &str, g: &Guid) {
        match self.get(|m| m.modulators.get(g)) {
            Some(m) => println!("{pad}modulator of {} decibels {} {:?}", m.property, m.decibels, m.kind),
            None => println!("{pad}modulator ? {g}"),
        }
    }

    fn bus(&self, pad: &str, g: &Guid) -> Option<Guid> {
        let (kind, b) = self.get(|m| m.buses.get(g))?;
        println!("{pad}bus {} {kind:?} {} dB, {} vol2, mode {} out {} vcas {:?}", self.name(g), b.body.volume_db, b.body.unknown_vol_2, b.body.speaker_mode, b.output.speaker_mode,
            b.body.vcas.iter().map(|v| self.name(v)).collect::<Vec<_>>());
        self.properties(pad, g);
        for (n, list) in [(1, &b.body.effects), (2, &b.body.effects_2)] {
            for e in list {
                if let Some(x) = self.get(|m| m.effects.get(e)) {
                    println!("{pad}  {n} effect {} bypass {} {}", x.kind, x.bypass, x.params.iter().map(|p| format!("{:?}", p).replace("Float", "").replace("Data", "D")).collect::<Vec<_>>().join(" ").chars().take(400).collect::<String>());
                } else if let Some(s) = self.get(|m| m.sends.get(e)) {
                    println!("{pad}  {n} send {} dB bypass {} to {}", s.level_db, s.bypass, self.name(&s.return_bus));
                } else {
                    println!("{pad}  {n} other {e}");
                }
                self.properties(&format!("{pad}  "), e);
            }
        }
        (b.output.target != Guid::NULL).then_some(b.output.target)
    }

    fn instrument(&self, pad: &str, g: &Guid, nested: &mut Vec<Guid>, buses: &mut Vec<Guid>, depth: usize) {
        let Some(i) = self.get(|m| m.instruments.get(g)) else { return println!("{pad}instrument ?") };
        println!("{pad}{} {} dB pitch? {} loop {} [{} {}] prob {} delay {}..{} voices {} trim {} when {:?} out {:?} tail {}", format!("{:?}", i.kind).split(' ').next().unwrap(), i.base.volume_db, i.base.pitch,
            i.base.loop_count, i.base.unknown_1c, i.base.unknown_20, i.base.probability, i.base.delay_min, i.base.delay_max, i.base.max_voices, i.base.left_trim,
            i.base.conditions.0,
            i.base.output.map(|o| o.target.to_string()[..9].to_string()), words(&i.base.raw[0x30..i.base.raw.len().min(0x90)]));
        if let Some(o) = i.base.output { buses.push(o.target); }
        self.properties(pad, g);
        if depth > 4 { return; }
        match &i.kind {
            InstrumentKind::Multi { playlist } | InstrumentKind::Scatterer { playlist, .. } => {
                println!("{pad} playlist mode {} {} of {}", playlist.mode, playlist.unknown, playlist.entries.len());
                for (g, _) in playlist.entries.iter().take(2) { self.instrument(&format!("{pad}   "), g, nested, buses, depth + 1); }
            }
            InstrumentKind::Event { event, raw } => { println!("{pad} event {} {}", self.name(event), words(&raw[16..])); nested.push(*event); }
            InstrumentKind::Single { waveform } => println!("{pad} waveform {:?}", self.get(|m| m.waveforms.get(waveform)).map(|w| (w.subsound, w.flags))),
            _ => {}
        }
    }

    fn event(&self, pad: &str, g: &Guid, seen: &mut HashSet<Guid>) {
        if !seen.insert(*g) || seen.len() > 12 { return; }
        let Some((m, e)) = self.0.iter().find_map(|m| Some((m, m.events.get(g)?))) else { return };
        println!("{pad}EVENT {} flags {} [{} {} {}] {:?} {}..{} max {}", self.name(g), e.flags, e.unknown_54, e.unknown_58, e.unknown_5c, e.stealing, e.min_distance, e.max_distance, e.max_instances);
        self.properties(pad, g);
        let (mut nested, mut buses) = (Vec::new(), vec![e.master_bus]);
        buses.extend(&e.tracks);
        for i in &e.instruments { self.instrument(&format!("{pad}  "), i, &mut nested, &mut buses, 0); }
        if let Some(t) = m.timelines.get(&e.timeline) {
            for (k, p) in t.instruments.iter().chain(&t.instruments_2).enumerate().take(12) {
                println!("{pad}  {} {}+{}", if k < t.instruments.len() { "at" } else { "locked" }, p.start, p.length);
                self.instrument(&format!("{pad}   "), &p.instrument, &mut nested, &mut buses, 0);
            }
        }
        for s in e.parameter_sheets.iter().filter_map(|s| self.get(|m| m.parameter_sheets.get(s))) {
            println!("{pad}  sheet of {} with {}", self.get(|m| m.parameters.get(&s.parameter)).map_or("?", |p| &p.name), s.instruments.len());
        }
        let mut done = HashSet::new();
        for b in buses { let mut at = Some(b); while let Some(b) = at.filter(|b| done.insert(*b)) { at = self.bus(&format!("{pad}  "), &b); } }
        for n in nested { self.event(&format!("{pad}    "), &n, seen); }
        if pad.is_empty() { println!("{pad}  -> mixer"); let mut at = Some(e.input_bus); while let Some(b) = at { at = self.bus(&format!("{pad}  "), &b); } }
    }
}

/// Four bytes at a time, as whichever number they look like.
fn words(b: &[u8]) -> String {
    b.chunks(4).map(|c| match <[u8; 4]>::try_from(c) {
        Ok(c) => {
            let (i, f) = (i32::from_le_bytes(c), f32::from_le_bytes(c));
            if i != 0 && (1.0e-5..1.0e7).contains(&f.abs()) { format!("{f}f") } else if (-1..70000).contains(&i) { i.to_string() } else { format!("{:08x}", u32::from_le_bytes(c)) }
        }
        Err(_) => format!("{c:02x?}"),
    }).collect::<Vec<_>>().join(" ")
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut banks = Banks(Vec::new(), StringTable::default());
    for path in pz_audio::startup_bank_paths(&PathBuf::from(&a[0])) {
        let file = BankFile::open(&path).unwrap();
        if let Some(s) = file.strings() { banks.1.merge(s); } else { banks.0.push(file.model().unwrap()); }
    }
    for what in &a[1..] {
        match what.as_str() {
            "mixer" => {
                let of_events: HashSet<Guid> = banks.0.iter().flat_map(|m| m.events.values()).flat_map(|e| e.tracks.iter().copied().chain([e.master_bus])).collect();
                let mut all: Vec<Guid> = banks.0.iter().flat_map(|m| m.buses.keys().copied()).filter(|g| !of_events.contains(g) && banks.1.path(g).is_some()).collect();
                all.sort_by_key(|g| banks.name(g));
                for g in all { banks.bus("", &g); }
            }
            "modulators" => {
                let mut many = std::collections::BTreeMap::new();
                for m in banks.0.iter().flat_map(|m| m.modulators.values()) { *many.entry(format!("{} {:?}", m.property, m.kind)).or_insert(0) += 1; }
                for (k, n) in many { println!("x{n}: {k}"); }
            }
            "properties" => {
                let mut many = std::collections::BTreeMap::new();
                for p in banks.0.iter().flat_map(|m| m.properties.values()).flatten() {
                    *many.entry((p.property, p.combine, p.unknown_b, p.curves.len().min(2), p.modulators.len().min(3))).or_insert(0) += 1;
                }
                for (k, n) in many { println!("property {} op {} {} curves {} modulators {}: {n}", k.0, k.1, k.2, k.3, k.4); }
            }
            "events" => {
                let mut all: Vec<(String, Guid)> = banks.0.iter().flat_map(|m| m.events.keys()).map(|g| (banks.name(g), *g)).collect();
                all.sort();
                for (_, g) in all { banks.event("", &g, &mut HashSet::new()); }
            }
            "parameters" => {
                let mut all: Vec<String> = banks.0.iter().flat_map(|m| m.parameters.values()).map(|p| format!("{} flags {:x} kind {} {}..{} default {} velocity {} {:?}", p.name, p.flags, p.kind, p.minimum, p.maximum, p.default, p.velocity, p.labels)).collect();
                all.sort();
                for p in all { println!("{p}"); }
            }
            "seeks" => {
                for p in banks.0.iter().flat_map(|m| m.parameters.values()) {
                    if banks.get(|m| m.properties.get(&p.id)).is_none() { continue; }
                    println!("{} {}..{} default {} flags {:x}", p.name, p.minimum, p.maximum, p.default, p.flags);
                    banks.properties("", &p.id);
                }
            }
            "owners" => {
                let mut many = std::collections::BTreeMap::new();
                for m in &banks.0 { for (owner, props) in &m.properties { for p in props {
                    let what = if let Some(i) = banks.get(|m| m.instruments.get(owner)) { format!("{:?}", i.kind).split([' ', '{']).next().unwrap().to_string() }
                        else if m.events.contains_key(owner) { "event".into() } else if let Some(b) = m.buses.get(owner) { format!("bus {:?}", b.0) }
                        else if let Some(e) = m.effects.get(owner) { format!("effect {}", e.kind) } else if m.sends.contains_key(owner) { "send".into() }
                        else if m.modulators.contains_key(owner) { "modulator".into() } else { "?".into() };
                    let map = banks.get(|m| m.mappings.get(&p.mapping)).map(|m| format!("{:?}", m.points)).unwrap_or_default();
                    let e = many.entry((p.property, what, p.combine, map)).or_insert((0, String::new()));
                    e.0 += 1;
                    e.1 = p.curves.first().and_then(|c| banks.get(|m| m.curves.get(c))).map(|c| c.points.iter().map(|p| format!("({} {})", p.x, p.y)).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                } } }
                for (k, n) in many { println!("property {} of {} op {} x{} map {} e.g. {}", k.0, k.1, k.2, n.0, k.3.chars().take(260).collect::<String>(), n.1.chars().take(160).collect::<String>()); }
            }
            // The events placed on the timeline of another, and how long they are by themselves.
            "nested" => {
                for m in &banks.0 { for (g, e) in &m.events {
                    let Some(t) = m.timelines.get(&e.timeline) else { continue };
                    for (list, places) in [("at", &t.instruments), ("locked", &t.instruments_2)] { for p in places {
                        let Some(i) = m.instruments.get(&p.instrument) else { continue };
                        let mut inside = Vec::new();
                        match &i.kind {
                            InstrumentKind::Event { event, .. } => inside.push(*event),
                            InstrumentKind::Multi { playlist } | InstrumentKind::Scatterer { playlist, .. } => for (g, _) in &playlist.entries {
                                if let Some(InstrumentKind::Event { event, .. }) = banks.get(|m| m.instruments.get(g)).map(|i| &i.kind) { inside.push(*event); }
                            },
                            _ => {}
                        }
                        let Some(child) = inside.first() else { continue };
                        let Some((cm, c)) = banks.0.iter().find_map(|m| Some((m, m.events.get(child)?))) else { continue };
                        if cm.snapshots.contains_key(&c.parent) { continue; }
                        let inner = cm.timelines.get(&c.timeline);
                        let long = inner.map_or(0, |t| t.instruments.iter().chain(&t.instruments_2).map(|p| p.start + p.length).max().unwrap_or(0));
                        println!("{} {list} {}+{} loop {} [{} {}] child {} long {long} {}", banks.name(g), p.start, p.length, i.base.loop_count, i.base.unknown_1c, i.base.unknown_20, banks.name(child), inner.map_or(String::new(), |t| format!("{:?}", t).chars().take(0).collect()));
                    } }
                } }
            }
            id if id.starts_with('{') => {
                let found = banks.0.iter().flat_map(|m| m.events.keys()).find(|g| g.to_string() == id).copied();
                banks.event("", &found.expect("no event with that id"), &mut HashSet::new());
            }
            path => match banks.1.lookup(path) { Some(g) => banks.event("", &g, &mut HashSet::new()), None => println!("no {path}") },
        }
    }
}
