use super::*;
use crate::item_texture::{CapturedScriptTextures, QUESTION_TEXTURE};
use crate::{ItemClass, ItemTemplate};
use pz_render::{LuaTexture, Texture, TextureRef, TextureRefLoader};
use std::cell::Cell;

struct Restore(Option<TextureRefLoader>, Option<NativeSaveBufferRef>);
impl Restore {
    fn new() -> Self {
        Self(
            pz_render::install_texture_ref_loader(None),
            COMPARE.with(|slot| slot.borrow_mut().take()),
        )
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        drop(pz_render::install_texture_ref_loader(self.0.take()));
        COMPARE.with(|slot| {
            *slot.borrow_mut() = self.1.take();
        });
        crate::component_host::drain_retired_components();
    }
}
struct Env(Vec<Rc<ItemTemplate>>);
impl ItemEnv for Env {
    fn template(&self, id: i16) -> Option<Rc<ItemTemplate>> {
        self.0.get((id - 1) as usize).cloned()
    }
    fn exists(&self, id: i16) -> bool {
        id > 0 && (id as usize) <= self.0.len()
    }
}
fn template(class: ItemClass, name: &str) -> ItemTemplate {
    let mut t = ItemTemplate::new(class, "Base", name);
    t.texture_capture = Some(CapturedScriptTextures::new(None, Vec::new()));
    t
}
fn actual(t: Rc<ItemTemplate>, id: i16, item_id: i32) -> ItemRef {
    let item = crate::env::create_from_template_ref(&Env(vec![]), t, id).unwrap();
    item.borrow_mut().id = item_id;
    item
}
fn asset_template(class: ItemClass, name: &str) -> Rc<ItemTemplate> {
    use crate::template::ScriptItemRef;
    use pz_scripts::ScriptObject;
    let texture: TextureRef = Rc::new(LuaTexture::new(Texture::empty(&format!("Item_{name}"))));
    let captured = texture.clone();
    let target = format!("Item_{name}");
    let old = pz_render::install_texture_ref_loader(Some(Rc::new(move |_, name| {
        Ok((name == target).then(|| captured.clone()))
    })));
    let sm = pz_scripts::ScriptManager::new();
    sm.parse_script(pz_scripts::ScriptLoadMode::Init, "module Base {} ")
        .unwrap();
    sm.enable_texture_capture();
    let module = sm.get_module("Base").unwrap();
    let mut script = pz_scripts::objects::items::Item::new();
    script.set_module(&module);
    script.init_load_pp(&sm, name);
    script
        .load(&sm, name, &format!("item {name} {{ Icon = {name}, }}"))
        .unwrap();
    assert!(script.texture_capture_complete());
    let mut t = template(class, name);
    t.script = Some(ScriptItemRef(Rc::new(RefCell::new(script))));
    drop(pz_render::install_texture_ref_loader(old));
    Rc::new(t)
}
fn inventory(item: &ItemRef) -> ContainerRef {
    let body = item.borrow();
    let ItemKind::Container(bag) = &body.kind else {
        panic!("bag fixture")
    };
    bag.container.clone()
}
fn decoded(w: &Writer, env: &dyn ItemEnv) -> crate::ItemContainer {
    let mut c = crate::ItemContainer::new(None);
    c.load(&mut crate::io::Reader::new(&w.buf), 249, env)
        .unwrap();
    c
}

#[test]
fn actual_nested_null_texture_bag_saves_without_provider_and_returns_same_owners() {
    let _restore = Restore::new();
    let bag_t = Rc::new(template(ItemClass::Container, "Bag"));
    let key_t = Rc::new(template(ItemClass::Key, "Key"));
    let env = Env(vec![bag_t.clone(), key_t.clone()]);
    let bag = actual(bag_t, 1, 101);
    let key = actual(key_t, 2, 202);
    inventory(&bag).borrow_mut().items.push(key.clone());
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(bag.clone());
    let mut w = Writer::new();
    let saved = save_container_ref(&root, &mut w, &env).unwrap();
    assert!(Rc::ptr_eq(&saved[0], &bag));
    assert_eq!(bag.borrow().id, 101);
    assert_eq!(key.borrow().id, 202);
    let back = decoded(&w, &env);
    assert_eq!(back.items[0].id(), 101);
    let ItemKind::Container(bag_data) = &back.items[0].as_item().unwrap().kind else {
        panic!("decoded bag")
    };
    assert_eq!(bag_data.container.borrow().items[0].borrow().id, 202);
}

#[test]
fn first_comparison_asset_failure_keeps_output_prefix_and_restores_id_guard_free() {
    let _restore = Restore::new();
    let t = asset_template(ItemClass::Normal, "Asset");
    let item = actual(t.clone(), 1, 42);
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().kind = "root".into();
    root.borrow_mut().explored = true;
    root.borrow_mut().items.push(item.clone());
    let receiver = item.clone();
    let parent = root.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, name| {
        assert_eq!(name, QUESTION_TEXTURE);
        let body = receiver
            .try_borrow_mut()
            .expect("item guard survived provider");
        assert_eq!(body.id, 0);
        let _parent = parent
            .try_borrow_mut()
            .expect("container guard survived provider");
        Err(pz_render::TextureHostError::Unavailable(
            "first compare asset",
        ))
    })));
    let mut w = Writer::new();
    w.i8(9);
    assert!(matches!(
        save_container_ref(&root, &mut w, &Env(vec![t])),
        Err(ItemPersistenceError::Host(RuntimeHostError::Unsupported {
            operation: "first compare asset",
            ..
        }))
    ));
    let mut prefix = Writer::new();
    prefix.i8(9);
    prefix.string("root");
    prefix.bool(true);
    prefix.i16(0);
    assert_eq!(
        w.buf, prefix.buf,
        "no run count/record before first comparison completes"
    );
    assert_eq!(item.borrow().id, 42);

    let calls = Rc::new(Cell::new(0));
    let count = calls.clone();
    let receiver = item.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, _| {
        let n = count.get() + 1;
        count.set(n);
        assert_eq!(receiver.borrow().id, if n == 1 { 0 } else { 42 });
        if n == 1 {
            Ok(None)
        } else {
            Err(pz_render::TextureHostError::Unavailable(
                "direct record asset",
            ))
        }
    })));
    let mut direct = Writer::new();
    direct.i8(9);
    let direct_template = item.borrow().template.clone();
    assert!(matches!(
        save_container_ref(&root, &mut direct, &Env(vec![direct_template])),
        Err(ItemPersistenceError::Host(RuntimeHostError::Unsupported {
            operation: "direct record asset",
            ..
        }))
    ));
    assert_eq!(calls.get(), 2);
    assert!(direct.buf.starts_with(&prefix.buf));
    let at = prefix.buf.len();
    assert_eq!(
        &direct.buf[at..at + 8],
        &[0, 0, 0, 1, 0, 0, 0, 0],
        "run count then success-only record size placeholder"
    );
    assert!(
        direct.buf.len() > at + 15,
        "actual failed record prefix is not staged away"
    );
    assert_eq!(
        i32::from_be_bytes(direct.buf[at + 11..at + 15].try_into().unwrap()),
        42
    );
    assert_eq!(item.borrow().id, 42);
}

#[test]
fn captured_groups_survive_list_replacement_and_duplicate_ids_and_tail_are_read_late() {
    let _restore = Restore::new();
    let a = asset_template(ItemClass::Normal, "A");
    let b = asset_template(ItemClass::Normal, "B");
    let env = Env(vec![a.clone(), b.clone()]);
    let first = actual(a.clone(), 1, 100);
    let duplicate = actual(a, 1, 200);
    let other = actual(b, 2, 300);
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items = vec![first.clone(), other.clone(), duplicate.clone()];
    let parent = root.clone();
    let f = first.clone();
    let d = duplicate.clone();
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, name| {
        assert_eq!(name, QUESTION_TEXTURE);
        let n = seen.get() + 1;
        seen.set(n);
        if n == 1 {
            assert_eq!(f.borrow().id, 0);
            parent.borrow_mut().items.clear();
            parent.borrow_mut().has_been_looted = true;
            parent.borrow_mut().capacity = 91;
            d.borrow_mut().id = 250;
        }
        if n == 2 {
            assert_eq!(d.borrow().id, 0);
        }
        if n == 3 {
            assert_eq!(f.borrow().id, 100);
            d.borrow_mut().id = 999;
        }
        Ok(None)
    })));
    let mut w = Writer::new();
    let saved = save_container_ref(&root, &mut w, &env).unwrap();
    assert_eq!(
        calls.get(),
        5,
        "lazy first/candidate/direct saves, then B first/direct"
    );
    assert!(root.borrow().items.is_empty());
    assert!(
        Rc::ptr_eq(&saved[0], &first)
            && Rc::ptr_eq(&saved[1], &duplicate)
            && Rc::ptr_eq(&saved[2], &other)
    );
    let back = decoded(&w, &env);
    assert_eq!(
        back.items.iter().map(|item| item.id()).collect::<Vec<_>>(),
        [100, 999, 300]
    );
    assert!(back.has_been_looted);
    assert_eq!(back.capacity, 91);
}

#[test]
fn comparison_overflow_retries_before_later_provider_and_reentrant_save_shares_buffer() {
    let _restore = Restore::new();
    let t = asset_template(ItemClass::Normal, "Large");
    let item = actual(t.clone(), 1, 64);
    crate::moddata::set_mod_data_value_ref(
        &item, "payload", Some(pz_kahlua::Value::str(&"x".repeat(4000))),
    ).unwrap();
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(item.clone());
    let small_t = Rc::new(template(ItemClass::Normal, "Small"));
    let small = actual(small_t.clone(), 1, 7);
    let nested = crate::shared::SharedContainer::default().into_ref();
    nested.borrow_mut().items.push(small);
    let env = Env(vec![t]);
    let nested_env = Env(vec![small_t]);
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let receiver = item.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, _| {
        let n = seen.get() + 1;
        seen.set(n);
        if n == 1 {
            assert_eq!(receiver.borrow().id, 0);
            let before = current_buffer();
            assert!(io::native_buffer_capacity(&before).unwrap() > 1024);
            let old_position = io::native_buffer_position(&before).unwrap();
            let mut inner = Writer::new();
            save_container_ref(&nested, &mut inner, &nested_env).unwrap();
            assert_eq!(decoded(&inner, &nested_env).items[0].id(), 7);
            assert!(Rc::ptr_eq(&before, &current_buffer()));
            assert_ne!(io::native_buffer_position(&before).unwrap(), old_position);
        }
        Ok(None)
    })));
    let mut w = Writer::new();
    save_container_ref(&root, &mut w, &env).unwrap();
    assert_eq!(
        calls.get(),
        2,
        "overflow cannot call provider before growth/replay"
    );
    assert_eq!(item.borrow().id, 64);
    assert_eq!(decoded(&w, &env).items[0].id(), 64);
}

#[test]
fn typed_table_borrow_and_selected_raw_records_keep_native_stream_prefixes() {
    let _restore = Restore::new();
    let t = Rc::new(template(ItemClass::Normal, "Table"));
    let item = actual(t.clone(), 1, 55);
    let table = crate::moddata::get_mod_data_ref(&item).unwrap();
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(item.clone());
    let held = table.try_borrow_body_mut().unwrap();
    let mut w = Writer::new();
    assert!(matches!(
        save_container_ref(&root, &mut w, &Env(vec![t])),
        Err(ItemPersistenceError::Host(RuntimeHostError::Borrowed(_)))
    ));
    assert_eq!(item.borrow().id, 55);
    let mut prefix = Writer::new();
    prefix.string("none");
    prefix.bool(false);
    prefix.i16(0);
    assert_eq!(w.buf, prefix.buf);
    drop(held);
    root.borrow_mut()
        .raw_items
        .push(crate::SavedItem::Raw(vec![0; 7]));
    let mut w = Writer::new();
    assert!(matches!(
        save_container_ref(&root, &mut w, &Env(vec![])),
        Err(ItemPersistenceError::Host(RuntimeHostError::Unsupported {
            operation: "actual container save selected raw archive records",
            ..
        }))
    ));
    let mut prefix = Writer::new();
    prefix.string("none");
    prefix.bool(false);
    assert_eq!(
        w.buf, prefix.buf,
        "raw capability fails before compression count placeholder"
    );
}

#[test]
fn unread_input_owners_are_retired_before_first_fallible_grouping_read() {
    let _restore = Restore::new();
    let t = Rc::new(template(ItemClass::Normal, "Owner"));
    let first = actual(t.clone(), 1, 1);
    let second = actual(t, 1, 2);
    crate::component_host::drain_retired_components();
    let weak = Rc::downgrade(&second);
    let input = vec![first.clone(), second];
    let held = first.borrow_mut();
    let mut w = Writer::new();
    w.i8(7);
    assert!(matches!(
        save_items_ref(&input, &mut w, &Env(vec![]), None),
        Err(ItemPersistenceError::Host(RuntimeHostError::Borrowed(_)))
    ));
    assert_eq!(w.buf, [7]);
    drop(held);
    drop(input); // The caller may still hold its outer WORLD guard here.
    assert!(
        weak.upgrade().is_some(),
        "unread second owner must remain queued"
    );
    crate::component_host::drain_retired_components();
    assert!(weak.upgrade().is_none());
}

#[test]
fn bag_tail_rereads_current_inventory_after_parent_asset_callback() {
    let _restore = Restore::new();
    let bag_t = asset_template(ItemClass::Container, "BagAsset");
    let key_t = Rc::new(template(ItemClass::Key, "Key"));
    let env = Env(vec![bag_t.clone(), key_t.clone()]);
    let bag = actual(bag_t, 1, 11);
    let key = actual(key_t, 2, 22);
    let old = inventory(&bag);
    let replacement = crate::shared::SharedContainer::default().into_ref();
    replacement.borrow_mut().id = 42;
    replacement.borrow_mut().items.push(key);
    let new = replacement.clone();
    let receiver = bag.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, _| {
        let mut body = receiver
            .try_borrow_mut()
            .expect("parent guard spans Question");
        let ItemKind::Container(data) = &mut body.kind else {
            panic!("bag")
        };
        data.container = new.clone().into();
        data.weight_reduction = 57;
        Ok(None)
    })));
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(bag);
    let mut w = Writer::new();
    save_container_ref(&root, &mut w, &env).unwrap();
    let back = decoded(&w, &env);
    let ItemKind::Container(data) = &back.items[0].as_item().unwrap().kind else {
        panic!("decoded bag")
    };
    assert_eq!(data.weight_reduction, 57);
    assert_eq!(data.container.borrow().id, 42);
    assert_eq!(data.container.borrow().items[0].borrow().id, 22);
    assert!(old.borrow().items.is_empty());
}

#[test]
fn native_numeric_attribute_precheck_has_no_self_fast_path_or_id_substitute() {
    use pz_entity::context::Lookup;
    use pz_entity::tables::{AttributeTypeInfo, InitialValue};
    use pz_entity::{AttributeTypes, NumericAttributeValidation};
    let _restore = Restore::new();
    let mut types = AttributeTypes::default();
    let canonical = types.insert_with_validation(
        AttributeTypeInfo {
            id: 0,
            name: "Sharpness".into(),
            kind: AttributeKind::Float,
            initial: Some(InitialValue::Float(1.0)),
            hidden_ui: true,
        },
        false,
        Lookup::Found(NumericAttributeValidation {
            requires_validation: false,
            bounds: None,
        }),
    );
    let mut other_types = AttributeTypes::default();
    let same_id_different_ref = other_types.insert_with_validation(
        AttributeTypeInfo {
            id: 0,
            name: "Sharpness".into(),
            kind: AttributeKind::Float,
            initial: Some(InitialValue::Float(1.0)),
            hidden_ui: true,
        },
        false,
        Lookup::Found(NumericAttributeValidation {
            requires_validation: false,
            bounds: None,
        }),
    );
    let a = pz_entity::runtime_pool::obtain_component(ComponentType::Attributes).unwrap();
    let b = pz_entity::runtime_pool::obtain_component(ComponentType::Attributes).unwrap();
    let mut retired = RetiredComponents::new();
    a.borrow_mut()
        .attributes_mut()
        .unwrap()
        .set_value(&canonical, AttributeValue::Float(f32::NAN), &mut retired)
        .unwrap();
    assert!(!attributes_identical(&a, &a).unwrap());
    a.borrow_mut()
        .attributes_mut()
        .unwrap()
        .set_value(&canonical, AttributeValue::Float(-0.0), &mut retired)
        .unwrap();
    b.borrow_mut()
        .attributes_mut()
        .unwrap()
        .set_value(&canonical, AttributeValue::Float(0.0), &mut retired)
        .unwrap();
    assert!(attributes_identical(&a, &b).unwrap());
    let c = pz_entity::runtime_pool::obtain_component(ComponentType::Attributes).unwrap();
    c.borrow_mut()
        .attributes_mut()
        .unwrap()
        .set_value(
            &same_id_different_ref,
            AttributeValue::Float(0.0),
            &mut retired,
        )
        .unwrap();
    assert!(!attributes_identical(&a, &c).unwrap());
    crate::component_host::retire_components(retired);
}

#[test]
fn id_finally_restores_even_when_unrelated_provider_panic_is_rethrown() {
    let _restore = Restore::new();
    let t = asset_template(ItemClass::Normal, "Panic");
    let item = actual(t.clone(), 1, 77);
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(item.clone());
    pz_render::install_texture_ref_loader(Some(Rc::new(|_, _| {
        panic!("unrelated provider sentinel")
    })));
    let mut w = Writer::new();
    let failure = catch_unwind(AssertUnwindSafe(|| {
        save_container_ref(&root, &mut w, &Env(vec![t]))
    }));
    let payload = failure.unwrap_err();
    assert_eq!(
        payload.downcast_ref::<&str>(),
        Some(&"unrelated provider sentinel")
    );
    assert_eq!(item.borrow().id, 77);
}

#[test]
fn a_map_and_a_weapon_with_a_part_are_written_whole() {
    let _restore = Restore::new();
    let map = actual(Rc::new(template(ItemClass::Map, "Map")), 1, 18);
    if let ItemKind::Map { map_id, .. } = &mut map.borrow_mut().kind {
        *map_id = "KnownMap".into();
    }
    let mut output = Writer::new();
    output.i8(99);
    crate::item_texture::save_item_ref(&map, &mut output, &Env(vec![])).unwrap();
    assert_eq!(output.buf[0], 99);
    assert!(output.buf.ends_with(b"\0\x08KnownMap\0\x02\0\0\0\0"));
    let weapon = actual(Rc::new(template(ItemClass::Weapon, "Weapon")), 1, 19);
    if let ItemKind::Weapon(data) = &mut weapon.borrow_mut().kind {
        data.clip_size = 8;
        let mut part = crate::InventoryItem::create(
            Rc::new(ItemTemplate::new(
                ItemClass::WeaponPart,
                "Base",
                "ArchivePart",
            )),
            2,
        );
        part.id = 0x1122_3344;
        data.attachments.push(part);
        data.fire_mode = Some("LATER".into());
    }
    let mut output = Writer::new();
    output.i8(98);
    crate::item_texture::save_item_ref(&weapon, &mut output, &Env(vec![])).unwrap();
    assert_eq!(output.buf[0], 98);
    let at = |what: &[u8]| output.buf.windows(what.len()).position(|b| b == what).unwrap();
    // The clip and the number of parts, the part, and what comes after it.
    let parts = at(&[0, 0, 0, 8, 1, 0, 2]);
    assert!(parts < at(&0x1122_3344i32.to_be_bytes()));
    assert!(at(&0x1122_3344i32.to_be_bytes()) < at(b"LATER"));
}


#[test]
fn nested_live_moddata_borrow_restores_actual_id_and_keeps_first_comparison_prefix() {
    let _restore = Restore::new();
    let t = Rc::new(template(ItemClass::Normal, "NestedTable"));
    let item = actual(t.clone(), 1, 55);
    let nested = pz_kahlua::TableRef::new();
    crate::moddata::set_mod_data_value_ref(
        &item,
        "child",
        Some(pz_kahlua::Value::Table(nested.clone())),
    )
    .unwrap();
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(item.clone());
    let held = nested.try_borrow_body_mut().unwrap();
    let mut writer = Writer::new();
    let failure = save_container_ref(&root, &mut writer, &Env(vec![t])).unwrap_err();
    assert!(matches!(
        failure,
        ItemPersistenceError::Host(RuntimeHostError::Borrowed(_))
    ));
    assert_eq!(item.borrow().id, 55);
    let mut prefix = Writer::new();
    prefix.string("none");
    prefix.bool(false);
    prefix.i16(0);
    assert_eq!(
        writer.buf, prefix.buf,
        "no run count or actual sized record before comparison completes"
    );
    let buffer = current_buffer();
    let end = io::native_buffer_position(&buffer).unwrap();
    let bytes = io::native_buffer_bytes(&buffer, 0, end).unwrap();
    assert!(bytes.ends_with(&[0, 0, 0, 1, 0, 0, 5, b'c', b'h', b'i', b'l', b'd', 2]));
    assert_eq!(
        &bytes[..4],
        &[0, 0, 0, 0],
        "scratch length patch is success-only"
    );
    drop(held);
}

#[test]
fn live_moddata_overflow_replays_before_provider_failure_and_restores_real_id() {
    let _restore = Restore::new();
    let t = asset_template(ItemClass::Normal, "LiveLarge");
    let item = actual(t.clone(), 1, 91);
    crate::moddata::set_mod_data_value_ref(
        &item,
        "payload",
        Some(pz_kahlua::Value::str(&"x".repeat(4000))),
    )
    .unwrap();
    let table = crate::moddata::get_mod_data_ref(&item).unwrap();
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(item.clone());
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let receiver = item.clone();
    let parent = root.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, name| {
        assert_eq!(name, QUESTION_TEXTURE);
        seen.set(seen.get() + 1);
        assert!(
            io::native_buffer_capacity(&current_buffer()).unwrap() > 1024,
            "the whole string must fit before later native provider phase"
        );
        assert_eq!(receiver.try_borrow_mut().unwrap().id, 0);
        assert!(parent.try_borrow_mut().is_ok());
        Err(pz_render::TextureHostError::Borrowed(
            "after ModData overflow replay",
        ))
    })));
    let mut writer = Writer::new();
    let error = save_container_ref(&root, &mut writer, &Env(vec![t])).unwrap_err();
    assert!(matches!(
        error,
        ItemPersistenceError::Host(RuntimeHostError::Borrowed("after ModData overflow replay"))
    ));
    assert_eq!(
        calls.get(),
        1,
        "overflow cannot invoke later provider or become Native absence"
    );
    assert_eq!(item.borrow().id, 91);
    assert!(table.ptr_eq(&crate::moddata::get_mod_data_ref(&item).unwrap()));
    assert_eq!(
        table
            .try_rawget(&pz_kahlua::Value::str("payload"))
            .unwrap()
            .as_str()
            .unwrap()
            .len(),
        4000
    );
    let mut prefix = Writer::new();
    prefix.string("none");
    prefix.bool(false);
    prefix.i16(0);
    assert_eq!(writer.buf, prefix.buf);
}

/// CompressIdenticalItems saves each candidate with InventoryItem.save into
/// its scratch ByteBuffer; saveEntity writes the components there too.
fn identical_items_with_component_round_trip(component: pz_entity::Component) {
    use crate::component::{encode_component, BLOB_WORLD_VERSION};
    use crate::item_components::ItemComponents;
    let _restore = Restore::new();
    let t = Rc::new(template(ItemClass::Normal, "WaterBottle"));
    let env = Env(vec![t.clone()]);
    let root = crate::shared::SharedContainer::default().into_ref();
    let mut items = Vec::new();
    for item_id in [11, 12] {
        let item = actual(t.clone(), 1, item_id);
        item.borrow_mut().components = ItemComponents::from_encoded_blobs(
            vec![encode_component(component.clone())],
            BLOB_WORLD_VERSION,
        )
        .unwrap();
        root.borrow_mut().items.push(item.clone());
        items.push(item);
    }
    let mut w = Writer::new();
    save_container_ref(&root, &mut w, &env).unwrap();
    assert_eq!(items[0].borrow().id, 11);
    assert_eq!(items[1].borrow().id, 12);
    let back = decoded(&w, &env);
    assert_eq!(back.items.len(), 2);
    for item in &back.items {
        assert_eq!(item.as_item().unwrap().components.len(), 1);
    }
}

#[test]
fn identical_items_with_components_compare_in_native_buffer() {
    identical_items_with_component_round_trip(pz_entity::Component::FluidContainer(
        pz_entity::FluidContainer::default(),
    ));
}

#[test]
fn identical_items_with_large_component_retry_after_native_overflow() {
    identical_items_with_component_round_trip(pz_entity::Component::Opaque {
        kind: ComponentType::FurnaceLogic,
        data: vec![7; 3000],
    });
}

fn live_component(item: &ItemRef, value: pz_entity::Component) -> ComponentRef {
    let component = pz_entity::RuntimeComponent::new_unowned(value).unwrap();
    item.borrow_mut().components.runtime_mut().push_ref_if_absent(component.clone()).unwrap();
    assert!(component.borrow_mut().replace_owner(Some(&pz_entity::EntityOwner::from_ref(item))).is_none());
    component
}

#[test]
fn component_comparison_overflow_retries_before_provider_and_restores_id_on_error() {
    let _restore = Restore::new();
    let t = asset_template(ItemClass::Normal, "LargeComponent");
    let item = actual(t.clone(), 1, 91);
    let component = live_component(&item, pz_entity::Component::Script(pz_entity::components::basic::EntityScriptInfo {
        // This payload alone exceeds a 3 KiB scratch buffer, independently
        // of item framing, so reaching the provider requires capacity >=4 KiB.
        original_is_item: true, original_script: Some("x".repeat(4000)),
    }));
    let root = crate::shared::SharedContainer::default().into_ref();
    root.borrow_mut().items.push(item.clone());
    let calls = Rc::new(Cell::new(0));
    let seen = calls.clone();
    let receiver = item.clone();
    pz_render::install_texture_ref_loader(Some(Rc::new(move |_, _| {
        seen.set(seen.get() + 1);
        assert!(io::native_buffer_capacity(&current_buffer()).unwrap() >= 4096);
        assert_eq!(receiver.try_borrow_mut().unwrap().id, 0);
        Err(pz_render::TextureHostError::Borrowed("after component overflow replay"))
    })));
    let mut output = Writer::new();
    assert!(matches!(save_container_ref(&root, &mut output, &Env(vec![t])),
        Err(ItemPersistenceError::Host(RuntimeHostError::Borrowed("after component overflow replay")))));
    assert_eq!(calls.get(), 1, "component overflow must precede the later provider");
    assert_eq!(item.borrow().id, 91);
    assert!(Rc::ptr_eq(&component, &item.borrow().components.get_ref(ComponentType::Script).unwrap().unwrap()));
    assert!(component.borrow().owner_slot().unwrap().ptr_eq(&pz_entity::EntityOwner::from_ref(&item)));
    let mut retired = RetiredComponents::new();
    crate::component_host::detach_component_for_transfer(&item, ComponentType::Script, &mut retired).unwrap();
    crate::component_host::retire_components(retired);
}

#[test]
fn bounded_component_overflow_precedes_later_component_fault_and_keeps_prefix() {
    let _restore = Restore::new();
    let t = Rc::new(template(ItemClass::Normal, "Components"));
    let item = actual(t, 1, 55);
    let first = live_component(&item, pz_entity::Component::Script(pz_entity::components::basic::EntityScriptInfo {
        original_is_item: false, original_script: Some("x".repeat(3000)),
    }));
    let second = live_component(&item, pz_entity::Component::Durability(Default::default()));
    let small = io::new_native_save_buffer();
    let mut writer = Writer::for_native_buffer(&small);
    let second_guard = second.borrow_mut();
    let outcome = io::catch_native_overflow(|| item.borrow().components.write_to_runtime(&mut writer, 249));
    assert!(matches!(outcome, Err(NativeWriterFault::Overflow)));
    assert_eq!(io::native_buffer_position(&small).unwrap(), 11);
    assert_eq!(io::native_buffer_bytes(&small, 0, 11).unwrap(), [2, 0, 0, 0, 0, 0, ComponentType::Script.id() as u8, 0, 1, 0x0b, 0xb8]);
    let mut grown = small;
    while io::native_buffer_capacity(&grown).unwrap() < 4096 {
        grown = io::native_buffer_ensure_capacity(&grown).unwrap();
    }
    io::native_buffer_clear(&grown).unwrap();
    let mut writer = Writer::for_native_buffer(&grown);
    let error = io::catch_native_overflow(|| item.borrow().components.write_to_runtime(&mut writer, 249)).unwrap().unwrap_err();
    assert!(matches!(error, pz_entity::RuntimeError::BorrowedComponent { index: Some(1), kind: ComponentType::Durability }));
    assert_eq!(io::native_buffer_position(&grown).unwrap(), 3017);
    assert_eq!(io::native_buffer_i32_at(&grown, 1).unwrap(), 3006, "completed first block is patched");
    assert_eq!(io::native_buffer_i32_at(&grown, 3011).unwrap(), 0, "failing second block retains its placeholder");
    assert_eq!(first.borrow().owner_slot().unwrap().ptr_eq(&pz_entity::EntityOwner::from_ref(&item)), true);
    drop(second_guard);
    let mut retired = RetiredComponents::new();
    for kind in [ComponentType::Script, ComponentType::Durability] {
        crate::component_host::detach_component_for_transfer(&item, kind, &mut retired).unwrap();
    }
    crate::component_host::retire_components(retired);
}

#[test]
fn actual_component_container_save_and_load_preserve_data_and_distinct_owners() {
    let _restore = Restore::new();
    struct ComponentEnv<'a> { t: Rc<ItemTemplate>, codec: crate::component::EntityCodec<'a> }
    impl ItemEnv for ComponentEnv<'_> {
        fn template(&self, id: i16) -> Option<Rc<ItemTemplate>> { (id == 1).then(|| self.t.clone()) }
        fn components(&self) -> &dyn crate::component::ComponentCodec { &self.codec }
    }
    let t = Rc::new(template(ItemClass::Normal, "Durable"));
    let context = pz_entity::BasicContext::default();
    let env = ComponentEnv { t: t.clone(), codec: crate::component::EntityCodec { ctx: &context } };
    let item = actual(t, 1, 123);
    let component = live_component(&item, pz_entity::Component::Durability(pz_entity::components::basic::Durability {
        current_hit_points: 0.25, max_hit_points: 17.0, ..Default::default()
    }));
    let source = crate::shared::SharedContainer::default().into_ref();
    source.borrow_mut().items.push(item.clone());
    let mut writer = Writer::new();
    let saved = save_container_ref(&source, &mut writer, &env).unwrap();
    assert!(Rc::ptr_eq(&saved[0], &item));
    assert_eq!(item.borrow().id, 123, "comparison finally must restore the original id");
    assert!(component.borrow().owner_slot().unwrap().ptr_eq(&pz_entity::EntityOwner::from_ref(&item)));
    let target = crate::shared::SharedContainer::default().into_ref();
    let mut reader = crate::io::Reader::new(&writer.buf);
    let loaded = crate::shared_load::load_container_ref(&target, &mut reader, 249, &env).unwrap();
    assert_eq!(reader.pos, writer.buf.len());
    let loaded_item = loaded[0].as_ref().unwrap();
    assert!(!Rc::ptr_eq(loaded_item, &item));
    assert!(Rc::ptr_eq(loaded_item, &target.borrow().items[0]));
    assert_eq!(loaded_item.borrow().id, 123);
    let loaded_component = loaded_item.borrow().components.get_ref(ComponentType::Durability).unwrap().unwrap();
    assert!(!Rc::ptr_eq(&loaded_component, &component));
    {
        let body = loaded_component.borrow();
        assert!(body.owner_slot().unwrap().ptr_eq(&pz_entity::EntityOwner::from_ref(loaded_item)));
        assert_eq!(body.durability().unwrap().current_hit_points, 0.25);
        assert_eq!(body.durability().unwrap().max_hit_points, 17.0);
    }
    let mut retired = RetiredComponents::new();
    crate::component_host::detach_component_for_transfer(&item, ComponentType::Durability, &mut retired).unwrap();
    crate::component_host::detach_component_for_transfer(loaded_item, ComponentType::Durability, &mut retired).unwrap();
    crate::shared::try_set_container(loaded_item, None).unwrap();
    crate::component_host::retire_components(retired);
}
