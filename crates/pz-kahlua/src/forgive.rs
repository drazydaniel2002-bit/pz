//! Going on after an error in a screen of the game's.
//!
//! The Java game stops the whole call at the first error, and its own Lua
//! never makes one. This engine does not have all of the game's functions,
//! and a build adds some: one that is missing in the options panel would
//! leave the player without the main menu. While [`Forgive::on`] is set
//!
//! - a call to something that does not exist answers nothing, and
//! - a Lua function that fails returns nothing to the one that called it.
//!
//! What Lua runs under its own `pcall` fails as always, since the caller is
//! there to see it. Each place is written to the log once, with the name of
//! what is missing; that name is also logged when errors are not forgiven.

use std::collections::HashSet;

use crate::compiler::*;
use crate::vm::{LuaError, Prototype, Thread};
use crate::Value;

/// Errors forgiven in one call from the engine: a loop that waits for an
/// answer that never comes has to end.
const MOST: u32 = 2000;

#[derive(Default)]
pub struct Forgive {
    pub on: bool,
    /// Whether what is called and does not exist is named in the log.
    pub name_missing: bool,
    /// Forgiven since the engine last called Lua.
    pub(crate) used: u32,
    /// Lua's own `pcall`s running now.
    pub(crate) pcalls: u32,
    /// The places already in the log.
    pub(crate) said: HashSet<String>,
}

/// The register an instruction writes, for those that load one value.
fn loads(op: u32) -> Option<usize> {
    matches!(op & 63, OP_MOVE | OP_LOADK | OP_GETUPVAL | OP_GETGLOBAL | OP_GETTABLE | OP_SELF | OP_CALL | OP_CLOSURE)
        .then_some(((op >> 6) & 255) as usize)
}

/// What the call at `pc` calls, as the source names it: `iter`,
/// `list:stream`, `Foo.bar`.
pub(crate) fn called_name(proto: &Prototype, pc: usize) -> String {
    let register = ((proto.code[pc] >> 6) & 255) as usize;
    name_of(proto, pc, register, 0)
}

fn name_of(proto: &Prototype, pc: usize, register: usize, depth: u32) -> String {
    let unknown = || "(?)".to_string();
    let constant = |i: usize| match proto.constants.get(i) {
        Some(Value::Str(s)) => s.to_string(),
        _ => unknown(),
    };
    let Some(at) = (0..pc).rev().find(|&i| loads(proto.code[i]) == Some(register)) else { return unknown() };
    let op = proto.code[at];
    let (b, c) = ((op >> 23) as usize, ((op >> 14) & 511) as usize);
    let key = |c: usize| if c >= 256 { constant(c - 256) } else { unknown() };
    let owner = |b: usize| if depth < 4 && b < 256 { name_of(proto, at, b, depth + 1) } else { unknown() };
    match op & 63 {
        OP_GETGLOBAL => constant((op >> 14) as usize),
        OP_GETTABLE => format!("{}.{}", owner(b), key(c)),
        OP_SELF => format!("{}:{}", owner(b), key(c)),
        OP_CALL => format!("{}()", owner(register)),
        _ => unknown(),
    }
}

impl Thread {
    /// `name (file:line)` for the instruction running now.
    fn place(&self) -> String {
        let at = self.frames.last().and_then(|f| {
            let p = &f.closure.as_ref()?.prototype;
            let line = p.lines.get(f.pc.saturating_sub(1)).copied().unwrap_or(0);
            Some(format!("{}:{line}", p.file.as_deref().unwrap_or("?")))
        });
        at.unwrap_or_default()
    }

    /// Called for a call to nil: names it, and whether to go on as if it
    /// had answered nothing.
    pub(crate) fn forgive_missing(&mut self, proto: &Prototype) -> bool {
        if !self.forgive.on && !self.forgive.name_missing {
            return false;
        }
        let pc = self.frames.last().map_or(0, |f| f.pc.saturating_sub(1));
        let text = format!("Cuarentena: Lua llama a {}, que no existe ({})", called_name(proto, pc), self.place());
        if self.forgive.said.insert(text.clone()) {
            (self.log)(&text);
        }
        self.may_forgive()
    }

    fn may_forgive(&mut self) -> bool {
        if !self.forgive.on || self.forgive.pcalls > 0 || self.forgive.used >= MOST {
            return false;
        }
        self.forgive.used += 1;
        true
    }

    /// After an error: drops the innermost Lua function, which returns
    /// nothing, when another Lua function called it. `false` leaves the
    /// error to go up as always.
    pub(crate) fn forgive_error(&mut self, e: &LuaError) -> bool {
        if !self.forgive.on || matches!(e.diagnostic(), LuaError::Runtime { message, .. } if message == "Stack overflow") {
            return false;
        }
        let Some(at) = self.frames.iter().rposition(|f| f.closure.is_some()) else { return false };
        let called_by_lua = self.frames[at].from_lua && at > 0 && self.frames[at - 1].closure.is_some();
        if !called_by_lua || self.current.borrow().yielded.is_some() || !self.may_forgive() {
            return false;
        }
        self.frames.truncate(at + 1);
        let failed = self.frames.pop().expect("the frame found above");
        self.close_upvalues(failed.local_base);
        if self.set_top(failed.return_base).is_err() {
            return false;
        }
        let caller = self.frame();
        if caller.restore_top {
            let max = caller.closure.as_ref().map_or(0, |c| c.prototype.max_stack_size as usize);
            let base = caller.local_base;
            return self.set_top(base + max).is_ok();
        }
        true
    }

    /// Whether the error at this place has not been written yet.
    pub(crate) fn first_time_here(&mut self, e: &LuaError) -> bool {
        if !self.forgive.on {
            return true;
        }
        let text = format!("{} {}", crate::error_log::throwable_string(e), self.place());
        self.forgive.said.insert(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::LuaClosure;
    use crate::TableRef;
    use std::cell::RefCell;
    use std::rc::Rc;

    fn run(src: &str, on: bool) -> (Result<Value, String>, Vec<String>) {
        let mut t = Thread::new(TableRef::new());
        crate::stdlib::install(&mut t, None).unwrap();
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        let l = log.clone();
        t.log = Box::new(move |s| l.borrow_mut().push(s.to_string()));
        t.log_exception = Box::new(|_| {});
        t.forgive.on = on;
        t.forgive.name_missing = true;
        let p = crate::compiler::compile(src, Some("Menu.lua"), Some("Menu.lua"), Some("media/lua/Menu.lua")).unwrap();
        let f = Value::Closure(LuaClosure::new(Rc::new(p), t.globals().clone()));
        let r = t.call1(&f, &[]).map_err(|e| crate::error_log::throwable_string(&e));
        assert!(r.is_err() || (t.top == 0 && t.frames.is_empty()), "the stack is left as it was");
        drop(t);
        (r, Rc::into_inner(log).unwrap().into_inner())
    }

    fn missing(log: &[String]) -> Vec<&str> {
        log.iter().filter(|l| l.starts_with("Cuarentena")).map(|l| l.as_str()).collect()
    }

    const KEYS: &str = "local function loadKeys(list)\n  local n = 0\n  for _, line in iter(list.lines) do n = n + 1 end\n  return n\nend\n\
                        local a, b = loadKeys({ lines = {} }), 7\nreturn a + b";

    #[test]
    fn what_does_not_exist_is_named() {
        let (r, log) = run(KEYS, false);
        assert_eq!(r.unwrap_err(), "java.lang.RuntimeException: Object tried to call nil in loadKeys");
        assert_eq!(missing(&log), ["Cuarentena: Lua llama a iter, que no existe (Menu.lua:3)"]);
        let (_, log) = run("local t = { x = {} }\nt.x.go()\n", false);
        assert_eq!(missing(&log), ["Cuarentena: Lua llama a (?).x.go, que no existe (Menu.lua:2)"]);
        let (_, log) = run("Panel = {}\nPanel:draw(1)\n", false);
        assert_eq!(missing(&log), ["Cuarentena: Lua llama a Panel:draw, que no existe (Menu.lua:2)"]);
        let (_, log) = run("function get() return {} end\nget():draw(1)\n", false);
        assert_eq!(missing(&log), ["Cuarentena: Lua llama a get():draw, que no existe (Menu.lua:2)"]);
    }

    #[test]
    fn a_missing_function_answers_nothing() {
        let (r, log) = run(KEYS, true);
        assert!(matches!(r, Ok(Value::Num(n)) if n == 7.0), "{r:?} {log:?}");
        // As the last argument, and in a tail call.
        let (r, _) = run("local function tail() return nope(1) end\nreturn select('#', nope(), nope()) + select('#', tail())", true);
        assert!(matches!(r, Ok(Value::Num(n)) if n == 1.0), "{r:?}");
    }

    #[test]
    fn a_function_that_fails_returns_nothing_and_the_rest_goes_on() {
        let src = "local made = {}\n\
                   local function panel() local up = 3; made.f = function() return up end; made.a = 1; local x = nil; made.b = x.width; made.c = 1 end\n\
                   local function menu() local p, q = panel(), 2; made.d = p == nil and q; return 'menu' end\n\
                   local m = menu()\n\
                   return m .. made.a .. tostring(made.b) .. tostring(made.c) .. made.d .. made.f()";
        let (r, log) = run(src, true);
        assert_eq!(crate::exec::java_value_of(&r.unwrap()), "menu1nilnil23", "{log:?}");
        assert!(run(src, false).0.is_err());
    }

    #[test]
    fn pcall_still_sees_the_error() {
        let src = "local function inner() local x = nil; return x.y end\n\
                   local ok = pcall(function() inner(); return 1 end)\n\
                   inner()\nreturn tostring(ok)";
        assert_eq!(crate::exec::java_value_of(&run(src, true).0.unwrap()), "false");
    }

    #[test]
    fn a_loop_that_waits_for_ever_ends() {
        assert!(run("while not done() do end", true).0.is_err());
        assert!(run("local function f() local x; return x.y end\nwhile not f() do end", true).0.is_err());
    }

    #[test]
    fn each_place_is_logged_once() {
        let (_, log) = run("local function f() local x; return x.y end\nfor i = 1, 50 do f(); g() end", true);
        assert_eq!(missing(&log).len(), 1);
        assert_eq!(log.iter().filter(|l| l.contains("STACK TRACE")).count(), 1, "{log:?}");
    }
}
