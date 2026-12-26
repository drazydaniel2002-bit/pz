//! `zombie.iso.objects.GridSquareEdgeFacingDirection` for Lua.

use std::any::Any;
use std::rc::Rc;

use pz_kahlua::value::LuaObject;
use pz_kahlua::{TableRef, Thread, Value};

use crate::expose::expose_class;

const EDGE_FACING_CLASS: &str = "zombie.iso.objects.GridSquareEdgeFacingDirection";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EdgeFacingVal(&'static str, usize);

impl LuaObject for EdgeFacingVal {
    fn class_name(&self) -> &'static str {
        EDGE_FACING_CLASS
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// The `GridSquareEdgeFacingDirection` of an object by its `north`.
pub(crate) fn value_of(thread: &Thread, north: bool) -> Value {
    let class = thread.globals().get_str("GridSquareEdgeFacingDirection");
    let name = if north { "NORTH_SOUTH" } else { "EAST_WEST" };
    class.as_table().map_or(Value::Nil, |t| t.get_str(name))
}

/// The name of a `GridSquareEdgeFacingDirection`.
pub(crate) fn name_of(v: &Value) -> Option<&'static str> {
    match v {
        Value::Object(o) => o.as_any().downcast_ref::<EdgeFacingVal>().map(|v| v.0),
        _ => None,
    }
}

pub fn register(thread: &mut Thread) {
    // zombie.iso.objects.GridSquareEdgeFacingDirection
    let edges = [
        EdgeFacingVal("NORTH_SOUTH", 0),
        EdgeFacingVal("EAST_WEST", 1),
    ];
    let ef = expose_class(thread, EDGE_FACING_CLASS, Some("java.lang.Object"));
    for e in edges {
        ef.field(e.0, Value::Object(Rc::new(e)));
    }
    ef.method("name", |c| {
        let s = match c.arg(0) {
            Value::Object(o) => o
                .as_any()
                .downcast_ref::<EdgeFacingVal>()
                .map(|v| v.0)
                .unwrap_or(""),
            _ => "",
        };
        Ok(c.push(Value::str(s)))
    });
    ef.method("toString", |c| {
        let s = match c.arg(0) {
            Value::Object(o) => o
                .as_any()
                .downcast_ref::<EdgeFacingVal>()
                .map(|v| v.0)
                .unwrap_or(""),
            _ => "",
        };
        Ok(c.push(Value::str(s)))
    });
    ef.method("ordinal", |c| {
        let ord = match c.arg(0) {
            Value::Object(o) => o
                .as_any()
                .downcast_ref::<EdgeFacingVal>()
                .map(|v| v.1)
                .unwrap_or(0),
            _ => 0,
        };
        Ok(c.push(ord as f64))
    });
    ef.static_fn("values", move |c| {
        let tbl = TableRef::new();
        for (idx, e) in edges.iter().enumerate() {
            tbl.rawset(Value::Num((idx + 1) as f64), Value::Object(Rc::new(*e)));
        }
        Ok(c.push(Value::Table(tbl)))
    });
    ef.static_fn("valueOf", move |c| {
        let arg0 = c.arg(0);
        let found = arg0.as_str().and_then(|name| {
            edges
                .iter()
                .find(|v| v.0 == name)
                .map(|v| Value::Object(Rc::new(*v)))
        });
        Ok(c.push(found.unwrap_or(Value::Nil)))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_order_and_lookup() {
        let mut t = Thread::new(TableRef::new());
        pz_kahlua::stdlib::install(&mut t, None).unwrap();
        crate::bind_java_util::register(&mut t);
        register(&mut t);
        let f = pz_kahlua::stdlib::load_string(
            r#"
            local G = GridSquareEdgeFacingDirection
            return G.NORTH_SOUTH:name(), G.valueOf("EAST_WEST"):ordinal(), #G.values()
            "#,
            Some("edge_facing_test"),
            t.globals().clone(),
        )
        .unwrap();
        let r = t.pcall(&f, &[]).unwrap();
        assert_eq!((r[0].as_str(), r[1].as_num(), r[2].as_num()), (Some("NORTH_SOUTH"), Some(1.0), Some(2.0)));
    }
}
