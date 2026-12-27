//! `java.util` collections as Lua sees them: `ArrayList`, `HashMap`,
//! `LinkedHashMap`, `HashSet`, their key/value/entry views and iterators.
//!
//! Elements are Lua values. Equality and hashing follow Java's boxed types
//! (`Double.equals`, `String.hashCode`, ...), and `HashMap`/`HashSet`
//! iterate in Java's bucket order (`hash ^ hash >>> 16` masked by the table
//! capacity, insertion order within a bucket), so Lua code walking a map
//! sees keys in the same order as in the original. Reference-typed keys
//! (tables, objects) use identity, whose hash is arbitrary in Java too.
//! Views (`keySet`, `values`, `entrySet`) are snapshots.
//!
//! # Live collections
//!
//! Where the original returns a collection an engine object owns (a
//! definition's `getGrantedRecipes()`, a trait's `getXpBoosts()`), the list
//! or map is [`JavaList::live`]/[`JavaMap::live`]: every call first reloads
//! the elements from the owner, and a mutation writes the whole collection
//! back through the owner's writer. Owners without a writer reject
//! mutations with `UnsupportedOperationException` (a limitation of the port:
//! the original's collections are mutable). A live map iterates in the
//! owner's order, which the owner documents.
//!
//! Boxed `Integer`s ([`JavaInteger`]) can sit in a collection (the original's
//! `HashMap<Perk, Integer>`); Kahlua converts them to Lua numbers when a
//! collection method returns one, while `transformIntoKahluaTable` copies
//! them raw, so Lua reads those with `intValue()`.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use indexmap::IndexMap;
use pz_kahlua::value::LuaObject;
use pz_kahlua::{LuaError, LuaResult, NativeCall, Thread, Value};

use crate::expose::{expose_class, int_arg, this};

pub const ARRAY_LIST: &str = "java.util.ArrayList";
pub const HASH_MAP: &str = "java.util.HashMap";
pub const LINKED_HASH_MAP: &str = "java.util.LinkedHashMap";
pub const HASH_SET: &str = "java.util.HashSet";
pub const ITERATOR: &str = "java.util.Iterator";
pub const ENTRY: &str = "java.util.Map$Entry";
pub const INTEGER: &str = "java.lang.Integer";

// ---- Java value semantics ---------------------------------------------------

/// A hashable stand-in for a key with Java `equals` semantics.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Null,
    Bool(bool),
    /// `Double.doubleToLongBits`: NaNs are one value, `-0.0 != 0.0`.
    Num(u64),
    Str(Rc<str>),
    /// A boxed `Integer` (equal to Integers of the same value only).
    Int(i32),
    Ref(&'static str, usize),
}

fn key_of(v: &Value) -> Key {
    match v {
        Value::Nil => Key::Null,
        Value::Bool(b) => Key::Bool(*b),
        Value::Num(n) => Key::Num(if n.is_nan() {
            0x7ff8_0000_0000_0000
        } else {
            n.to_bits()
        }),
        Value::Str(s) => Key::Str(s.clone()),
        Value::Object(o) if o.as_any().is::<JavaInteger>() => Key::Int(o.as_any().downcast_ref::<JavaInteger>().unwrap().0),
        other => Key::Ref(other.type_name(), other.ptr_id()),
    }
}

/// `Object.equals` between two boxed Lua values.
pub fn java_equals(a: &Value, b: &Value) -> bool {
    key_of(a) == key_of(b)
}

/// `Object.hashCode`.
fn java_hash(k: &Key) -> i32 {
    match k {
        Key::Null => 0,
        Key::Bool(b) => {
            if *b {
                1231
            } else {
                1237
            }
        }
        Key::Num(bits) => (*bits ^ (*bits >> 32)) as i32,
        Key::Int(i) => *i,
        Key::Str(s) => s.encode_utf16().fold(0i32, |h, c| h.wrapping_mul(31).wrapping_add(i32::from(c))),
        Key::Ref(_, p) => (*p as u64 ^ (*p as u64 >> 32)) as i32,
    }
}

/// `String.valueOf(o)` for collection `toString`.
fn java_to_string(v: &Value) -> String {
    match v {
        Value::Nil => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => pz_kahlua::number::java_double_to_string(*n),
        Value::Str(s) => s.to_string(),
        Value::Object(o) => o.to_lua_string(),
        other => format!(
            "{}@{:x}",
            pz_kahlua::stdlib::java_class_name(other),
            other.ptr_id()
        ),
    }
}

fn index_error(i: i32, len: usize) -> LuaError {
    LuaError::Runtime {
        message: format!("Index {i} out of bounds for length {len}"),
        class: "java.lang.IndexOutOfBoundsException",
    }
}

fn no_such_element() -> LuaError {
    LuaError::Runtime {
        message: "No such element".into(),
        class: "java.util.NoSuchElementException",
    }
}

fn unsupported() -> LuaError {
    LuaError::Runtime { message: String::new(), class: "java.lang.UnsupportedOperationException" }
}

/// `ClassCastException` for a live collection's writer given an element of
/// the wrong type.
pub fn class_cast(v: &Value, to: &str) -> LuaError {
    LuaError::Runtime {
        message: format!("class {} cannot be cast to class {to}", pz_kahlua::stdlib::java_class_name(v)),
        class: "java.lang.ClassCastException",
    }
}

/// Kahlua's conversion of a returned boxed number (`Integer` -> `Double`).
pub fn to_lua_number(v: Value) -> Value {
    match &v {
        Value::Object(o) => match o.as_any().downcast_ref::<JavaInteger>() {
            Some(i) => Value::Num(f64::from(i.0)),
            None => v,
        },
        _ => v,
    }
}

// ---- objects ------------------------------------------------------------------

type ListRead = Box<dyn Fn() -> Vec<Value>>;
/// Stores a live list's elements back in its owner.
pub type ListWrite = Box<dyn Fn(Vec<Value>) -> LuaResult<()>>;
type MapRead = Box<dyn Fn() -> Vec<(Value, Value)>>;
/// Stores a live map's entries (in iteration order) back in its owner.
pub type MapWrite = Box<dyn Fn(Vec<(Value, Value)>) -> LuaResult<()>>;

/// Where a live collection's elements come from and go to.
struct Live<R, W> {
    read: R,
    write: Option<W>,
}

/// `java.util.ArrayList`. `items` is the list itself, or for a live list
/// the elements as last loaded from the owner.
pub struct JavaList {
    pub items: RefCell<Vec<Value>>,
    live: Option<Live<ListRead, ListWrite>>,
    transient_snapshot: bool,
    snapshot_depth: Cell<usize>,
}

/// `java.util.HashMap` / `LinkedHashMap` (and, without values, `HashSet`).
pub struct JavaMap {
    class: &'static str,
    linked: bool,
    entries: RefCell<IndexMap<Key, (Value, Value)>>,
    /// Table capacity; 0 until the first insertion allocates it.
    capacity: Cell<usize>,
    initial: usize,
    live: Option<Live<MapRead, MapWrite>>,
    transient_snapshot: bool,
    snapshot_depth: Cell<usize>,
}

/// A queue live view only borrows a mirror while a collection operation
/// runs. Nested operations share that mirror until the outer commit ends.
enum SnapshotScope<'a> { List(&'a JavaList), Map(&'a JavaMap) }

impl Drop for SnapshotScope<'_> {
    fn drop(&mut self) {
        match self {
            Self::List(list) if list.transient_snapshot => {
                list.snapshot_depth.set(list.snapshot_depth.get() - 1);
                if list.snapshot_depth.get() == 0 {
                    // A caller can hold the public mirror's Ref across a
                    // failed refresh. Never double-panic during unwinding;
                    // that externally borrowed mirror retires next scope.
                    let retired = match list.items.try_borrow_mut() {
                        Ok(mut items) => std::mem::take(&mut *items),
                        Err(_) => return,
                    };
                    drop(retired);
                }
            }
            Self::Map(map) if map.transient_snapshot => {
                map.snapshot_depth.set(map.snapshot_depth.get() - 1);
                if map.snapshot_depth.get() == 0 {
                    let retired = match map.entries.try_borrow_mut() {
                        Ok(mut entries) => std::mem::take(&mut *entries),
                        Err(_) => return,
                    };
                    drop(retired);
                }
            }
            _ => {}
        }
    }
}

/// `java.lang.Integer`: a boxed int that reaches Lua without Kahlua's
/// number conversion (see the module docs).
pub struct JavaInteger(pub i32);

/// `java.util.Iterator` over a snapshot.
pub struct JavaIterator {
    items: Vec<Value>,
    pos: Cell<usize>,
}

/// `java.util.Map$Entry`.
pub struct JavaEntry {
    pub key: Value,
    pub value: RefCell<Value>,
}

macro_rules! lua_object {
    ($t:ty, $self:ident => $class:expr, $supers:expr) => {
        impl LuaObject for $t {
            fn class_name(&$self) -> &str {
                $class
            }
            fn to_lua_string(&$self) -> String {
                $self.java_string()
            }
            fn as_any(&self) -> &dyn Any {
                self
            }
            fn super_classes(&self) -> &[&'static str] {
                $supers
            }
        }
    };
}

lua_object!(JavaList, self => ARRAY_LIST, &["java.util.AbstractList", "java.util.List", "java.util.Collection"]);
lua_object!(JavaMap, self => self.class, &[HASH_MAP, "java.util.AbstractMap", "java.util.Map"]);
lua_object!(JavaIterator, self => ITERATOR, &[]);
lua_object!(JavaEntry, self => ENTRY, &[]);

impl LuaObject for JavaInteger {
    fn class_name(&self) -> &str {
        INTEGER
    }
    fn to_lua_string(&self) -> String {
        self.0.to_string()
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn super_classes(&self) -> &[&'static str] {
        &["java.lang.Number"]
    }
}

/// A boxed `Integer`.
pub fn integer_value(i: i32) -> Value {
    Value::Object(Rc::new(JavaInteger(i)))
}

impl JavaList {
    pub fn new(items: Vec<Value>) -> Self {
        JavaList { items: RefCell::new(items), live: None, transient_snapshot: false, snapshot_depth: Cell::new(0) }
    }

    /// A live view of an owner's list; `write` stores a mutated list back
    /// (`None`: mutations throw `UnsupportedOperationException`).
    pub fn live(
        read: impl Fn() -> Vec<Value> + 'static,
        write: Option<ListWrite>,
    ) -> Self {
        JavaList { live: Some(Live { read: Box::new(read), write }), ..Self::new(Vec::new()) }
    }

    /// Opt a live queue view into operation-scoped mirrors. Ordinary live
    /// adapters retain their existing buffered API behavior.
    pub fn with_transient_snapshots(mut self) -> Self {
        assert!(self.live.is_some());
        self.transient_snapshot = true;
        self
    }

    fn snapshot_scope(&self) -> SnapshotScope<'_> {
        let refresh = !self.transient_snapshot || self.snapshot_depth.get() == 0;
        if self.transient_snapshot { self.snapshot_depth.set(self.snapshot_depth.get() + 1); }
        let scope = SnapshotScope::List(self);
        if refresh { self.refresh(); }
        scope
    }

    /// Reload a live list from its owner.
    fn refresh(&self) {
        if let Some(l) = &self.live {
            let v = (l.read)();
            *self.items.borrow_mut() = v;
        }
    }

    /// The current elements.
    pub fn snapshot(&self) -> Vec<Value> {
        let _scope = self.snapshot_scope();
        let values = self.items.borrow().clone();
        values
    }

    /// `add(v)` from the engine (a result list passed in from Lua).
    pub fn push(&self, v: Value) -> LuaResult<()> {
        self.check_writable()?;
        let _scope = self.snapshot_scope();
        self.items.borrow_mut().push(v);
        self.commit()
    }

    /// `size()`.
    pub fn len(&self) -> usize {
        let _scope = self.snapshot_scope();
        let len = self.items.borrow().len();
        len
    }

    /// `isEmpty()`.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn check_writable(&self) -> LuaResult<()> {
        match &self.live {
            Some(Live { write: None, .. }) => Err(unsupported()),
            _ => Ok(()),
        }
    }

    /// Store a live list's mutated elements back in its owner.
    fn commit(&self) -> LuaResult<()> {
        if let Some(Live { write: Some(w), .. }) = &self.live {
            let v = self.items.borrow().clone();
            w(v)?;
        }
        Ok(())
    }

    fn java_string(&self) -> String {
        let _scope = self.snapshot_scope();
        let parts: Vec<String> = self.items.borrow().iter().map(java_to_string).collect();
        format!("[{}]", parts.join(", "))
    }
}

/// `HashMap.tableSizeFor`.
fn table_size_for(cap: usize) -> usize {
    cap.max(1).next_power_of_two().min(1 << 30)
}

impl JavaMap {
    fn with_class(class: &'static str, initial_capacity: usize) -> Self {
        JavaMap {
            class,
            linked: class == LINKED_HASH_MAP,
            entries: RefCell::new(IndexMap::new()),
            capacity: Cell::new(0),
            initial: table_size_for(initial_capacity),
            live: None,
            transient_snapshot: false,
            snapshot_depth: Cell::new(0),
        }
    }

    /// A live view of an owner's `HashMap`: `read` lists the entries in the
    /// owner's iteration order; `write` stores a mutated map back (`None`:
    /// mutations throw `UnsupportedOperationException`).
    pub fn live(
        read: impl Fn() -> Vec<(Value, Value)> + 'static,
        write: Option<MapWrite>,
    ) -> Self {
        JavaMap { live: Some(Live { read: Box::new(read), write }), ..Self::with_class(HASH_MAP, 16) }
    }

    /// A live `HashSet`, whose keys are the owner's actual elements.
    pub fn live_set(
        read: impl Fn() -> Vec<Value> + 'static,
        write: Option<ListWrite>,
    ) -> Self {
        let read = Box::new(move || read().into_iter().map(|v| (v, Value::Nil)).collect());
        let write = write.map(|write| Box::new(move |entries: Vec<(Value, Value)>| {
            write(entries.into_iter().map(|(key, _)| key).collect())
        }) as MapWrite);
        JavaMap { live: Some(Live { read, write }), ..Self::with_class(HASH_SET, 16) }
    }

    /// See `JavaList::with_transient_snapshots`.
    pub fn with_transient_snapshots(mut self) -> Self {
        assert!(self.live.is_some());
        self.transient_snapshot = true;
        self
    }

    fn snapshot_scope(&self) -> SnapshotScope<'_> {
        let refresh = !self.transient_snapshot || self.snapshot_depth.get() == 0;
        if self.transient_snapshot { self.snapshot_depth.set(self.snapshot_depth.get() + 1); }
        let scope = SnapshotScope::Map(self);
        if refresh { self.refresh(); }
        scope
    }

    /// Reload a live map from its owner.
    fn refresh(&self) {
        if let Some(l) = &self.live {
            let src = (l.read)();
            self.entries.borrow_mut().clear();
            self.capacity.set(0);
            for (k, v) in src {
                self.put(k, v);
            }
        }
    }

    fn check_writable(&self) -> LuaResult<()> {
        match &self.live {
            Some(Live { write: None, .. }) => Err(unsupported()),
            _ => Ok(()),
        }
    }

    /// Store a live map's mutated entries back in its owner.
    fn commit(&self) -> LuaResult<()> {
        if let Some(Live { write: Some(w), .. }) = &self.live {
            let v = self.entries.borrow().values().cloned().collect();
            w(v)?;
        }
        Ok(())
    }

    pub fn hash_map() -> Self {
        Self::with_class(HASH_MAP, 16)
    }

    pub fn linked_hash_map() -> Self {
        Self::with_class(LINKED_HASH_MAP, 16)
    }

    pub fn hash_set() -> Self {
        Self::with_class(HASH_SET, 16)
    }

    fn is_set(&self) -> bool {
        self.class == HASH_SET
    }

    /// `put`; returns the previous value.
    pub fn put(&self, k: Value, v: Value) -> Value {
        let key = key_of(&k);
        let mut e = self.entries.borrow_mut();
        if let Some(slot) = e.get_mut(&key) {
            return std::mem::replace(&mut slot.1, v);
        }
        e.insert(key, (k, v));
        if self.capacity.get() == 0 {
            self.capacity.set(self.initial);
        }
        // `++size > threshold` doubles the table.
        while e.len() > self.capacity.get() * 3 / 4 && self.capacity.get() < 1 << 30 {
            self.capacity.set(self.capacity.get() * 2);
        }
        Value::Nil
    }

    pub fn get(&self, k: &Value) -> Value {
        self.entries
            .borrow()
            .get(&key_of(k))
            .map(|e| e.1.clone())
            .unwrap_or_default()
    }

    pub fn remove(&self, k: &Value) -> Option<Value> {
        self.entries
            .borrow_mut()
            .shift_remove(&key_of(k))
            .map(|e| e.1)
    }

    pub fn contains_key(&self, k: &Value) -> bool {
        self.entries.borrow().contains_key(&key_of(k))
    }

    pub fn len(&self) -> usize {
        self.entries.borrow().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Entries in Java iteration order (a live map's in its owner's).
    pub fn ordered(&self) -> Vec<(Value, Value)> {
        let _scope = self.snapshot_scope();
        let e = self.entries.borrow();
        let mut v: Vec<(Value, Value)> = e.values().cloned().collect();
        if !self.linked && self.live.is_none() {
            let mask = self.capacity.get().max(1) - 1;
            let mut idx: Vec<(usize, usize)> = e
                .keys()
                .enumerate()
                .map(|(i, k)| {
                    let h = java_hash(k);
                    ((h ^ ((h as u32) >> 16) as i32) as u32 as usize & mask, i)
                })
                .collect();
            idx.sort_by_key(|&(bucket, i)| (bucket, i));
            v = idx.into_iter().map(|(_, i)| v[i].clone()).collect();
        }
        v
    }

    fn java_string(&self) -> String {
        let parts: Vec<String> = self
            .ordered()
            .iter()
            .map(|(k, v)| {
                if self.is_set() {
                    java_to_string(k)
                } else {
                    format!("{}={}", java_to_string(k), java_to_string(v))
                }
            })
            .collect();
        if self.is_set() {
            format!("[{}]", parts.join(", "))
        } else {
            format!("{{{}}}", parts.join(", "))
        }
    }
}

impl JavaIterator {
    fn java_string(&self) -> String {
        format!("{ITERATOR}@{:x}", self as *const Self as usize)
    }
}

impl JavaEntry {
    fn java_string(&self) -> String {
        format!(
            "{}={}",
            java_to_string(&self.key),
            java_to_string(&self.value.borrow())
        )
    }
}

/// A new Lua `ArrayList` holding `items`.
pub fn list_value(items: Vec<Value>) -> Value {
    Value::Object(Rc::new(JavaList::new(items)))
}

fn iterator_value(items: Vec<Value>) -> Value {
    Value::Object(Rc::new(JavaIterator {
        items,
        pos: Cell::new(0),
    }))
}

fn entry_value(key: Value, value: Value) -> Value {
    Value::Object(Rc::new(JavaEntry { key, value: RefCell::new(value) }))
}

// ---- bindings -------------------------------------------------------------------

fn list<R>(c: &NativeCall<'_>, f: impl FnOnce(&JavaList) -> R) -> LuaResult<R> {
    let o = this::<JavaList>(c)?;
    let l = o.as_any().downcast_ref::<JavaList>().unwrap();
    let _scope = l.snapshot_scope();
    Ok(f(l))
}

/// A mutating call: a live list is reloaded first and written back after.
fn list_mut<R>(c: &NativeCall<'_>, f: impl FnOnce(&JavaList) -> R) -> LuaResult<R> {
    let o = this::<JavaList>(c)?;
    let l = o.as_any().downcast_ref::<JavaList>().unwrap();
    l.check_writable()?;
    let _scope = l.snapshot_scope();
    let r = f(l);
    l.commit()?;
    Ok(r)
}

fn map_obj(c: &NativeCall<'_>) -> LuaResult<Rc<dyn LuaObject>> {
    match c.arg(0) {
        Value::Object(o) if o.as_any().is::<JavaMap>() => Ok(o),
        other => Err(LuaError::runtime(format!("Expected a map or set but got {}", pz_kahlua::stdlib::java_class_name(&other)))),
    }
}

fn map<R>(c: &NativeCall<'_>, f: impl FnOnce(&JavaMap) -> R) -> LuaResult<R> {
    let o = map_obj(c)?;
    let m = o.as_any().downcast_ref::<JavaMap>().unwrap();
    let _scope = m.snapshot_scope();
    Ok(f(m))
}

/// A mutating call, like [`list_mut`].
fn map_mut<R>(c: &NativeCall<'_>, f: impl FnOnce(&JavaMap) -> R) -> LuaResult<R> {
    let o = map_obj(c)?;
    let m = o.as_any().downcast_ref::<JavaMap>().unwrap();
    m.check_writable()?;
    let _scope = m.snapshot_scope();
    let r = f(m);
    m.commit()?;
    Ok(r)
}

/// Items of any collection argument (for `addAll` and copy constructors).
fn collection_items(v: &Value) -> Option<Vec<Value>> {
    let Value::Object(o) = v else { return None };
    if let Some(l) = o.as_any().downcast_ref::<JavaList>() {
        return Some(l.snapshot());
    }
    o.as_any()
        .downcast_ref::<JavaMap>()
        .filter(|m| m.is_set())
        .map(|m| m.ordered().into_iter().map(|e| e.0).collect())
}

fn checked_index(c: &NativeCall<'_>, arg: usize, len: usize, inclusive: bool) -> LuaResult<usize> {
    let i = int_arg(c, arg);
    let max = if inclusive {
        len
    } else {
        len.saturating_sub(1)
    };
    if i < 0 || i as usize > max || (!inclusive && len == 0) {
        return Err(index_error(i, len));
    }
    Ok(i as usize)
}

pub fn register(thread: &mut Thread) {
    register_integer(thread);
    register_list(thread);
    register_maps(thread);
    register_set(thread);
    register_views(thread);
    walk::register(thread);
    // `LuaManager.GlobalObject.transformIntoKahluaTable(HashMap)`: the
    // entries in iteration order, values raw (boxed Integers stay boxed).
    crate::expose::global(thread, "transformIntoKahluaTable", |c| {
        let entries = map(c, JavaMap::ordered)?;
        let t = pz_kahlua::TableRef::new();
        for (k, v) in entries {
            t.rawset(k, v);
        }
        Ok(c.push(t))
    });
}

pub(crate) fn register_list(thread: &mut Thread) {
    let b = expose_class(thread, ARRAY_LIST, None);
    b.ctor(|c| {
        // `new ArrayList()`, `new ArrayList(int)`, `new ArrayList(Collection)`.
        let items = collection_items(&c.arg(0)).unwrap_or_default();
        Ok(c.push(list_value(items)))
    });
    b.method("size", |c| {
        let n = list(c, |l| l.items.borrow().len() as f64)?;
        Ok(c.push(n))
    });
    b.method("isEmpty", |c| {
        let n = list(c, |l| l.items.borrow().is_empty())?;
        Ok(c.push(n))
    });
    b.method("get", |c| {
        let len = list(c, |l| l.items.borrow().len())?;
        let i = checked_index(c, 1, len, false)?;
        let v = list(c, |l| l.items.borrow()[i].clone())?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("set", |c| {
        let len = list(c, |l| l.items.borrow().len())?;
        let i = checked_index(c, 1, len, false)?;
        let v = c.arg(2);
        let old = list_mut(c, |l| std::mem::replace(&mut l.items.borrow_mut()[i], v))?;
        Ok(c.push(to_lua_number(old)))
    });
    b.method("add", |c| {
        if c.nargs() >= 3 {
            let len = list(c, |l| l.items.borrow().len())?;
            let i = checked_index(c, 1, len, true)?;
            let v = c.arg(2);
            list_mut(c, |l| l.items.borrow_mut().insert(i, v))?;
            return Ok(0);
        }
        let v = c.arg(1);
        list_mut(c, |l| l.items.borrow_mut().push(v))?;
        Ok(c.push(true))
    });
    b.method("addAll", |c| {
        let (at, src) = if c.nargs() >= 3 {
            (Some(int_arg(c, 1)), c.arg(2))
        } else {
            (None, c.arg(1))
        };
        let items = collection_items(&src)
            .ok_or_else(|| LuaError::runtime("addAll expects a collection"))?;
        let changed = !items.is_empty();
        let len = list(c, |l| l.items.borrow().len())?;
        if let Some(i) = at {
            if i < 0 || i as usize > len {
                return Err(index_error(i, len));
            }
            list_mut(c, |l| {
                let mut v = l.items.borrow_mut();
                let tail = v.split_off(i as usize);
                v.extend(items);
                v.extend(tail);
            })?;
        } else {
            list_mut(c, |l| l.items.borrow_mut().extend(items))?;
        }
        Ok(c.push(changed))
    });
    b.method("remove", |c| {
        // Kahlua passes Lua numbers to `remove(int)`.
        if let Value::Num(_) = c.arg(1) {
            let len = list(c, |l| l.items.borrow().len())?;
            let i = checked_index(c, 1, len, false)?;
            let v = list_mut(c, |l| l.items.borrow_mut().remove(i))?;
            return Ok(c.push(to_lua_number(v)));
        }
        let target = c.arg(1);
        let removed = list_mut(c, |l| {
            let mut v = l.items.borrow_mut();
            match v.iter().position(|x| java_equals(x, &target)) {
                Some(i) => {
                    v.remove(i);
                    true
                }
                None => false,
            }
        })?;
        Ok(c.push(removed))
    });
    b.method("contains", |c| {
        let t = c.arg(1);
        let r = list(c, |l| l.items.borrow().iter().any(|x| java_equals(x, &t)))?;
        Ok(c.push(r))
    });
    b.method("indexOf", |c| {
        let t = c.arg(1);
        let r = list(c, |l| {
            l.items
                .borrow()
                .iter()
                .position(|x| java_equals(x, &t))
                .map_or(-1.0, |i| i as f64)
        })?;
        Ok(c.push(r))
    });
    b.method("lastIndexOf", |c| {
        let t = c.arg(1);
        let r = list(c, |l| {
            l.items
                .borrow()
                .iter()
                .rposition(|x| java_equals(x, &t))
                .map_or(-1.0, |i| i as f64)
        })?;
        Ok(c.push(r))
    });
    b.method("clear", |c| {
        list_mut(c, |l| l.items.borrow_mut().clear())?;
        Ok(0)
    });
    b.method("getFirst", |c| {
        let v = list(c, |l| l.items.borrow().first().cloned())?.ok_or_else(no_such_element)?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("getLast", |c| {
        let v = list(c, |l| l.items.borrow().last().cloned())?.ok_or_else(no_such_element)?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("addFirst", |c| {
        let v = c.arg(1);
        list_mut(c, |l| l.items.borrow_mut().insert(0, v))?;
        Ok(0)
    });
    b.method("addLast", |c| {
        let v = c.arg(1);
        list_mut(c, |l| l.items.borrow_mut().push(v))?;
        Ok(0)
    });
    b.method("clone", |c| {
        let items = list(c, |l| l.items.borrow().clone())?;
        Ok(c.push(list_value(items)))
    });
    b.method("reversed", |c| {
        let items = list(c, |l| l.items.borrow().iter().rev().cloned().collect())?;
        Ok(c.push(list_value(items)))
    });
    b.method("subList", |c| {
        let (from, to) = (int_arg(c, 1), int_arg(c, 2));
        let len = list(c, |l| l.items.borrow().len())?;
        if from < 0 || to as usize > len || from > to {
            return Err(index_error(if from < 0 || from > to { from } else { to }, len));
        }
        let items = list(c, |l| l.items.borrow()[from as usize..to as usize].to_vec())?;
        Ok(c.push(list_value(items)))
    });
    b.method("toArray", |c| {
        let items = list(c, |l| l.items.borrow().clone())?;
        let t = pz_kahlua::TableRef::new();
        for (i, v) in items.into_iter().enumerate() {
            t.set_int(i as i64 + 1, to_lua_number(v));
        }
        Ok(c.push(t))
    });
    b.method("containsAll", |c| {
        let of = collection_items(&c.arg(1)).ok_or_else(|| LuaError::runtime("containsAll expects a collection"))?;
        let r = list(c, |l| of.iter().all(|t| l.items.borrow().iter().any(|x| java_equals(x, t))))?;
        Ok(c.push(r))
    });
    for (name, keep) in [("removeAll", false), ("retainAll", true)] {
        b.method(name, move |c| {
            let of = collection_items(&c.arg(1)).ok_or_else(|| LuaError::runtime(format!("{name} expects a collection")))?;
            let changed = list_mut(c, |l| {
                let mut items = l.items.borrow_mut();
                let before = items.len();
                items.retain(|x| of.iter().any(|t| java_equals(x, t)) == keep);
                items.len() != before
            })?;
            Ok(c.push(changed))
        });
    }
    b.method("removeFirst", |c| {
        let v = list_mut(c, |l| {
            let mut v = l.items.borrow_mut();
            (!v.is_empty()).then(|| v.remove(0))
        })?
        .ok_or_else(no_such_element)?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("removeLast", |c| {
        let v = list_mut(c, |l| l.items.borrow_mut().pop())?.ok_or_else(no_such_element)?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("iterator", |c| {
        let items = list(c, |l| l.items.borrow().clone())?;
        Ok(c.push(iterator_value(items)))
    });
    b.method("toString", |c| {
        let s = list(c, |l| l.java_string())?;
        Ok(c.push(Value::str(&s)))
    });
}

fn register_map_methods(b: &crate::expose::ClassBuilder) {
    b.method("put", |c| {
        let (k, v) = (c.arg(1), c.arg(2));
        let old = map_mut(c, |m| m.put(k, v))?;
        Ok(c.push(to_lua_number(old)))
    });
    b.method("get", |c| {
        let k = c.arg(1);
        let v = map(c, |m| m.get(&k))?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("getOrDefault", |c| {
        let (k, d) = (c.arg(1), c.arg(2));
        let v = map(c, |m| if m.contains_key(&k) { m.get(&k) } else { d })?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("putIfAbsent", |c| {
        let (k, v) = (c.arg(1), c.arg(2));
        let old = map_mut(c, |m| {
            let cur = m.get(&k);
            if cur.is_nil() {
                m.put(k, v);
            }
            cur
        })?;
        Ok(c.push(to_lua_number(old)))
    });
    b.method("putAll", |c| {
        let Value::Object(from) = c.arg(1) else { return Err(LuaError::runtime("putAll expects a map")) };
        let from = from.as_any().downcast_ref::<JavaMap>().ok_or_else(|| LuaError::runtime("putAll expects a map"))?.ordered();
        map_mut(c, |m| from.into_iter().for_each(|(k, v)| {
            m.put(k, v);
        }))?;
        Ok(0)
    });
    b.method("replace", |c| {
        let (k, v) = (c.arg(1), c.arg(2));
        let old = map_mut(c, |m| if m.contains_key(&k) { m.put(k, v) } else { Value::Nil })?;
        Ok(c.push(to_lua_number(old)))
    });
    b.method("remove", |c| {
        let k = c.arg(1);
        let v = map_mut(c, |m| m.remove(&k).unwrap_or_default())?;
        Ok(c.push(to_lua_number(v)))
    });
    b.method("containsKey", |c| {
        let k = c.arg(1);
        let r = map(c, |m| m.contains_key(&k))?;
        Ok(c.push(r))
    });
    b.method("containsValue", |c| {
        let v = c.arg(1);
        let r = map(c, |m| {
            m.entries.borrow().values().any(|e| java_equals(&e.1, &v))
        })?;
        Ok(c.push(r))
    });
    b.method("keySet", |c| {
        let keys = map(c, |m| {
            m.ordered().into_iter().map(|e| e.0).collect::<Vec<_>>()
        })?;
        let set = JavaMap::hash_set();
        // A snapshot that keeps the map's order.
        let set = JavaMap {
            linked: true,
            ..set
        };
        for k in keys {
            set.put(k, Value::Nil);
        }
        Ok(c.push(Value::Object(Rc::new(set))))
    });
    b.method("values", |c| {
        let vals = map(c, |m| m.ordered().into_iter().map(|e| e.1).collect())?;
        Ok(c.push(list_value(vals)))
    });
    b.method("entrySet", |c| {
        let entries: Vec<Value> = map(c, |m| {
            m.ordered()
                .into_iter()
                .map(|(k, v)| entry_value(k, v))
                .collect()
        })?;
        Ok(c.push(list_value(entries)))
    });
    b.method("size", |c| {
        let n = map(c, |m| m.len() as f64)?;
        Ok(c.push(n))
    });
    b.method("isEmpty", |c| {
        let n = map(c, JavaMap::is_empty)?;
        Ok(c.push(n))
    });
    b.method("clear", |c| {
        map_mut(c, |m| m.entries.borrow_mut().clear())?;
        Ok(0)
    });
    b.method("toString", |c| {
        let s = map(c, |m| m.java_string())?;
        Ok(c.push(Value::str(&s)))
    });
}

/// `new HashMap(n)`'s capacity argument; collections are copied.
fn map_ctor(c: &mut NativeCall<'_>, class: &'static str) -> LuaResult<usize> {
    let m = match c.arg(0) {
        Value::Num(n) => JavaMap::with_class(class, n as usize),
        Value::Object(o) if o.as_any().is::<JavaMap>() => {
            let src = o.as_any().downcast_ref::<JavaMap>().unwrap();
            let m = JavaMap::with_class(class, ((src.len() as f64 / 0.75) as usize + 1).max(16));
            for (k, v) in src.ordered() {
                m.put(k, v);
            }
            m
        }
        _ => JavaMap::with_class(class, 16),
    };
    Ok(c.push(Value::Object(Rc::new(m))))
}

/// `HashMap.newHashMap(numMappings)`: capacity `ceil(n / 0.75)`.
fn sized_ctor(c: &mut NativeCall<'_>, class: &'static str) -> LuaResult<usize> {
    let n = int_arg(c, 0).max(0) as f64;
    let m = JavaMap::with_class(class, (n / 0.75).ceil() as usize);
    Ok(c.push(Value::Object(Rc::new(m))))
}

fn register_maps(thread: &mut Thread) {
    let b = expose_class(thread, HASH_MAP, None);
    b.ctor(|c| map_ctor(c, HASH_MAP));
    b.static_fn("newHashMap", |c| sized_ctor(c, HASH_MAP));
    register_map_methods(&b);
    let b = expose_class(thread, LINKED_HASH_MAP, Some(HASH_MAP));
    b.ctor(|c| map_ctor(c, LINKED_HASH_MAP));
    b.static_fn("newLinkedHashMap", |c| sized_ctor(c, LINKED_HASH_MAP));
    b.static_fn("newHashMap", |c| sized_ctor(c, HASH_MAP));
}

fn register_set(thread: &mut Thread) {
    let b = expose_class(thread, HASH_SET, None);
    b.ctor(|c| {
        let set = match c.arg(0) {
            Value::Num(n) => JavaMap::with_class(HASH_SET, n as usize),
            other => {
                let items = collection_items(&other).unwrap_or_default();
                let s = JavaMap::with_class(
                    HASH_SET,
                    ((items.len() as f64 / 0.75) as usize + 1).max(16),
                );
                for v in items {
                    s.put(v, Value::Nil);
                }
                s
            }
        };
        Ok(c.push(Value::Object(Rc::new(set))))
    });
    b.static_fn("newHashSet", |c| sized_ctor(c, HASH_SET));
    b.method("add", |c| {
        let v = c.arg(1);
        let added = map_mut(c, |m| {
            let had = m.contains_key(&v);
            if !had {
                m.put(v, Value::Nil);
            }
            !had
        })?;
        Ok(c.push(added))
    });
    b.method("remove", |c| {
        let v = c.arg(1);
        let r = map_mut(c, |m| m.remove(&v).is_some())?;
        Ok(c.push(r))
    });
    b.method("contains", |c| {
        let v = c.arg(1);
        let r = map(c, |m| m.contains_key(&v))?;
        Ok(c.push(r))
    });
    b.method("size", |c| {
        let n = map(c, |m| m.len() as f64)?;
        Ok(c.push(n))
    });
    b.method("isEmpty", |c| {
        let n = map(c, JavaMap::is_empty)?;
        Ok(c.push(n))
    });
    b.method("clear", |c| {
        map_mut(c, |m| m.entries.borrow_mut().clear())?;
        Ok(0)
    });
    b.method("iterator", |c| {
        let items = map(c, |m| m.ordered().into_iter().map(|e| e.0).collect())?;
        Ok(c.push(iterator_value(items)))
    });
    b.method("toString", |c| {
        let s = map(c, |m| m.java_string())?;
        Ok(c.push(Value::str(&s)))
    });
}

/// `java.lang.Integer`'s value methods.
fn register_integer(thread: &mut Thread) {
    fn int(c: &NativeCall<'_>) -> LuaResult<i32> {
        let o = this::<JavaInteger>(c)?;
        Ok(o.as_any().downcast_ref::<JavaInteger>().unwrap().0)
    }
    fn int_of(v: &Value) -> Option<i32> {
        match v {
            Value::Object(o) => o.as_any().downcast_ref::<JavaInteger>().map(|i| i.0),
            _ => None,
        }
    }
    let b = expose_class(thread, INTEGER, None);
    for name in ["intValue", "longValue", "floatValue", "doubleValue", "shortValue", "byteValue"] {
        b.method(name, move |c| {
            let v = int(c)?;
            let v = match name {
                "shortValue" => f64::from(v as i16),
                "byteValue" => f64::from(v as i8),
                "floatValue" => f64::from(v as f32),
                _ => f64::from(v),
            };
            Ok(c.push(v))
        });
    }
    b.method("toString", |c| {
        let v = int(c)?;
        Ok(c.push(Value::str(&v.to_string())))
    });
    b.method("hashCode", |c| {
        let v = int(c)?;
        Ok(c.push(f64::from(v)))
    });
    // `Integer.equals`: another Integer with the same value.
    b.method("equals", |c| {
        let v = int(c)?;
        Ok(c.push(int_of(&c.arg(1)) == Some(v)))
    });
    b.method("compareTo", |c| {
        let v = int(c)?;
        let other = int_of(&c.arg(1)).ok_or_else(|| LuaError::Runtime {
            message: format!("class {} cannot be cast to class {INTEGER}", pz_kahlua::stdlib::java_class_name(&c.arg(1))),
            class: "java.lang.ClassCastException",
        })?;
        Ok(c.push(f64::from(v.cmp(&other) as i32)))
    });
}

fn register_views(thread: &mut Thread) {
    let b = expose_class(thread, ITERATOR, None);
    b.method("hasNext", |c| {
        let o = this::<JavaIterator>(c)?;
        let it = o.as_any().downcast_ref::<JavaIterator>().unwrap();
        Ok(c.push(it.pos.get() < it.items.len()))
    });
    b.method("next", |c| {
        let o = this::<JavaIterator>(c)?;
        let it = o.as_any().downcast_ref::<JavaIterator>().unwrap();
        let v = it
            .items
            .get(it.pos.get())
            .cloned()
            .ok_or_else(no_such_element)?;
        it.pos.set(it.pos.get() + 1);
        Ok(c.push(to_lua_number(v)))
    });
    let b = expose_class(thread, ENTRY, None);
    b.method("getKey", |c| {
        let o = this::<JavaEntry>(c)?;
        let k = o.as_any().downcast_ref::<JavaEntry>().unwrap().key.clone();
        Ok(c.push(to_lua_number(k)))
    });
    b.method("getValue", |c| {
        let o = this::<JavaEntry>(c)?;
        let v = o.as_any().downcast_ref::<JavaEntry>().unwrap().value.borrow().clone();
        Ok(c.push(to_lua_number(v)))
    });
}

mod walk;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_live_snapshots_clear_after_error_and_panic() {
        let list = JavaList::live(|| vec![Value::str("owner")], Some(Box::new(|_| Err(LuaError::runtime("write failed"))))).with_transient_snapshots();
        assert!(list.push(Value::str("new")).is_err());
        assert!(list.items.borrow().is_empty());
        assert_eq!(list.snapshot_depth.get(), 0);
        let list = JavaList::live(|| vec![Value::str("owner")], Some(Box::new(|_| panic!("write panic")))).with_transient_snapshots();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| list.push(Value::Nil))).is_err());
        assert!(list.items.borrow().is_empty());
        assert_eq!(list.snapshot_depth.get(), 0);
        let map = JavaMap::live_set(|| vec![Value::str("owner")], Some(Box::new(|_| panic!("set write panic")))).with_transient_snapshots();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _outer = map.snapshot_scope();
            map.put(Value::str("new"), Value::Nil);
            map.commit()
        })).is_err());
        assert!(map.entries.borrow().is_empty());
        assert_eq!(map.snapshot_depth.get(), 0);
    }

    #[test]
    fn transient_nested_read_keeps_outer_mutation_until_commit() {
        let owner = Rc::new(RefCell::new(vec![Value::str("old")]));
        let reader = owner.clone();
        let writer = owner.clone();
        let map = JavaMap::live_set(move || reader.borrow().clone(), Some(Box::new(move |values| {
            *writer.borrow_mut() = values;
            Ok(())
        }))).with_transient_snapshots();
        let returned;
        {
            let _outer = map.snapshot_scope();
            map.put(Value::str("new"), Value::Nil);
            returned = map.ordered();
            assert_eq!(returned.len(), 2, "nested read must not refresh away uncommitted mutation");
            assert_eq!(map.entries.borrow().len(), 2, "nested read must not clear outer snapshot");
            map.commit().unwrap();
        }
        assert_eq!(owner.borrow().len(), 2);
        assert_eq!(returned.len(), 2);
        assert!(map.entries.borrow().is_empty());
        let ordinary = JavaList::live(|| vec![Value::str("ordinary")], None);
        assert_eq!(ordinary.len(), 1);
        assert_eq!(ordinary.items.borrow().len(), 1, "ordinary adapter remains buffered");
    }

    #[test]
    fn transient_failed_refresh_with_external_borrow_does_not_double_panic() {
        let list = JavaList::live(|| vec![Value::str("owner")], None).with_transient_snapshots();
        let held = list.items.borrow();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| list.len())).is_err());
        assert_eq!(list.snapshot_depth.get(), 0);
        drop(held);
        assert_eq!(list.len(), 1);
        assert!(list.items.borrow().is_empty());
        let map = JavaMap::live_set(|| vec![Value::str("owner")], None).with_transient_snapshots();
        let held = map.entries.borrow();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| map.ordered())).is_err());
        assert_eq!(map.snapshot_depth.get(), 0);
        drop(held);
        assert_eq!(map.ordered().len(), 1);
        assert!(map.entries.borrow().is_empty());
    }

    #[test]
    fn hash_map_iterates_in_java_bucket_order() {
        // Java: new HashMap<>() with "banana","apple","cherry","date" puts
        // keys in buckets 6 ("banana"), 5 ("apple"), 8 ("cherry"), 4 ("date")
        // of 16; iteration is date, apple, banana, cherry.
        let m = JavaMap::hash_map();
        for k in ["banana", "apple", "cherry", "date"] {
            m.put(Value::str(k), Value::Num(1.0));
        }
        let keys: Vec<String> = m
            .ordered()
            .iter()
            .map(|e| e.0.as_str().unwrap().to_string())
            .collect();
        let mut expect: Vec<(usize, &str)> = ["banana", "apple", "cherry", "date"]
            .iter()
            .enumerate()
            .map(|(i, k)| {
                let h = java_hash(&Key::Str(Rc::from(*k)));
                (((h ^ ((h as u32) >> 16) as i32) & 15) as usize * 10 + i, *k)
            })
            .collect();
        expect.sort();
        assert_eq!(keys, expect.iter().map(|e| e.1).collect::<Vec<_>>());
        assert_eq!(java_hash(&Key::Str(Rc::from("apple"))), 93029210);
    }

    #[test]
    fn java_equality_rules() {
        assert!(java_equals(&Value::Num(f64::NAN), &Value::Num(f64::NAN)));
        assert!(!java_equals(&Value::Num(0.0), &Value::Num(-0.0)));
        assert!(java_equals(&Value::str("a"), &Value::str("a")));
        assert_eq!(java_hash(&Key::Num(1.0f64.to_bits())), 1072693248);
        assert_eq!(java_hash(&Key::Bool(true)), 1231);
    }

    #[test]
    fn capacity_grows_like_java() {
        let m = JavaMap::hash_map();
        for i in 0..13 {
            m.put(Value::Num(f64::from(i)), Value::Nil);
        }
        assert_eq!(m.capacity.get(), 32);
        assert_eq!(table_size_for(100), 128);
    }

    #[test]
    fn list_from_lua() {
        let mut t = Thread::new(pz_kahlua::TableRef::new());
        register(&mut t);
        let new = t
            .globals()
            .get_str("ArrayList")
            .as_table()
            .unwrap()
            .get_str("new");
        let l = t.call(&new, &[]).unwrap().remove(0);
        let Value::Object(o) = &l else { panic!() };
        let jl = o.as_any().downcast_ref::<JavaList>().unwrap();
        jl.items
            .borrow_mut()
            .extend([Value::str("a"), Value::Num(2.0)]);
        assert_eq!(jl.java_string(), "[a, 2.0]");
    }

    fn run(t: &mut Thread, src: &str) -> Result<(), String> {
        let p = pz_kahlua::compiler::compile(src, Some("test"), Some("test"), None).unwrap();
        let f = Value::Closure(pz_kahlua::vm::LuaClosure::new(Rc::new(p), t.globals().clone()));
        t.pcall(&f, &[]).map(|_| ()).map_err(|(e, tr)| format!("{}\n{tr}", pz_kahlua::exec::java_value_of(&e)))
    }

    #[test]
    fn live_collections_and_integers() {
        let mut t = Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        register(&mut t);
        run(&mut t, "function assert(v, msg) if not v then error(msg or 'assertion failed!', 2) end return v end").unwrap();
        let owner = Rc::new(RefCell::new(vec![1, 2]));
        let (r, w) = (owner.clone(), owner.clone());
        let list = JavaList::live(
            move || r.borrow().iter().map(|i| integer_value(*i)).collect(),
            Some(Box::new(move |v: Vec<Value>| {
                *w.borrow_mut() = v.iter().map(|x| to_lua_number(x.clone()).as_num().unwrap_or(0.0) as i32).collect();
                Ok(())
            })),
        );
        t.globals().set_str("live", Value::Object(Rc::new(list)));
        let r = owner.clone();
        let ro = JavaMap::live(move || r.borrow().iter().map(|i| (Value::str("k"), integer_value(*i))).take(1).collect(), None);
        t.globals().set_str("ro", Value::Object(Rc::new(ro)));
        run(
            &mut t,
            r#"
            assert(live:size() == 2 and live:get(1) == 2)
            live:add(7)
            assert(tostring(live) == "[1, 2, 7]")
            assert(ro:get("k") == 1 and transformIntoKahluaTable(ro).k:intValue() == 1)
            assert(not pcall(function() ro:put("x", 1) end))
            local m = HashMap.new()
            m:put(transformIntoKahluaTable(ro).k, "one")
            assert(m:get(transformIntoKahluaTable(ro).k) == "one" and m:get(1) == nil)
            "#,
        )
        .unwrap();
        assert_eq!(*owner.borrow(), vec![1, 2, 7]);
    }
}
