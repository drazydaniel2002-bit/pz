//! Choosing by hand what a recipe is made with: the list of what there is
//! (`InputItemNode`, one per kind of item), and putting an item in or taking it
//! out.

use super::recipe::{call, input_data, item_list, items_for_keys, key, refreshed, with_data};
use super::*;
use pz_scripts::ScriptType;

const INPUT_NODE_CLASS: &str = "zombie.entity.components.crafting.recipe.InputItemNode";

/// The items of a kind that could go in the recipe. Whether its two lists (what
/// is used and what is left) are open is remembered while the recipe is.
pub(super) struct InputNode {
    full_type: String,
    script: ScriptRef,
    items: RefCell<Vec<ItemRef>>,
    open_available: Cell<bool>,
    open_used: Cell<bool>,
    logic: Weak<dyn LuaObject>,
}

struct InputNodeObject(Rc<InputNode>);

impl LuaObject for InputNodeObject {
    fn class_name(&self) -> &str {
        INPUT_NODE_CLASS
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn node(c: &NativeCall<'_>) -> LuaResult<Rc<InputNode>> {
    let o = this::<InputNodeObject>(c)?;
    let node = o.as_any().downcast_ref::<InputNodeObject>().ok_or_else(npe)?;
    Ok(node.0.clone())
}

/// The nodes of the recipe's items, or of those an input takes.
fn nodes(thread: &mut Thread, o: &Rc<dyn LuaObject>, input: Option<usize>) -> LuaResult<Value> {
    if state(o).borrow().recipe.is_none() {
        return Ok(crate::bind_java_util::list_value(Vec::new()));
    }
    let keys = with_data(thread, o, &[], |d, all, t| {
        let mut out = Vec::new();
        for &key in all {
            let inputs = match input {
                Some(i) => i..i + 1,
                None => 0..d.input_scripts().len(),
            };
            for i in inputs {
                if d.st.inputs[i].items.contains(&key) || d.accepts_input_item(i, key, t)? {
                    out.push(key);
                    break;
                }
            }
        }
        Ok(out)
    })?;
    let sm = object(o).sm.clone();
    let mut found: Vec<Rc<InputNode>> = Vec::new();
    for item in items_for_keys(o, &keys) {
        let full_type = item.borrow().get_full_type();
        if let Some(n) = found.iter().find(|n| n.full_type == full_type) {
            n.items.borrow_mut().push(item);
            continue;
        }
        let known = state(o).borrow().input_nodes.iter().find(|n| n.full_type == full_type).cloned();
        let node = match known {
            Some(n) => n,
            None => {
                let Some(script) = sm.get_script(ScriptType::Item, &full_type) else { continue };
                let n = Rc::new(InputNode {
                    full_type,
                    script,
                    items: RefCell::default(),
                    open_available: Cell::new(false),
                    open_used: Cell::new(false),
                    logic: Rc::downgrade(o),
                });
                state(o).borrow_mut().input_nodes.push(n.clone());
                n
            }
        };
        *node.items.borrow_mut() = vec![item];
        found.push(node);
    }
    Ok(crate::bind_java_util::list_value(found.into_iter().map(|n| Value::Object(Rc::new(InputNodeObject(n)))).collect()))
}

/// The inputs have been changed by hand.
fn changed(thread: &mut Thread, o: &Rc<dyn LuaObject>) -> LuaResult<()> {
    refreshed(thread, o)?;
    trigger_event(thread, o, "onRebuildInputItemNodes", &[]);
    Ok(())
}

pub(super) fn register_nodes(thread: &mut Thread) {
    let b = expose_class(thread, INPUT_NODE_CLASS, None);
    b.method("getScriptItem", |c| {
        let v = script_value(Some(&node(c)?.script));
        Ok(c.push(v))
    });
    b.method("getName", |c| {
        let v = Value::str(&node(c)?.full_type);
        Ok(c.push(v))
    });
    b.method("getItems", |c| {
        let v = item_list(&node(c)?.items.borrow())?;
        Ok(c.push(v))
    });
    let flags: [(&str, &str, &str, fn(&InputNode) -> &Cell<bool>); 2] = [
        ("isExpandedAvailable", "setExpandedAvailable", "toggleExpandedAvailable", |n| &n.open_available),
        ("isExpandedUsed", "setExpandedUsed", "toggleExpandedUsed", |n| &n.open_used),
    ];
    for (is, set, toggle, flag) in flags {
        b.method(is, move |c| {
            let v = flag(&*node(c)?).get();
            Ok(c.push(v))
        });
        b.method(set, move |c| {
            flag(&*node(c)?).set(c.arg(1).truthy());
            Ok(0)
        });
        b.method(toggle, move |c| {
            let n = node(c)?;
            let flag = flag(&n);
            flag.set(!flag.get());
            Ok(0)
        });
    }
    // The first line of the recipe that takes one of these.
    b.method("getFirstMatchedInputScript", |c| {
        let n = node(c)?;
        let Some(o) = n.logic.upgrade() else { return Ok(c.push(Value::Nil)) };
        let keys: Vec<usize> = n.items.borrow().iter().map(key).collect();
        let Some(recipe) = state(&o).borrow().recipe.clone() else { return Ok(c.push(Value::Nil)) };
        let input = with_data(c.thread, &o, &[], |d, _, t| {
            for i in 0..d.input_scripts().len() {
                for &k in &keys {
                    if d.st.inputs[i].items.contains(&k) || d.accepts_input_item(i, k, t)? {
                        return Ok(Some(i));
                    }
                }
            }
            Ok(None)
        })?;
        let v = match input {
            Some(i) => {
                let inputs = call(c.thread, &script_value(Some(&recipe)), "getInputs", &[])?;
                call(c.thread, &inputs, "get", &[Value::from(i as i32)])?
            }
            None => Value::Nil,
        };
        Ok(c.push(v))
    });
}

pub(super) fn register(b: &ClassBuilder) {
    b.method("getInputItemNodes", |c| {
        let o = logic(c)?;
        let v = nodes(c.thread, &o, None)?;
        Ok(c.push(v))
    });
    b.method("getInputItemNodesForInput", |c| {
        let o = logic(c)?;
        let input = input_data(&o, &c.arg(1))?;
        let v = match input {
            Some(i) => nodes(c.thread, &o, Some(i))?,
            None => crate::bind_java_util::list_value(Vec::new()),
        };
        Ok(c.push(v))
    });
    // Resources are what a workbench holds, and there is none here.
    for name in ["getSourceResources", "getResourceItemNodes"] {
        b.method(name, |c| Ok(c.push(crate::bind_java_util::list_value(Vec::new()))));
    }
    b.method("offerInputItem", |c| {
        let o = logic(c)?;
        let item = crate::bind_world_object::item_argument(&c.arg(1))?;
        if state(&o).borrow().recipe.is_none() {
            return Ok(c.push(false));
        }
        // With a line of the recipe chosen, the item is for that one.
        let filter = state(&o).borrow().manual_select_input_script_filter.clone();
        let input = input_data(&o, &filter)?;
        let k = key(&item);
        let v = with_data(c.thread, &o, &[item], |d, _, t| match input {
            Some(i) => d.offer_input_item(i, k, t),
            None => d.offer_and_replace_input_item(k, t),
        })?;
        changed(c.thread, &o)?;
        Ok(c.push(v))
    });
    b.method("removeInputItem", |c| {
        let o = logic(c)?;
        let item = crate::bind_world_object::item_argument(&c.arg(1))?;
        if state(&o).borrow().recipe.is_none() {
            return Ok(c.push(false));
        }
        let k = key(&item);
        let v = with_data(c.thread, &o, &[], |d, _, _| {
            let mut removed = false;
            for input in &mut d.st.inputs {
                let before = input.items.len();
                input.items.retain(|&i| i != k);
                removed |= input.items.len() != before;
            }
            Ok(removed)
        })?;
        changed(c.thread, &o)?;
        Ok(c.push(v))
    });
    // `(inputData)`: that line of the recipe is left empty.
    b.method("clearManualInputsFor", |c| {
        let o = logic(c)?;
        if let Some(i) = recipe::input_of_data(&c.arg(1)) {
            if let Some(input) = state(&o).borrow_mut().data.inputs.get_mut(i) {
                input.items.clear();
            }
        }
        changed(c.thread, &o)?;
        Ok(0)
    });
    // What another logic with the same recipe has been given by hand.
    b.method("copyManualInputsFrom", |c| {
        let o = logic(c)?;
        let Value::Object(other) = c.arg(1) else { return Ok(0) };
        if other.as_any().downcast_ref::<HandcraftLogicObject>().is_none() || Rc::ptr_eq(&other, &o) {
            return Ok(0);
        }
        let (recipe, inputs, held, manual) = {
            let st = state(&other).borrow();
            let inputs: Vec<Vec<usize>> = st.data.inputs.iter().map(|i| i.items.clone()).collect();
            let mut held = st.held.clone();
            held.extend(st.all_items.iter().cloned());
            (st.recipe.clone(), inputs, held, st.manual_select_inputs)
        };
        let same = match (&state(&o).borrow().recipe, &recipe) {
            (Some(a), Some(b)) => a.ptr_eq(b),
            _ => false,
        };
        if !same {
            return Ok(0);
        }
        state(&o).borrow_mut().manual_select_inputs = manual;
        let wanted: Vec<ItemRef> = held.into_iter().filter(|i| inputs.iter().any(|k| k.contains(&key(i)))).collect();
        with_data(c.thread, &o, &wanted, |d, _, _| {
            for (to, from) in d.st.inputs.iter_mut().zip(&inputs) {
                to.items = from.clone();
            }
            Ok(())
        })?;
        changed(c.thread, &o)?;
        Ok(0)
    });
    // The fluid that is in what the input has been given.
    b.method("getSatisfiedInputFluids", |c| {
        let o = logic(c)?;
        let mut fluids: Vec<Value> = Vec::new();
        for fluid in containers_of(c.thread, &o, &c.arg(1))? {
            let primary = call(c.thread, &fluid, "getPrimaryFluid", &[])?;
            if !primary.is_nil() {
                fluids.push(primary);
            }
        }
        Ok(c.push(crate::bind_java_util::list_value(fluids)))
    });
    // How much is left in it once the recipe has taken its part; -1 when that
    // is not known yet.
    b.method("getResidualFluidFromInput", |c| {
        let o = logic(c)?;
        let input = input_data(&o, &c.arg(1))?;
        let containers = containers_of(c.thread, &o, &c.arg(1))?;
        if containers.is_empty() {
            return Ok(c.push(Value::Num(-1.0)));
        }
        let mut held = 0.0;
        for fluid in containers {
            held += pz_kahlua::exec::raw_tonumber(&call(c.thread, &fluid, "getAmount", &[])?).unwrap_or(0.0);
        }
        let used = input.map_or(0.0, |i| f64::from(state(&o).borrow().data.inputs[i].cache.fluid_consumed));
        Ok(c.push(Value::Num((held - used).max(0.0))))
    });
}

/// The fluid containers of the items an input has been given.
fn containers_of(thread: &mut Thread, o: &Rc<dyn LuaObject>, input: &Value) -> LuaResult<Vec<Value>> {
    let Some(i) = input_data(o, input)? else { return Ok(Vec::new()) };
    let keys = state(o).borrow().data.inputs[i].cache.applied.clone();
    let mut out = Vec::new();
    for item in items_for_keys(o, &keys) {
        let v = crate::bind_items::try_item_value(&item)?;
        let fluid = crate::item_tooltip::chr::call_or(thread, &v, "getFluidContainer", &[], Value::Nil)?;
        if !fluid.is_nil() {
            out.push(fluid);
        }
    }
    Ok(out)
}
