use super::*;
use pz_kahlua::TableRef;

struct Restore {
    context: Option<DesignationContext>,
    observer: Option<designation::DesignationObserver>,
    statistics: Option<pz_core::pool_statistics::StatisticsObserver>,
}
impl Restore {
    fn new() -> Self {
        pz_inventory::component_host::drain_retired_components();
        let _ = pz_kahlua::gc::collect_tables();
        let _ = take_native_class_faults();
        Self {
            context: install_context(None),
            statistics: pz_core::pool_statistics::install_observer(None),
            observer: designation::install_designation_observer(Some(
                crate::component_gc::observe_designation,
            )),
        }
    }
}
impl Drop for Restore {
    fn drop(&mut self) {
        install_context(self.context.take());
        designation::install_designation_observer(self.observer);
        pz_core::pool_statistics::install_observer(self.statistics);
        pz_inventory::component_host::drain_retired_components();
        crate::component_gc::retry_pending();
        let _ = pz_kahlua::gc::collect_tables();
        let _ = take_native_class_faults();
    }
}
struct Host {
    calls: Rc<RefCell<Vec<&'static str>>>,
    next: i32,
}
impl DesignationHost for Host {
    fn rand_next(&mut self, bound: i32) -> HostResult<i32> {
        assert_eq!(bound, 9_999_999);
        self.calls.borrow_mut().push("rand");
        self.next += 1;
        Ok(self.next)
    }
    fn current_cell_present(&mut self) -> HostResult<bool> {
        self.calls.borrow_mut().push("cell");
        Ok(false)
    }
    fn corner_square(
        &mut self,
        _: designation::DesignationCorner<'_>,
    ) -> HostResult<Option<pz_world::SquareRef>> {
        panic!("actual null-cell branch must not query a square")
    }
    fn sync_zone(&mut self, zone: &DesignationZoneRef) -> HostResult<()> {
        assert!(zone.try_borrow_mut().is_ok());
        self.calls.borrow_mut().push("sync");
        Ok(())
    }
}
fn fixture() -> (
    Thread,
    DesignationRegistryRef,
    DesignationHostRef,
    Rc<RefCell<Vec<&'static str>>>,
) {
    let mut thread = Thread::new(TableRef::new());
    pz_kahlua::stdlib::install(&mut thread, None).unwrap();
    register(&mut thread);
    let registry = designation::new_registry();
    let calls = Rc::new(RefCell::new(Vec::new()));
    let host: DesignationHostRef = Rc::new(RefCell::new(Box::new(Host {
        calls: calls.clone(),
        next: 0,
    })));
    install_context(Some(DesignationContext::new(&registry, &host)));
    (thread, registry, host, calls)
}
// Explicit offline profile for independent query/reset/GC fixtures. It is
// never exposed as a Lua constructor or substituted for a Native failure.
fn seed_offline_zone(
    thread: &mut Thread,
    registry: &DesignationRegistryRef,
    name: &str,
    x: i32,
    y: i32,
    z: i32,
    w: i32,
    h: i32,
) -> DesignationZoneRef {
    let mut retired = RetiredComponents::new();
    let zone = designation::seed_animal_data_projection(
        registry,
        &pz_world::meta_save::DesignationZone {
            id: 700001.0,
            x,
            y,
            z,
            w,
            h,
            zone_type: "AnimalZone".into(),
            name: name.into(),
            hour_last_seen: 0,
        },
        &mut retired,
    )
    .unwrap();
    pz_inventory::component_host::retire_components(retired);
    thread.globals().set_str("zone", zone_value(&zone).unwrap());
    zone
}
fn call(thread: &mut Thread, source: &str) -> LuaResult<Vec<Value>> {
    let closure = pz_kahlua::stdlib::load_string(
        source,
        Some("actual designation"),
        thread.globals().clone(),
    )
    .unwrap();
    thread
        .pcall_ex(&closure, &[])
        .map_err(|(_, _, error)| error)
}
fn has_error(value: LuaResult<Vec<Value>>, class: &'static str) {
    assert!(
        matches!(value,Err(LuaError::Runtime{class:actual,..}) if actual==class),
        "{value:?}"
    );
}
fn held_list(thread: &mut Thread) -> Value {
    call(thread, "return DesignationZoneAnimal.getAllZones()").unwrap().remove(0)
}
fn zones_len(registry: &DesignationRegistryRef, animal: bool) -> usize {
    let body = registry.borrow();
    let list = if animal {
        body.animal_zones_slot()
    } else {
        body.all_zones_slot()
    }
    .unwrap();
    let count = list.borrow().len();
    count
}

#[test]
fn real_lua_queries_over_offline_fixture_and_native_base_constructors_preserve_identity() {
    let _restore = Restore::new();
    let (mut thread, registry, _host, calls) = fixture();
    seed_offline_zone(&mut thread, &registry, "Pasture", 3, 4, 2, 6, 4);
    let result=call(&mut thread,"return zone, DesignationZoneAnimal.getZone(4,5,2), DesignationZoneAnimal.getZone(4,5), DesignationZoneAnimal.getZoneById(zone:getId()), DesignationZoneAnimal.getZoneByName('Pasture'), zone:getX(),zone:getY(),zone:getW(),zone:getH(),DesignationZoneAnimal.getType()").unwrap();
    assert!(result[..5].iter().all(|value| value.raw_equals(&result[0])));
    assert_eq!(
        result[5..9].iter().map(Value::as_num).collect::<Vec<_>>(),
        vec![Some(3.0), Some(4.0), Some(6.0), Some(4.0)]
    );
    assert_eq!(result[9].as_str(), Some("AnimalZone"));
    let edges = call(&mut thread, "return DesignationZoneAnimal.getZoneF(3.1,7.9,2.99), DesignationZoneAnimal.getZoneF(2.99,5,2), DesignationZoneAnimal.getZoneF(4,5,1.99)").unwrap();
    assert!(edges[0].raw_equals(&result[0]) && edges[1].is_nil() && edges[2].is_nil());
    assert!(
        calls.borrow().is_empty(),
        "querying the offline fixture must not invent constructor host calls"
    );
    assert_eq!(
        (zones_len(&registry, false), zones_len(&registry, true)),
        (1, 1)
    );
    let result=call(&mut thread,"base=DesignationZone.addZone('AnimalZone','BaseOnly',30,40,2,35,45);return base,DesignationZone.getZone(31,41,2),DesignationZoneAnimal.getZone(31,41,2)").unwrap();
    assert!(result[0].raw_equals(&result[1]));
    assert!(result[2].is_nil());
    let Value::Object(base) = &result[0] else {
        panic!("base userdata")
    };
    assert_eq!(base.class_name(), BASE);
    assert_eq!(
        (zones_len(&registry, false), zones_len(&registry, true)),
        (2, 1)
    );
}

#[test]
fn unavailable_context_and_held_actual_bodies_never_become_missing_zone() {
    let _restore = Restore::new();
    let (mut thread, registry, host, calls) = fixture();
    {
        let _held = host.borrow_mut();
        assert!(call(&mut thread,"local z=DesignationZone.new();return z:getName(),z:getId(),DesignationZone.getZone(0,0,0)").is_ok());
    }
    assert!(calls.borrow().is_empty());
    {
        let _held = registry.borrow_mut();
        has_error(
            call(&mut thread, "return DesignationZoneAnimal.getZone(0,0,0)"),
            "pz.host.Borrowed",
        );
    }
    seed_offline_zone(&mut thread, &registry, "A", 0, 0, 0, 2, 2);
    let zone = designation::try_get_zone(&registry, 0, 0, 0)
        .unwrap()
        .unwrap();
    let value = zone_value(&zone).unwrap();
    {
        let _held = zone.borrow_mut();
        assert!(zone_value(&zone).unwrap().raw_equals(&value));
        has_error(call(&mut thread, "return zone:getX()"), "pz.host.Borrowed");
        has_error(
            call(&mut thread, "return DesignationZoneAnimal.getZone(0,0,0)"),
            "pz.host.Borrowed",
        );
        assert_eq!(
            call(&mut thread, "return DesignationZoneAnimal.getType()").unwrap()[0].as_str(),
            Some("AnimalZone")
        );
    }
    install_context(None);
    assert!(call(&mut thread, "DesignationZone.removeZone(nil,true)").is_ok());
    has_error(
        call(
            &mut thread,
            "return DesignationZoneAnimal.getZone(100,100,0)",
        ),
        "pz.host.Unsupported",
    );
    assert_eq!(
        call(&mut thread, "return zone:getName()").unwrap()[0].as_str(),
        Some("A")
    );
    has_error(
        call(&mut thread, "zone:setName(nil)"),
        "pz.host.Unsupported",
    );
    assert!(call(&mut thread, "return zone:getName()").unwrap()[0].is_nil());
}

#[test]
fn class_resets_preserve_real_list_allocations_and_retained_zone_without_cross_clearing() {
    let _restore = Restore::new();
    let (mut thread, registry, _host, _calls) = fixture();
    let all = registry.borrow().all_zones_slot().unwrap().clone();
    let animals = registry.borrow().animal_zones_slot().unwrap().clone();
    let seeded = seed_offline_zone(&mut thread, &registry, "Kept", 0, 0, 0, 4, 4);
    let original = zone_value(&seeded).unwrap();
    call(&mut thread, "DesignationZone.Reset()").unwrap();
    let result = call(
        &mut thread,
        "return DesignationZone.getZone(1,1,0),DesignationZoneAnimal.getZone(1,1,0)",
    )
    .unwrap();
    assert!(result[0].is_nil());
    assert!(result[1].raw_equals(&original));
    call(&mut thread, "DesignationZoneAnimal.Reset()").unwrap();
    assert!(call(&mut thread, "return DesignationZoneAnimal.getZone(1,1,0)").unwrap()[0].is_nil());
    assert_eq!(
        call(&mut thread, "return zone:getName()").unwrap()[0].as_str(),
        Some("Kept")
    );
    assert!(Rc::ptr_eq(
        &all,
        registry.borrow().all_zones_slot().unwrap()
    ));
    assert!(Rc::ptr_eq(
        &animals,
        registry.borrow().animal_zones_slot().unwrap()
    ));
    assert!(all.borrow().is_empty() && animals.borrow().is_empty());
}

#[test]
fn name_write_precedes_sync_host_failure_and_base_remove_preserves_subclass_membership() {
    let _restore = Restore::new();
    let (mut thread, registry, host, calls) = fixture();
    seed_offline_zone(&mut thread, &registry, "Before", 0, 0, 0, 4, 4);
    calls.borrow_mut().clear();
    {
        let _held = host.borrow_mut();
        has_error(
            call(&mut thread, "zone:setName('After')"),
            "pz.host.Borrowed",
        );
    }
    assert_eq!(
        call(&mut thread, "return zone:getName()").unwrap()[0].as_str(),
        Some("After")
    );
    assert!(calls.borrow().is_empty());
    call(
        &mut thread,
        "DesignationZone.removeZone('AnimalZone','After')",
    )
    .unwrap();
    assert_eq!(
        (zones_len(&registry, false), zones_len(&registry, true)),
        (0, 1)
    );
    assert_eq!(
        call(
            &mut thread,
            "return DesignationZoneAnimal.getZone(1,1,0):getName()"
        )
        .unwrap()[0]
            .as_str(),
        Some("After")
    );
    call(&mut thread, "DesignationZoneAnimal.removeZone(zone,false)").unwrap();
    assert_eq!(zones_len(&registry, true), 0);
    call(
        &mut thread,
        "temporary=DesignationZone.new('Generic','Held',20,20,0,21,21,false)",
    )
    .unwrap();
    let temporary = designation::try_get_base_zone(&registry, 20, 20, 0)
        .unwrap()
        .unwrap();
    {
        let _held = temporary.borrow_mut();
        assert!(call(&mut thread, "DesignationZone.removeZone(temporary,false)").is_ok());
    }
    assert_eq!(zones_len(&registry, false), 0);
}

#[test]
fn native_list_apis_report_missing_typed_backend_without_snapshot_or_fake_empty_value() {
    let _restore = Restore::new();
    let (mut thread, registry, _host, _calls) = fixture();
    seed_offline_zone(&mut thread, &registry, "A", 0, 0, 0, 2, 2);
    assert_eq!(
        call(&mut thread, "return DesignationZoneAnimal.getType()").unwrap()[0].as_str(),
        Some("AnimalZone")
    );
    let aliases = call(&mut thread, "return zone.getType,zone.addNewRoof").unwrap();
    assert!(
        aliases.iter().all(Value::is_nil),
        "Native exposer excludes static methods from instance index"
    );
    for source in [
        "return DesignationZoneAnimal.getAllZones():add(zone)",
        "return DesignationZone.allZones",
        "return DesignationZoneAnimal.designationAnimalZoneList",
        "return DesignationZone.lastUpdate",
    ] {
        has_error(call(&mut thread, source), "pz.host.Unsupported");
    }
    call(&mut thread, "DesignationZoneAnimal.addNewRoof(1,2,3)").unwrap();
    let connected = call(&mut thread, "return DesignationZoneAnimal.getAllDZones(nil, zone, nil)").unwrap();
    assert!(matches!(&connected[0], Value::Object(o)
        if o.as_any().downcast_ref::<crate::bind_java_util::JavaList>().is_some_and(|l| l.items.borrow().len() == 1)));
    let color = thread
        .globals()
        .get_str("DesignationZoneAnimal")
        .as_table()
        .unwrap()
        .get_str("ZONE_COLOR_R");
    let Value::Object(color) = color else {
        panic!("Native reflected float remains boxed")
    };
    assert_eq!(color.class_name(), "java.lang.Float");
    let color = (&*color as &dyn Any)
        .downcast_ref::<pz_kahlua::table::BoxedFloat>()
        .unwrap();
    assert_eq!(color.get().to_bits(), 0x3e4ccccd);
}

#[test]
fn conflicting_native_kind_metadata_remains_faulted_after_retry_and_rejects_cached_userdata() {
    let _restore = Restore::new();
    let (_thread, registry, _host, _calls) = fixture();
    let mut retired = RetiredComponents::new();
    let zone = designation::seed_animal_data_projection(
        &registry,
        &pz_world::meta_save::DesignationZone {
            id: 700001.0,
            x: 0,
            y: 0,
            z: 0,
            w: 2,
            h: 2,
            zone_type: "AnimalZone".into(),
            name: "Conflict".into(),
            hour_last_seen: 0,
        },
        &mut retired,
    )
    .unwrap();
    pz_inventory::component_host::retire_components(retired);
    let _canonical = zone_value(&zone).unwrap();
    crate::component_gc::observe_designation(designation::DesignationObserved::Zone(
        &zone,
        DesignationZoneKind::Base,
    ));
    has_error(
        zone_value(&zone).map(|value| vec![value]),
        "pz.host.InvalidState",
    );
    crate::component_gc::retry_pending();
    has_error(
        zone_value(&zone).map(|value| vec![value]),
        "pz.host.InvalidState",
    );
    let faults = take_native_class_faults();
    assert_eq!(faults.len(), 1);
    assert_eq!((faults[0].expected, faults[0].observed), (ANIMAL, BASE));
}

#[test]
fn real_lua_animal_constructor_publishes_real_counter_and_pool_before_null_cell_check_return() {
    let _restore = Restore::new();
    crate::component_gc::install_designation_observer();
    let (mut thread, registry, _host, calls) = fixture();
    let values = call(
        &mut thread,
        "return DesignationZoneAnimal.new('Partial',9,8,2,3,4,false)",
    )
    .unwrap();
    assert_eq!(&*calls.borrow(), &["rand", "cell"]);
    assert_eq!(
        (zones_len(&registry, false), zones_len(&registry, true)),
        (1, 1)
    );
    let zone = designation::try_get_base_zone(&registry, 4, 5, 2)
        .unwrap()
        .unwrap();
    {
        let body = zone.borrow();
        assert_eq!((body.x, body.y, body.w, body.h), (3, 4, 6, 4));
        assert!([
            &body.animals,
            &body.corpses,
            &body.troughs,
            &body.hutchs,
            &body.food_on_ground,
            &body.near_water_squares,
            &body.roof_areas
        ]
        .iter()
        .all(|list| list.is_some()));
        assert!(body.position3d_pool.is_some());
        assert_eq!(body.id, 100001.0);
    }
    let value = zone_value(&zone).unwrap();
    assert!(values[0].raw_equals(&value));
    let queried = call(
        &mut thread,
        "return DesignationZone.getZoneByName('Partial'),DesignationZoneAnimal.getZone(4,5,2)",
    )
    .unwrap();
    assert!(queried[0].raw_equals(&value) && queried[1].raw_equals(&value));
}

#[test]
fn all_zones_reads_the_actual_animal_list_and_by_type_builds_a_new_list() {
    let _restore = Restore::new();
    let (mut thread, registry, _host, _calls) = fixture();
    crate::bind_java_util::register(&mut thread);
    let empty = call(
        &mut thread,
        "local l = DesignationZoneAnimal.getAllZones()
         return l:size(), l:isEmpty(), l == DesignationZoneAnimal.getAllZones()",
    )
    .unwrap();
    assert_eq!(empty[0].as_num(), Some(0.0));
    assert!(empty[1].truthy() && empty[2].truthy());
    let Value::Object(list) = &held_list(&mut thread) else { panic!("list userdata") };
    assert!(crate::bind_globals::instance_of(&Value::Object(list.clone()), "ArrayList"));
    // A zone added after the list was handed out shows in the same list.
    let held = call(&mut thread, "held = DesignationZoneAnimal.getAllZones() return held").unwrap();
    seed_offline_zone(&mut thread, &registry, "Pasture", 3, 4, 0, 2, 2);
    let r = call(
        &mut thread,
        "return held:size(), held:get(0) == zone, held:contains(zone), held:indexOf(zone), held:contains('x'),
                pcall(held.get, held, 1)",
    )
    .unwrap();
    assert_eq!(r[0].as_num(), Some(1.0));
    assert!(r[1].truthy() && r[2].truthy() && !r[4].truthy() && !r[5].truthy());
    assert_eq!(r[3].as_num(), Some(0.0));
    assert!(held[0].raw_equals(&call(&mut thread, "return DesignationZoneAnimal.getAllZones()").unwrap()[0]));
    let r = call(
        &mut thread,
        "local a = DesignationZone.getAllZonesByType('AnimalZone')
         local b = DesignationZoneAnimal.getAllZonesByType('Other')
         return a:size(), a:get(0) == zone, b:size(), a == DesignationZone.getAllZonesByType('AnimalZone')",
    )
    .unwrap();
    assert_eq!(r[0].as_num(), Some(1.0));
    assert!(r[1].truthy());
    assert_eq!(r[2].as_num(), Some(0.0));
    assert!(!r[3].truthy(), "getAllZonesByType makes a new list each call");
}
