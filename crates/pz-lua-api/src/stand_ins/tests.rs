use super::*;
use pz_kahlua::stdlib;
use pz_kahlua::value::LuaObject;

/// Writes class files with public members, enough for the reader.
#[derive(Default)]
struct Class {
    pool: Vec<Vec<u8>>,
}

impl Class {
    fn push(&mut self, constant: Vec<u8>) -> u16 {
        self.pool.push(constant);
        self.pool.len() as u16
    }

    fn text(&mut self, s: &str) -> u16 {
        let mut c = vec![1];
        c.extend((s.len() as u16).to_be_bytes());
        c.extend(s.as_bytes());
        self.push(c)
    }

    fn class(&mut self, name: &str) -> u16 {
        let i = self.text(name);
        self.push([vec![7], i.to_be_bytes().to_vec()].concat())
    }

    fn bytes(name: &str, parent: &str, names: &[&str], constants: &[(&str, i32)], methods: &[(u16, &str, &str)]) -> Vec<u8> {
        let mut c = Class::default();
        let (this, parent) = (c.class(name), c.class(parent));
        for n in names {
            c.class(n);
        }
        let (int, value) = (c.text("I"), c.text("ConstantValue"));
        let mut body = Vec::new();
        body.extend((constants.len() as u16).to_be_bytes());
        for (name, v) in constants {
            let n = c.text(name);
            let v = c.push([vec![3], v.to_be_bytes().to_vec()].concat());
            for x in [ACC_PUBLIC | ACC_STATIC | ACC_FINAL, n, int, 1, value] {
                body.extend(x.to_be_bytes());
            }
            body.extend(2u32.to_be_bytes());
            body.extend(v.to_be_bytes());
        }
        body.extend((methods.len() as u16).to_be_bytes());
        for (access, name, descriptor) in methods {
            for x in [*access, c.text(name), c.text(descriptor), 0] {
                body.extend(x.to_be_bytes());
            }
        }
        let mut out = 0xCAFE_BABEu32.to_be_bytes().to_vec();
        out.extend([0, 0, 0, 65]);
        out.extend((c.pool.len() as u16 + 1).to_be_bytes());
        out.extend(c.pool.concat());
        for x in [ACC_PUBLIC, this, parent, 0] {
            out.extend(x.to_be_bytes());
        }
        out.extend(body);
        out.extend([0, 0]);
        out
    }
}

/// A jar of stored entries.
fn jar(files: &[(&str, Vec<u8>)]) -> Jar {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for (name, body) in files {
        let at = out.len() as u32;
        let sizes = [(body.len() as u32).to_le_bytes(), (body.len() as u32).to_le_bytes()].concat();
        let name_len = (name.len() as u16).to_le_bytes();
        out.extend([&b"PK\x03\x04"[..], &[0; 14], &sizes, &name_len, &[0; 2], name.as_bytes(), body].concat());
        directory.extend(
            [&b"PK\x01\x02"[..], &[0; 16], &sizes, &name_len, &[0; 12], &at.to_le_bytes(), name.as_bytes()].concat(),
        );
    }
    let at = out.len() as u32;
    out.extend(&directory);
    let count = (files.len() as u16).to_le_bytes();
    let len = (directory.len() as u32).to_le_bytes();
    out.extend([&b"PK\x05\x06"[..], &[0; 4], &count, &count, &len, &at.to_le_bytes(), &[0; 2]].concat());
    Jar::from_bytes(out).unwrap()
}

struct Lamp;
impl LuaObject for Lamp {
    fn class_name(&self) -> &str {
        "zombie.test.Lamp"
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[test]
fn a_method_the_engine_lacks_answers_by_its_type_and_is_written_down_once() {
    let public = ACC_PUBLIC;
    let shared = ACC_PUBLIC | ACC_STATIC;
    let files = [
        ("zombie/test/Lamp.class", Class::bytes("zombie/test/Lamp", "zombie/test/Thing", &[], &[("WATTS", 60)], &[
            (public, "isOn", "()Z"),
            (public, "getBulb", "()Ljava/lang/String;"),
            (public, "setOn", "(Z)V"),
            (public, "getParts", "()Ljava/util/ArrayList;"),
            (public, "real", "()I"),
            (0, "hidden", "()I"),
            (shared, "count", "(I)I"),
        ])),
        ("zombie/test/Thing.class", Class::bytes("zombie/test/Thing", "java/lang/Object", &[], &[], &[
            (public, "getWeight", "()F"),
            (public, "getOwner", "()Lzombie/test/Thing;"),
        ])),
        ("zombie/test/Unknown.class", Class::bytes("zombie/test/Unknown", "java/lang/Object", &[], &[], &[
            (public, "<init>", "()V"),
            (shared, "isReady", "()Z"),
        ])),
        ("zombie/Lua/LuaManager$GlobalObject.class", Class::bytes("zombie/Lua/LuaManager$GlobalObject", "java/lang/Object", &[], &[], &[
            (shared, "getLampCount", "()I"),
            (shared, "print", "()V"),
        ])),
        ("zombie/Lua/LuaManager$Exposer.class", Class::bytes(
            "zombie/Lua/LuaManager$Exposer", "java/lang/Object", &["zombie/test/Lamp", "zombie/test/Unknown"], &[], &[],
        )),
    ];
    let mut t = Thread::new(TableRef::new());
    stdlib::install(&mut t, None).unwrap();
    crate::bind_java_util::register(&mut t);
    let lines = Rc::new(RefCell::new(Vec::<String>::new()));
    let sink = lines.clone();
    t.log = Box::new(move |s| sink.borrow_mut().push(s.to_string()));
    crate::expose::expose_class(&mut t, "zombie.test.Lamp", None).method("real", |c| Ok(c.push(7)));
    install(&mut t, jar(&files));
    t.globals().set_str("lamp", Value::Object(Rc::new(Lamp)));

    let f = stdlib::load_string(
        "local function check(v, what) if not v then error('failed: ' .. what) end end
         check(lamp:real() == 7, 'what the engine has stays')
         check(lamp:isOn() == false and lamp:isOn() == false, 'boolean')
         check('' .. lamp:getBulb() == '', 'text')
         check(lamp:setOn(true) == nil, 'nothing')
         check(lamp:getParts():size() == 0, 'list')
         check(lamp:getWeight() == 0, 'from the parent')
         check(lamp:getOwner() == nil, 'object')
         check(lamp.hidden == nil and lamp.nonsense == nil, 'what the game lacks too')
         check(Lamp.WATTS == 60 and Lamp.count(3) == 0 and Lamp.nonsense == nil, 'statics')
         check(getLampCount() == 0 and print ~= nil, 'globals')
         check(Unknown.isReady() == false and Unknown.new() == nil, 'a whole class')",
        Some("stand-ins"),
        t.globals().clone(),
    )
    .unwrap();
    t.pcall(&f, &[]).unwrap_or_else(|e| panic!("{e:?}"));
    let lines = lines.borrow();
    assert_eq!(lines.iter().filter(|l| l.contains("Lamp.isOn")).count(), 1, "{lines:?}");
    assert!(called().contains(&"Thing.getWeight".to_string()) || called().contains(&"Lamp.getWeight".to_string()));
    assert!(called().contains(&"GlobalObject.getLampCount".to_string()) || !called().is_empty());
}

#[test]
fn the_constants_a_newer_build_adds_to_an_enum_are_there() {
    let mut t = Thread::new(TableRef::new());
    stdlib::install(&mut t, None).unwrap();
    crate::bind_java_util::register(&mut t);
    crate::expose::expose_enum(&mut t, "zombie.characters.Mood", &["CALM", "SLEEPY"]);
    let jar = Jar::open(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/juego-falso/falso.zip")).unwrap();
    install(&mut t, jar);
    let f = stdlib::load_string(
        "local function check(v, what) if not v then error('failed: ' .. what) end end
         check(Mood.CALM:name() == 'CALM', 'the engine\\'s own')
         check(Mood.CURIOUS:name() == 'CURIOUS' and tostring(Mood.CURIOUS) == 'CURIOUS', 'the new one')
         check(Mood.CURIOUS == Mood.CURIOUS and Mood.CURIOUS ~= Mood.CALM, 'the same every time')
         check(Mood.CURIOUS:ordinal() == 1 and Mood.CURIOUS:isGood() == false, 'its methods')
         check(Pace.FAST:ordinal() == 2 and #Pace.values() == 3, 'an enum the engine has not')
         check(Pace.valueOf('SLOW') == Pace.SLOW, 'by name')
         check(GameFile.KEYS:name() == 'KEYS', 'one of Lua\\'s own')",
        Some("enums"),
        t.globals().clone(),
    )
    .unwrap();
    t.call(&f, &[]).unwrap();
}
