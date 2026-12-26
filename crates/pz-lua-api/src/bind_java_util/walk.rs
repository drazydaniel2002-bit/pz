//! `iter(collection)`, build 42.23's global to walk a Java collection in a
//! `for`, as `ipairs` does for a table: `for i, v in iter(list) do`. It
//! gives the position, from 1, and the element.
//!
//! What is known of it is its shape (a function, what it walks and where it
//! starts); the first position is taken from `ipairs`.

use pz_kahlua::{LuaError, LuaResult, NativeCall, NativeFunction, Thread, Value};

use super::{collection_items, iterator_value, to_lua_number, JavaIterator, JavaMap};

/// The `java.util.Iterator` of what Lua gave.
fn iterator(c: &mut NativeCall<'_>, v: &Value) -> LuaResult<Value> {
    if let Some(items) = collection_items(v) {
        return Ok(iterator_value(items));
    }
    let Value::Object(o) = v else {
        // A list the engine could not give: there is nothing to walk.
        return if v.is_nil() { Ok(iterator_value(Vec::new())) } else { Err(not_iterable(v)) };
    };
    if o.as_any().is::<JavaIterator>() {
        return Ok(v.clone());
    }
    if let Some(m) = o.as_any().downcast_ref::<JavaMap>() {
        let entries = m.ordered().into_iter().map(|(k, v)| super::entry_value(k, v)).collect();
        return Ok(iterator_value(entries));
    }
    // The engine's own lists, by the methods Lua has for them.
    let mut method = |name: &str| c.thread.table_get(v, &Value::str(name));
    let (own, size, get) = (method("iterator")?, method("size")?, method("get")?);
    if own.is_function() {
        let it = c.thread.call1(&own, &[v.clone()])?;
        if matches!(&it, Value::Object(o) if o.as_any().is::<JavaIterator>()) {
            return Ok(it);
        }
    }
    if size.is_function() && get.is_function() {
        let Value::Num(n) = c.thread.call1(&size, &[v.clone()])? else { return Err(not_iterable(v)) };
        let mut items = Vec::new();
        for i in 0..n as i64 {
            items.push(c.thread.call1(&get, &[v.clone(), (i as f64).into()])?);
        }
        return Ok(iterator_value(items));
    }
    Err(not_iterable(v))
}

fn not_iterable(v: &Value) -> LuaError {
    LuaError::runtime(format!("iter: cannot walk a {}", pz_kahlua::stdlib::java_class_name(v)))
}

/// `(iterator, position)`: the next position and its element. A table is
/// walked as `ipairs` does.
fn next(c: &mut NativeCall<'_>) -> LuaResult<usize> {
    if let (Value::Table(t), Value::Num(at)) = (c.arg(0), c.arg(1)) {
        let v = t.rawget(&Value::Num(at + 1.0));
        if v.is_nil() {
            return Ok(0);
        }
        c.push(at + 1.0);
        c.push(v);
        return Ok(2);
    }
    let (Value::Object(o), at) = (c.arg(0), c.arg(1)) else { return Ok(c.push(Value::Nil)) };
    let Some(it) = o.as_any().downcast_ref::<JavaIterator>() else { return Ok(c.push(Value::Nil)) };
    let Some(v) = it.items.get(it.pos.get()).cloned() else { return Ok(c.push(Value::Nil)) };
    it.pos.set(it.pos.get() + 1);
    let Value::Num(at) = at else { return Ok(c.push(Value::Nil)) };
    c.push(at + 1.0);
    c.push(to_lua_number(v));
    Ok(2)
}

pub(super) fn register(thread: &mut Thread) {
    let next = Value::Native(NativeFunction::new("iter_next", next));
    crate::expose::global(thread, "iter", move |c| {
        let over = c.arg(0);
        let it = if matches!(over, Value::Table(_)) { over } else { iterator(c, &over)? };
        c.push(next.clone());
        c.push(it);
        c.push(0.0);
        Ok(3)
    });
    // Where `pairs` and `ipairs` are too.
    if let Value::Table(table) = thread.globals().get_str("table") {
        table.set_str("iter", thread.globals().get_str("iter"));
    }
}

#[cfg(test)]
mod tests {
    fn run(src: &str) {
        let mut t = pz_kahlua::Thread::new(pz_kahlua::TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        super::super::register(&mut t);
        let src = format!("local function assert(v, what) if not v then error('failed: ' .. tostring(what)) end end\n{src}");
        let p = pz_kahlua::compiler::compile(&src, Some("test"), Some("test"), None).unwrap();
        let f = pz_kahlua::Value::Closure(pz_kahlua::vm::LuaClosure::new(std::rc::Rc::new(p), t.globals().clone()));
        t.call(&f, &[]).unwrap_or_else(|e| panic!("{e:?}"));
    }

    #[test]
    fn it_walks_like_ipairs() {
        run(
            r#"
            local list = ArrayList.new()
            list:add("Forward=17"); list:add("Left=30")
            local seen = ""
            for i, line in iter(list) do seen = seen .. i .. line .. ";" end
            assert(seen == "1Forward=17;2Left=30;", seen)
            for _ in iter(ArrayList.new()) do error("nothing to walk") end
            for _ in iter(nil) do error("nothing to walk") end
            local set = HashSet.new()
            set:add("a")
            for i, v in iter(set) do assert(i == 1 and v == "a") end
            local map = HashMap.new()
            map:put("key", 5)
            for _, e in iter(map) do assert(e:getKey() == "key" and e:getValue() == 5) end
            for _, k in iter(map:keySet()) do assert(k == "key") end
            for i, v in iter(list:iterator()) do assert(v == list:get(i - 1)) end
            local n = 0
            for i, v in iter({ "x", "y" }) do n = n + i end
            assert(n == 3)
            assert(not pcall(iter, 5))
            -- A nil in the list does not end it.
            list:set(0, nil)
            n = 0
            for _ in iter(list) do n = n + 1 end
            assert(n == 2)
            "#,
        );
    }

    #[test]
    fn lists_and_maps_as_java_has_them() {
        run(
            r#"
            local a = ArrayList.new()
            a:addLast("b"); a:addFirst("a"); a:addLast("c")
            local b = a:clone()
            assert(b:size() == 3 and b:containsAll(a) and a:subList(1, 3):get(0) == "b")
            assert(b:removeAll(a:subList(0, 1)) and b:size() == 2 and not b:removeAll(a:subList(0, 1)))
            assert(b:retainAll(a:subList(1, 2)) and b:size() == 1 and b:get(0) == "b")
            assert(a:reversed():get(0) == "c" and a:toArray()[1] == "a")
            local m, n = HashMap.new(), HashMap.new()
            m:put("x", 1); n:put("y", 2)
            m:putAll(n)
            assert(m:size() == 2 and m:replace("y", 3) == 2 and m:get("y") == 3 and m:replace("z", 1) == nil)
            "#,
        );
    }
}
