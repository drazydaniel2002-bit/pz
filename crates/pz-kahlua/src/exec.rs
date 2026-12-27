//! `KahluaThread`: the interpreter loop, calls, metatables and coroutines.

use crate::compiler::*;
use crate::number::{java_double_to_string, number_to_string};
use crate::table::{TableAccessError, TableRef, Wanted};
use crate::value::Value;
use crate::vm::*;
use std::cell::RefCell;
use std::rc::Rc;

const MAX_STACK_SIZE: usize = 3000;
const MAX_CALL_FRAMES: usize = 1000;
const MAX_INDEX_RECURSION: usize = 100;
const FIELDS_PER_FLUSH: usize = 50;

#[cfg(test)]
#[path = "exec_table_tests.rs"]
mod table_access_tests;

pub(crate) fn table_access_error(error: TableAccessError) -> LuaError {
    LuaError::Runtime {
        class: match error {
            TableAccessError::Borrowed => "pz.host.Borrowed",
            TableAccessError::TraversalLimit => "pz.host.Unsupported",
        },
        message: error.to_string(),
    }
}

/// Keep removed owners past interpreter callbacks and enclosing host guards.
/// The actual mutation still happens now; only final destruction is delayed.
pub(crate) fn table_raw_set(table: &TableRef, key: &Value, value: &Value) -> LuaResult<()> {
    table
        .try_rawset_retiring(key, value, crate::gc::retire_value)
        .map_err(table_access_error)
}

/// The same Kahlua length search, with fallible access to every live read.
pub(crate) fn table_length(table: &TableRef) -> LuaResult<i64> {
    let mut low = 0i64;
    let mut high = 2 * table.try_size().map_err(table_access_error)? as i64;
    let get = |i| {
        table
            .try_rawget(&Value::Num(i as f64))
            .map_err(table_access_error)
    };
    while low < high {
        let middle = (high + low + 1) >> 1;
        if get(middle)?.is_nil() {
            high = middle - 1;
        } else {
            low = middle;
        }
    }
    while !get(low + 1)?.is_nil() {
        low += 1;
    }
    Ok(low)
}

fn meta_op_name(op: u32) -> &'static str {
    match op {
        OP_ADD => "__add",
        OP_SUB => "__sub",
        OP_MUL => "__mul",
        OP_DIV => "__div",
        OP_MOD => "__mod",
        OP_POW => "__pow",
        OP_EQ => "__eq",
        OP_LT => "__lt",
        OP_LE => "__le",
        _ => "",
    }
}

#[inline]
fn a8(op: u32) -> usize {
    ((op >> 6) & 0xFF) as usize
}
#[inline]
fn b9(op: u32) -> usize {
    ((op >> 23) & 0x1FF) as usize
}
#[inline]
fn c9(op: u32) -> usize {
    ((op >> 14) & 0x1FF) as usize
}
#[inline]
fn bx(op: u32) -> usize {
    (op >> 14) as usize
}
#[inline]
fn sbx(op: u32) -> isize {
    (op >> 14) as isize - 131071
}

/// `KahluaUtil.rawTonumber`: numbers, and strings parsed by `tonumber`.
pub fn raw_tonumber(v: &Value) -> Option<f64> {
    match v {
        Value::Num(n) => Some(*n),
        Value::Str(s) => crate::number::kahlua_tonumber(s, 10).ok().flatten(),
        _ => None,
    }
}

/// `KahluaUtil.rawTostring`: strings and numbers only.
pub fn raw_tostring(v: &Value) -> Option<Rc<str>> {
    match v {
        Value::Str(s) => Some(s.clone()),
        Value::Num(n) => Some(Rc::from(number_to_string(*n))),
        _ => None,
    }
}

/// Java `String.valueOf(o)` of a Lua value, as used in error messages.
pub fn java_value_of(v: &Value) -> String {
    match v {
        Value::Nil => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Num(n) => java_double_to_string(*n),
        Value::Str(s) => s.to_string(),
        Value::Table(t) => {
            // KahluaTableImpl.toString
            match t.get_str("Type") {
                Value::Str(ty) => format!("{} 0x{}", ty, identity_hash(v)),
                _ => format!("table 0x{}", identity_hash(v)),
            }
        }
        Value::Closure(c) => c.describe(),
        Value::Native(f) => f.name.to_string(),
        Value::Coroutine(_) => format!("se.krka.kahlua.vm.Coroutine@{:x}", identity_hash(v)),
        Value::Object(o) => o.to_lua_string(),
    }
}

/// Stand-in for `System.identityHashCode` (decimal, as Java prints it).
pub fn identity_hash(v: &Value) -> u32 {
    let p = v.ptr_id() as u64;
    ((p >> 4) ^ (p >> 20)) as u32 & 0x7FFF_FFFF
}

/// UTF-16 lexicographic comparison (`String.compareTo`).
pub fn java_compare(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.cmp(b);
    }
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Java `String.length()`.
pub fn java_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

enum Flow {
    /// The same frame goes on.
    Next,
    /// Another frame is on top.
    Continue,
    Return,
}

impl Thread {
    /// A thread over `env` (the global table). Install the standard library
    /// with [`crate::stdlib::install`].
    pub fn new(env: TableRef) -> Self {
        let root = Rc::new(RefCell::new(Coroutine {
            env: Some(env.clone()),
            status: CoStatus::Running,
            ..Default::default()
        }));
        Thread {
            current: root.clone(),
            root,
            stack: vec![Value::Nil; 64],
            top: 0,
            frames: Vec::with_capacity(64),
            open_upvalues: Vec::new(),
            env,
            class_metatables: TableRef::new(),
            host: None,
            out: Box::new(|s| println!("{s}")),
            log: Box::new(|s| eprintln!("{s}")),
            log_exception: Box::new(|e| eprintln!("{}", crate::error_log::throwable_string(e))),
            exec_level: 0,
            guards: 0,
            on_missing_global: None,
            on_missing_member: None,
            forgive: Default::default(),
        }
    }

    pub fn globals(&self) -> &TableRef {
        &self.env
    }

    /// Environment of the running coroutine (`callFrame.getEnvironment()`
    /// for a Java function).
    pub fn current_env(&self) -> TableRef {
        self.current
            .borrow()
            .env
            .clone()
            .unwrap_or_else(|| self.env.clone())
    }

    // ---- stack ----

    pub(crate) fn set_top(&mut self, new_top: usize) -> LuaResult<()> {
        if new_top > self.top {
            if new_top > MAX_STACK_SIZE {
                return Err(LuaError::runtime("Stack overflow"));
            }
            if self.stack.len() < new_top {
                self.stack
                    .resize(new_top.max(self.stack.len() * 2), Value::Nil);
            }
        } else {
            for v in &mut self.stack[new_top..self.top] {
                *v = Value::Nil;
            }
        }
        self.top = new_top;
        Ok(())
    }

    pub(crate) fn push_value(&mut self, v: Value) {
        let t = self.top;
        if self.set_top(t + 1).is_ok() {
            self.stack[t] = v;
        }
    }

    // ---- calls ----

    /// Call `f` with `args`, returning all results (`KahluaThread.call`).
    pub fn call(&mut self, f: &Value, args: &[Value]) -> LuaResult<Vec<Value>> {
        let base = self.top;
        self.set_top(base + 1 + args.len())?;
        self.stack[base] = f.clone();
        for (i, a) in args.iter().enumerate() {
            self.stack[base + 1 + i] = a.clone();
        }
        let depth = self.frames.len();
        let n = match self.call_at(base, args.len()) {
            Ok(n) => n,
            Err(e) => {
                // The engine called this outside of Lua and of a `pcall`:
                // nobody else is left to put the frames back, and a thousand
                // of them would stop every later call.
                if self.exec_level == 0 && self.guards == 0 {
                    self.close_upvalues(base);
                    self.frames.truncate(depth);
                    let _ = self.set_top(base);
                    self.current.borrow_mut().stack_trace.clear();
                }
                return Err(e);
            }
        };
        let out = self.stack[base..base + n].to_vec();
        self.set_top(base)?;
        self.collect_pending_at_host_boundary();
        Ok(out)
    }

    /// Call returning the first result (`call(fun, a, b, c)`).
    pub fn call1(&mut self, f: &Value, args: &[Value]) -> LuaResult<Value> {
        Ok(self.call(f, args)?.into_iter().next().unwrap_or_default())
    }

    /// `KahluaThread.pcall`: `Ok(results)` or `Err((message, stacktrace))`.
    pub fn pcall(&mut self, f: &Value, args: &[Value]) -> Result<Vec<Value>, (Value, String)> {
        self.pcall_ex(f, args).map_err(|(m, t, _)| (m, t))
    }

    /// `pcall` that also returns the error itself (the Java exception
    /// object the original passes as pcall's fourth result).
    pub fn pcall_ex(
        &mut self,
        f: &Value,
        args: &[Value],
    ) -> Result<Vec<Value>, (Value, String, LuaError)> {
        self.guarded(|t| t.call(f, args))
    }

    /// Runs host code that calls Lua the way `pcall` runs a function: when it
    /// fails, the frames, the stack and the upvalues it left are put back, and
    /// the caller can go on using the thread.
    pub fn guarded<R>(
        &mut self,
        run: impl FnOnce(&mut Self) -> LuaResult<R>,
    ) -> Result<R, (Value, String, LuaError)> {
        let depth = self.frames.len();
        let base = self.top;
        let upv_floor = self.frames.last().map(|f| f.local_base).unwrap_or(0);
        self.guards += 1;
        let ran = run(self);
        self.guards -= 1;
        match ran {
            Ok(v) => {
                // Of calls that failed and whose error `run` did not pass on.
                self.frames.truncate(depth);
                Ok(v)
            }
            Err(e) => {
                self.close_upvalues(upv_floor);
                let mut trace = std::mem::take(&mut self.current.borrow_mut().stack_trace);
                while self.frames.len() > depth {
                    let fr = self.frames.pop().unwrap();
                    trace.push_str(&frame_trace(&fr));
                }
                let _ = self.set_top(base);
                let error = (e.pcall_message(), trace, e);
                self.collect_pending_at_host_boundary();
                Err(error)
            }
        }
    }

    // Native callbacks can nest calls even without a Lua execute loop. All
    // three conditions are required before draining a queued GC request.
    fn collect_pending_at_host_boundary(&self) {
        if self.top == 0 && self.frames.is_empty() && self.exec_level == 0 {
            crate::gc::collect_pending();
        }
    }

    /// Call the function at `stack[base]` with `nargs` arguments above it.
    /// Results are left at `stack[base..base+n]`; returns `n`.
    pub(crate) fn call_at(&mut self, base: usize, nargs: usize) -> LuaResult<usize> {
        let f = self.stack[base].clone();
        match f {
            // KahluaThread.call(int) wraps exceptions from a directly called
            // Java function as "<class> <message> in <function>".
            Value::Native(nf) => self.call_native(&nf, base + 1, base, nargs).map_err(|e| {
                // Rust host access/capability faults are a separate transport
                // domain. A native metamethod must not turn one into a Java
                // exception that an outer native file-error catch can swallow.
                if matches!(e.diagnostic(), LuaError::Runtime { class, .. } if class.starts_with("pz.host.")) {
                    return e;
                }
                e.map_diagnostic(|diagnostic| {
                    let (class, msg) = match diagnostic {
                        LuaError::Kahlua(v) => ("se.krka.kahlua.vm.KahluaException", java_value_of(&v)),
                        LuaError::Runtime { message, class } => (class, message),
                        LuaError::WithCause { .. } => unreachable!("leaf diagnostic"),
                    };
                    LuaError::runtime(format!("{class} {msg} in {}", nf.name))
                })
            }),
            Value::Closure(c) => {
                self.push_frame(c, base + 1, base, nargs, false)?;
                self.execute()?;
                Ok(self.top - base)
            }
            Value::Nil => Err(LuaError::runtime("tried to call nil")),
            _ => {
                // __call through the metatable, with the object as first arg.
                let mf = self.get_meta_op(&f, "__call")?;
                if mf.is_function() {
                    self.set_top(base + nargs + 1)?;
                    self.stack.copy_within_values(base, base + 1, nargs + 1);
                    self.stack[base] = mf;
                    self.call_at(base, nargs + 1)
                } else {
                    Err(LuaError::runtime("tried to call a non-function"))
                }
            }
        }
    }

    fn call_native(
        &mut self,
        f: &Rc<NativeFunction>,
        local_base: usize,
        return_base: usize,
        nargs: usize,
    ) -> LuaResult<usize> {
        if self.frames.len() >= MAX_CALL_FRAMES {
            return Err(LuaError::runtime("Stack overflow"));
        }
        self.frames.push(CallFrame {
            closure: None,
            native: Some(f.clone()),
            pc: 0,
            local_base,
            return_base,
            n_arguments: nargs,
            from_lua: false,
            restore_top: false,
        });
        let (depth, level, guards, pcalls, current) =
            (self.frames.len(), self.exec_level, self.guards, self.forgive.pcalls, self.current.clone());
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut call = NativeCall {
                thread: &mut *self,
                base: local_base,
                nargs,
            };
            (f.f)(&mut call)
        }));
        let r = match ran {
            Ok(r) => r,
            // A fault of the engine in one function is an error of that
            // call, like an exception of the original's, not the game's end.
            Err(panic) => {
                if !Rc::ptr_eq(&self.current, &current) {
                    self.switch_to(&current);
                }
                self.frames.truncate(depth);
                self.exec_level = level;
                self.guards = guards;
                self.forgive.pcalls = pcalls;
                let why = panic.downcast_ref::<String>().map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied()).unwrap_or("?");
                Err(LuaError::runtime(format!("Cuarentena: fallo del motor en {}: {why}", f.name)))
            }
        };
        let n = match r {
            Ok(n) => n,
            Err(e) => {
                // The native frame stays for the error handler to unwind.
                return Err(e);
            }
        };
        let top = self.top;
        let actual = top.saturating_sub(n);
        for i in 0..n {
            self.stack[return_base + i] = self.stack[actual + i].clone();
        }
        self.set_top(return_base + n)?;
        // Its own, and those of calls it made that failed and it let pass.
        self.frames.truncate(depth - 1);
        Ok(n)
    }

    fn push_frame(
        &mut self,
        c: Rc<LuaClosure>,
        local_base: usize,
        return_base: usize,
        nargs: usize,
        from_lua: bool,
    ) -> LuaResult<()> {
        if self.frames.len() >= MAX_CALL_FRAMES {
            return Err(LuaError::runtime("Stack overflow"));
        }
        let p = &c.prototype;
        let (max, is_vararg, num_params) = (p.max_stack_size as usize, p.is_vararg, p.num_params as usize);
        let mut frame = CallFrame {
            closure: Some(c),
            native: None,
            pc: 0,
            local_base,
            return_base,
            n_arguments: nargs,
            from_lua,
            restore_top: false,
        };
        // LuaCallFrame.init
        if is_vararg {
            frame.local_base += nargs;
            self.set_top(frame.local_base + max)?;
            let to_copy = nargs.min(num_params);
            for i in 0..to_copy {
                self.stack[frame.local_base + i] = self.stack[frame.local_base - nargs + i].clone();
            }
        } else {
            self.set_top(local_base + max)?;
            // stackClear(numParams, nArguments)
            for i in num_params..=nargs {
                if local_base + i < self.stack.len() {
                    self.stack[local_base + i] = Value::Nil;
                }
            }
        }
        self.frames.push(frame);
        Ok(())
    }

    // ---- upvalues ----

    fn find_upvalue(&mut self, index: usize) -> UpValueRef {
        let mut i = self.open_upvalues.len();
        while i > 0 {
            let uv = &self.open_upvalues[i - 1];
            let idx = match &*uv.borrow() {
                UpValue::Open { index, .. } => *index,
                UpValue::Closed(_) => usize::MAX,
            };
            if idx == index {
                return uv.clone();
            }
            if idx < index {
                break;
            }
            i -= 1;
        }
        let uv = UpValue::open(self.current.clone(), index);
        self.open_upvalues.insert(i, uv.clone());
        uv
    }

    pub(crate) fn close_upvalues(&mut self, close_index: usize) {
        while let Some(uv) = self.open_upvalues.last() {
            let idx = match &*uv.borrow() {
                UpValue::Open { index, .. } => *index,
                UpValue::Closed(_) => 0,
            };
            if idx < close_index {
                return;
            }
            let uv = self.open_upvalues.pop().unwrap();
            let v = self.stack.get(idx).cloned().unwrap_or_default();
            *uv.borrow_mut() = UpValue::Closed(v);
        }
    }

    fn upvalue_get(&self, uv: &UpValueRef) -> Value {
        match &*uv.borrow() {
            UpValue::Closed(v) => v.clone(),
            UpValue::Open { coroutine, index } => {
                if Rc::ptr_eq(coroutine, &self.current) {
                    self.stack[*index].clone()
                } else {
                    coroutine
                        .borrow()
                        .stack
                        .get(*index)
                        .cloned()
                        .unwrap_or_default()
                }
            }
        }
    }

    fn upvalue_set(&mut self, uv: &UpValueRef, v: Value) {
        let mut b = uv.borrow_mut();
        match &mut *b {
            UpValue::Closed(c) => *c = v,
            UpValue::Open { coroutine, index } => {
                if Rc::ptr_eq(coroutine, &self.current) {
                    self.stack[*index] = v;
                } else if let Some(slot) = coroutine.borrow_mut().stack.get_mut(*index) {
                    *slot = v;
                }
            }
        }
    }

    // ---- metatables and indexing ----

    /// `getmetatable(o, raw=true)`. A borrowed body is an explicit host
    /// error, never an absent metatable.
    pub fn raw_metatable(&self, o: &Value) -> LuaResult<Option<TableRef>> {
        let class = |name: &str| -> LuaResult<Option<TableRef>> {
            Ok(self
                .class_metatables
                .try_rawget_name(name)
                .map_err(table_access_error)?
                .as_table()
                .cloned())
        };
        match o {
            Value::Nil => Ok(None),
            Value::Table(t) => t.try_metatable().map_err(table_access_error),
            Value::Str(_) => class("java.lang.String"),
            Value::Num(_) => class("java.lang.Double"),
            Value::Bool(_) => class("java.lang.Boolean"),
            Value::Object(obj) => {
                if let Some(m) = class(obj.class_name())? {
                    return Ok(Some(m));
                }
                for c in obj.super_classes() {
                    if let Some(m) = class(c)? {
                        return Ok(Some(m));
                    }
                }
                Ok(None)
            }
            Value::Coroutine(_) => class("se.krka.kahlua.vm.Coroutine"),
            Value::Closure(_) | Value::Native(_) => Ok(None),
        }
    }

    /// `getmetatable(o, raw=false)`: honours `__metatable`.
    pub fn metatable(&self, o: &Value) -> LuaResult<Value> {
        match self.raw_metatable(o)? {
            Some(m) => {
                let mm = m
                    .try_rawget_name("__metatable")
                    .map_err(table_access_error)?;
                Ok(if mm.is_nil() { Value::Table(m) } else { mm })
            }
            None => Ok(Value::Nil),
        }
    }

    pub fn get_meta_op(&self, o: &Value, op: &str) -> LuaResult<Value> {
        match self.raw_metatable(o)? {
            Some(m) => m.try_rawget_name(op).map_err(table_access_error),
            None => Ok(Value::Nil),
        }
    }

    fn get_bin_meta_op(&self, a: &Value, b: &Value, op: &str) -> LuaResult<Value> {
        let m = self.get_meta_op(a, op)?;
        if !m.is_nil() {
            return Ok(m);
        }
        self.get_meta_op(b, op)
    }

    fn get_comp_meta_op(&self, a: &Value, b: &Value, op: &str) -> LuaResult<Value> {
        let (Some(m1), Some(m2)) = (self.raw_metatable(a)?, self.raw_metatable(b)?) else {
            return Ok(Value::Nil);
        };
        let o1 = m1.try_rawget_name(op).map_err(table_access_error)?;
        let o2 = m2.try_rawget_name(op).map_err(table_access_error)?;
        Ok(if o1.is_nil() || !o1.raw_equals(&o2) {
            Value::Nil
        } else {
            o1
        })
    }

    /// `KahluaThread.tableget`.
    pub fn table_get(&mut self, table: &Value, key: &Value) -> LuaResult<Value> {
        self.table_get_wanted(table, key, None)
    }

    /// The same, `wanted` being the constant's where the key is one.
    fn table_get_wanted(&mut self, table: &Value, key: &Value, wanted: Option<&Wanted>) -> LuaResult<Value> {
        let mut inherited: Option<Value> = None;
        for _ in 0..MAX_INDEX_RECURSION {
            let cur = inherited.as_ref().unwrap_or(table);
            if let Value::Table(t) = cur {
                let r = match wanted {
                    Some(wanted) => t.try_rawget_constant(key, wanted),
                    None => t.try_rawget(key),
                };
                let r = r.map_err(table_access_error)?;
                if !r.is_nil() {
                    return Ok(r);
                }
            }
            let meta = self.get_meta_op(cur, "__index")?;
            if meta.is_nil() {
                if matches!(cur, Value::Table(_)) {
                    if let (Value::Object(o), Value::Str(k), Some(h)) = (table, key, self.on_missing_member.as_mut()) {
                        return Ok(h(o.class_name(), k).unwrap_or(Value::Nil));
                    }
                    return Ok(Value::Nil);
                }
                let msg = format!(
                    "attempted index: {} of non-table: {}",
                    java_value_of(key),
                    java_value_of(cur)
                );
                self.log_error(&format!(
                    "-------------------------------------------------------------\n{msg}"
                ));
                return Err(LuaError::runtime(msg));
            }
            if meta.is_function() {
                // The original passes the starting object, not `cur`.
                return self.call1(&meta, &[table.clone(), key.clone()]);
            }
            inherited = Some(meta);
        }
        Err(LuaError::runtime("loop in gettable"))
    }

    /// `KahluaThread.tableSet`.
    pub fn table_set(&mut self, table: &Value, key: &Value, value: Value) -> LuaResult<()> {
        let result = self.table_set_value(table, key, &value);
        // The owned input may be its last host reference, even when a held
        // table rejects the write or the native operation ignores a nil key.
        crate::gc::retire_value(value);
        result
    }

    fn table_set_value(&mut self, table: &Value, key: &Value, value: &Value) -> LuaResult<()> {
        let mut inherited: Option<Value> = None;
        for _ in 0..MAX_INDEX_RECURSION {
            let cur = inherited.as_ref().unwrap_or(table);
            let meta;
            if let Value::Table(t) = cur {
                if !t.try_rawget(key).map_err(table_access_error)?.is_nil() {
                    table_raw_set(t, key, value)?;
                    return Ok(());
                }
                meta = self.get_meta_op(cur, "__newindex")?;
                if meta.is_nil() {
                    table_raw_set(t, key, value)?;
                    return Ok(());
                }
            } else {
                meta = self.get_meta_op(cur, "__newindex")?;
                if meta.is_nil() {
                    return Err(LuaError::runtime("attempted index of non-table"));
                }
            }
            if meta.is_function() {
                self.call(&meta, &[table.clone(), key.clone(), value.clone()])?;
                return Ok(());
            }
            inherited = Some(meta);
        }
        Err(LuaError::runtime("loop in settable"))
    }

    // ---- tostring ----

    /// `KahluaUtil.tostring`.
    pub fn tostring(&mut self, o: &Value) -> LuaResult<String> {
        match o {
            Value::Nil => return Ok("nil".into()),
            Value::Str(s) => return Ok(s.to_string()),
            Value::Num(n) => return Ok(number_to_string(*n)),
            Value::Bool(b) => return Ok(if *b { "true" } else { "false" }.into()),
            Value::Closure(_) => return Ok(format!("closure 0x{}", identity_hash(o))),
            Value::Native(_) => return Ok(format!("function 0x{}", identity_hash(o))),
            _ => {}
        }
        if let Value::Table(_) = o {
            let m = self.table_get(o, &Value::str("tostring"))?;
            if m.is_function() {
                let r = self.call1(&m, std::slice::from_ref(o))?;
                return Ok(java_value_of(&r));
            }
        }
        let f = self.get_meta_op(o, "__tostring")?;
        if !f.is_nil() {
            let r = self.call1(&f, std::slice::from_ref(o))?;
            return Ok(java_value_of(&r));
        }
        if let Value::Table(t) = o {
            let mut s = self.table_to_string(o)?;
            s.push_str("{ ");
            let mut any = false;
            for (k, v) in t.try_entries().map_err(table_access_error)? {
                if any {
                    s.push_str(", ");
                }
                any = true;
                let ks = if matches!(k, Value::Table(_)) {
                    self.table_to_string(&k)?
                } else {
                    self.tostring(&k)?
                };
                s.push_str(&ks);
                s.push('=');
                let vs = if matches!(v, Value::Table(_)) {
                    self.table_to_string(&v)?
                } else {
                    self.tostring(&v)?
                };
                s.push_str(&vs);
            }
            s.push_str(" }");
            return Ok(s);
        }
        Ok(java_value_of(o))
    }

    fn table_to_string(&mut self, o: &Value) -> LuaResult<String> {
        let ty = self.table_get(o, &Value::str("Type"))?;
        Ok(match ty {
            Value::Str(s) => format!("{} 0x{}", s, identity_hash(o)),
            _ => format!("{} 0x{}", o.type_name(), identity_hash(o)),
        })
    }

    pub(crate) fn log_error(&mut self, s: &str) {
        (self.log)(s);
    }

    // ---- arithmetic helpers ----

    fn arith(&mut self, op: u32, b: &Value, c: &Value, closure: &LuaClosure) -> LuaResult<Value> {
        if let (Some(x), Some(y)) = (raw_tonumber(b), raw_tonumber(c)) {
            return Ok(Value::Num(primitive_math(x, y, op)));
        }
        let name = meta_op_name(op);
        let mf = self.get_bin_meta_op(b, c, name)?;
        if mf.is_nil() {
            return Err(LuaError::runtime(format!(
                "{name} not defined for operands in {}",
                closure_name(closure)
            )));
        }
        self.call1(&mf, &[b.clone(), c.clone()])
    }

    // ---- interpreter loop ----

    pub(crate) fn frame(&self) -> &CallFrame {
        self.frames.last().unwrap()
    }

    #[inline]
    fn rk<'a>(&'a self, base: usize, k: &'a [Value], x: usize) -> Value {
        self.rk_ref(base, k, x).clone()
    }

    #[inline]
    fn rk_ref<'a>(&'a self, base: usize, k: &'a [Value], x: usize) -> &'a Value {
        if x >= 256 {
            &k[x - 256]
        } else {
            &self.stack[base + x]
        }
    }

    /// `table[key]` where the table itself has it: most reads.
    #[inline]
    fn own_get(table: &Value, key: &Value, wanted: Option<&Wanted>) -> Option<Value> {
        let Value::Table(t) = table else { return None };
        if key.is_nil() {
            return None;
        }
        let body = t.0.try_borrow().ok()?;
        match wanted {
            Some(wanted) => body.own_constant(key, wanted).cloned(),
            None => body.own(key).cloned(),
        }
    }

    /// Run Lua frames until the frame that was on top when entered returns
    /// (`luaMainloop`).
    pub(crate) fn execute(&mut self) -> LuaResult<()> {
        self.exec_level += 1;
        if self.exec_level == 1 {
            self.forgive.used = 0;
        }
        let r = loop {
            match self.run_frame() {
                Ok(Flow::Next | Flow::Continue) => {}
                Ok(Flow::Return) => break Ok(()),
                Err(e) => {
                    if self.first_time_here(&e) {
                        self.log_mainloop_error(&e);
                    }
                    if self.forgive_error(&e) {
                        continue;
                    }
                    self.unwind_on_error();
                    break Err(e);
                }
            }
        };
        self.exec_level -= 1;
        r
    }

    /// Error handler of `luaMainloop`: pop frames down to and including the
    /// entry frame of this loop invocation, recording the stack trace.
    fn unwind_on_error(&mut self) {
        let mut last_base = None;
        while let Some(fr) = self.frames.pop() {
            let t = frame_trace(&fr);
            self.current.borrow_mut().stack_trace.push_str(&t);
            last_base = Some(fr.local_base);
            if !fr.from_lua {
                break;
            }
        }
        if let Some(b) = last_base {
            self.close_upvalues(b);
        }
    }

    /// Runs the frame on top until another one is ([`Flow::Continue`]) or
    /// this `execute` is over ([`Flow::Return`]).
    fn run_frame(&mut self) -> LuaResult<Flow> {
        let (closure, base) = {
            let f = self.frame();
            (f.closure.clone().unwrap(), f.local_base)
        };
        let proto = &*closure.prototype;
        let k = &proto.constants[..];
        let wanted = proto.wanted();
        // Those of the operands that are constants.
        let wants = |x: usize| if x >= 256 { wanted.get(x - 256) } else { None };
        loop {
            let op = {
                let f = self.frames.last_mut().unwrap();
                f.pc += 1;
                proto.code[f.pc - 1]
            };
            match op & 63 {
                OP_MOVE => {
                    let v = self.stack[base + b9(op)].clone();
                    self.stack[base + a8(op)] = v;
                }
                OP_LOADK => self.stack[base + a8(op)] = k[bx(op)].clone(),
                OP_LOADBOOL => {
                    self.stack[base + a8(op)] = Value::Bool(b9(op) != 0);
                    if c9(op) != 0 {
                        self.frames.last_mut().unwrap().pc += 1;
                    }
                }
                OP_LOADNIL => {
                    for i in a8(op)..=b9(op) {
                        self.stack[base + i] = Value::Nil;
                    }
                }
                OP_GETUPVAL => {
                    let v = self.upvalue_get(&closure.upvalues[b9(op)]);
                    self.stack[base + a8(op)] = v;
                }
                OP_GETGLOBAL => {
                    let env = Value::Table(closure.env.borrow().clone());
                    let name = wanted.get(bx(op));
                    let v = match Self::own_get(&env, &k[bx(op)], name) {
                        Some(v) => v,
                        None => self.table_get_wanted(&env, &k[bx(op)], name)?,
                    };
                    if v.is_nil() {
                        if let (Some(h), Value::Str(name)) =
                            (self.on_missing_global.as_mut(), &k[bx(op)])
                        {
                            h(name);
                        }
                    }
                    self.stack[base + a8(op)] = v;
                }
                OP_GETTABLE => {
                    let (t, key) = (&self.stack[base + b9(op)], self.rk_ref(base, k, c9(op)));
                    let name = wants(c9(op));
                    let v = match Self::own_get(t, key, name) {
                        Some(v) => v,
                        None => {
                            let (t, key) = (t.clone(), key.clone());
                            self.table_get_wanted(&t, &key, name)?
                        }
                    };
                    self.stack[base + a8(op)] = v;
                }
                OP_SETGLOBAL => {
                    let v = self.stack[base + a8(op)].clone();
                    let key = &k[bx(op)];
                    if let (Value::Closure(c), Value::Str(s)) = (&v, key) {
                        *c.debug_name.borrow_mut() = Some(s.clone());
                    }
                    let env = Value::Table(closure.env.borrow().clone());
                    self.table_set(&env, key, v)?;
                }
                OP_SETUPVAL => {
                    let v = self.stack[base + a8(op)].clone();
                    self.upvalue_set(&closure.upvalues[b9(op)], v);
                }
                OP_SETTABLE => {
                    let mut v = self.rk(base, k, c9(op));
                    if let (Some(name), Value::Table(t)) = (wants(b9(op)), &self.stack[base + a8(op)]) {
                        match t.replace_constant(&k[b9(op) - 256], name, v) {
                            Ok(old) => {
                                crate::gc::retire_value(old);
                                continue;
                            }
                            Err(back) => v = back,
                        }
                    }
                    let t = self.stack[base + a8(op)].clone();
                    let key = self.rk(base, k, b9(op));
                    self.table_set(&t, &key, v)?;
                }
                OP_NEWTABLE => self.stack[base + a8(op)] = Value::Table(TableRef::new()),
                OP_SELF => {
                    let key = self.rk(base, k, c9(op));
                    let obj = self.stack[base + b9(op)].clone();
                    let f = self.table_get_wanted(&obj, &key, wants(c9(op)))?;
                    let a = a8(op);
                    self.stack[base + a] = f;
                    self.stack[base + a + 1] = obj;
                }
                OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_MOD | OP_POW => {
                    let r = match (self.rk_ref(base, k, b9(op)), self.rk_ref(base, k, c9(op))) {
                        (Value::Num(b), Value::Num(c)) => Value::Num(primitive_math(*b, *c, op & 63)),
                        (b, c) => {
                            let (b, c) = (b.clone(), c.clone());
                            self.arith(op & 63, &b, &c, &closure)?
                        }
                    };
                    self.stack[base + a8(op)] = r;
                }
                OP_UNM => {
                    let b = self.stack[base + b9(op)].clone();
                    let r = match raw_tonumber(&b) {
                        Some(n) => Value::Num(-n),
                        None => {
                            let mf = self.get_meta_op(&b, "__unm")?;
                            self.call1(&mf, &[b.clone()])?
                        }
                    };
                    self.stack[base + a8(op)] = r;
                }
                OP_NOT => {
                    let b = self.stack[base + b9(op)].truthy();
                    self.stack[base + a8(op)] = Value::Bool(!b);
                }
                OP_LEN => {
                    let o = self.stack[base + b9(op)].clone();
                    let r = match &o {
                        Value::Table(t) => Value::Num(table_length(t)? as f64),
                        Value::Str(s) => Value::Num(java_len(s) as f64),
                        _ => {
                            let f = self.get_meta_op(&o, "__len")?;
                            if f.is_nil() {
                                return Err(LuaError::runtime("__len not defined for operand"));
                            }
                            self.call1(&f, std::slice::from_ref(&o))?
                        }
                    };
                    self.stack[base + a8(op)] = r;
                }
                OP_CONCAT => {
                    let first = b9(op);
                    let mut last = c9(op);
                    let mut res = self.stack[base + last].clone();
                    while first < last {
                        last -= 1;
                        let mut lastc = last + 1; // index one past the run to merge
                        if let Some(rs) = raw_tostring(&res) {
                            let mut n = 0;
                            let mut pos = last as isize;
                            while first as isize <= pos {
                                if raw_tostring(&self.stack[base + pos as usize]).is_none() {
                                    break;
                                }
                                n += 1;
                                pos -= 1;
                            }
                            if n > 0 {
                                let mut s = String::new();
                                for i in (last + 1 - n)..=last {
                                    s.push_str(&raw_tostring(&self.stack[base + i]).unwrap());
                                }
                                s.push_str(&rs);
                                res = Value::from(s);
                                lastc = last + 1 - n;
                                if lastc == first {
                                    break;
                                }
                            }
                        }
                        // `last` now indexes the left operand that is not a string.
                        let left_idx = lastc - 1;
                        if left_idx < first {
                            break;
                        }
                        let left = self.stack[base + left_idx].clone();
                        let mf = self.get_bin_meta_op(&left, &res, "__concat")?;
                        if mf.is_nil() {
                            return Err(LuaError::runtime(format!(
                                "__concat not defined for operands: {} and {}",
                                java_value_of(&left),
                                java_value_of(&res)
                            )));
                        }
                        res = self.call1(&mf, &[left, res.clone()])?;
                        last = left_idx;
                    }
                    self.stack[base + a8(op)] = res;
                }
                OP_JMP => self.jump(sbx(op)),
                OP_EQ | OP_LT | OP_LE => {
                    let opc = op & 63;
                    let a = a8(op);
                    if let (Value::Num(x), Value::Num(y)) =
                        (self.rk_ref(base, k, b9(op)), self.rk_ref(base, k, c9(op)))
                    {
                        let holds = match opc {
                            OP_EQ => x == y,
                            OP_LT => x < y,
                            _ => x <= y,
                        };
                        if holds == (a == 0) {
                            self.frames.last_mut().unwrap().pc += 1;
                        }
                        continue;
                    }
                    let mut bo = self.rk(base, k, b9(op));
                    let mut co = self.rk(base, k, c9(op));
                    let res_bool = match (&bo, &co) {
                        (Value::Str(x), Value::Str(y)) => match opc {
                            OP_EQ => x == y,
                            OP_LT => java_compare(x, y).is_lt(),
                            _ => java_compare(x, y).is_le(),
                        },
                        _ => {
                            if opc == OP_EQ && bo.raw_equals(&co) && !bo.is_nil() && bo.ptr_id() != 0 {
                                true
                            } else {
                                let mut invert = false;
                                let name = meta_op_name(opc);
                                let mut mf = self.get_comp_meta_op(&bo, &co, name)?;
                                if mf.is_nil() && opc == OP_LE {
                                    mf = self.get_comp_meta_op(&bo, &co, "__lt")?;
                                    std::mem::swap(&mut bo, &mut co);
                                    invert = true;
                                }
                                let r = if mf.is_nil() && opc == OP_EQ {
                                    bo.raw_equals(&co)
                                } else {
                                    if mf.is_nil() {
                                        return Err(LuaError::runtime(format!(
                                            "{name} not defined for operand"
                                        )));
                                    }
                                    self.call1(&mf, &[bo.clone(), co.clone()])?.truthy()
                                };
                                if invert {
                                    !r
                                } else {
                                    r
                                }
                            }
                        }
                    };
                    if res_bool == (a == 0) {
                        self.frames.last_mut().unwrap().pc += 1;
                    }
                }
                OP_TEST => {
                    let v = self.stack[base + a8(op)].truthy();
                    if v == (c9(op) == 0) {
                        self.frames.last_mut().unwrap().pc += 1;
                    }
                }
                OP_TESTSET => {
                    let v = self.stack[base + b9(op)].clone();
                    if v.truthy() != (c9(op) == 0) {
                        self.stack[base + a8(op)] = v;
                    } else {
                        self.frames.last_mut().unwrap().pc += 1;
                    }
                }
                OP_CALL => match self.op_call(op, base, &closure)? {
                    Flow::Next => {}
                    flow => return Ok(flow),
                },
                OP_TAILCALL => return self.op_tailcall(op, base),
                OP_RETURN => return self.op_return(op, base),
                OP_FORPREP => {
                    let a = a8(op);
                    let iter = num(&self.stack[base + a]);
                    let step = num(&self.stack[base + a + 2]);
                    self.stack[base + a] = Value::Num(iter - step);
                    self.jump(sbx(op));
                }
                OP_FORLOOP => {
                    let a = a8(op);
                    let step = num(&self.stack[base + a + 2]);
                    let end = num(&self.stack[base + a + 1]);
                    let iter = num(&self.stack[base + a]) + step;
                    self.stack[base + a] = Value::Num(iter);
                    if if step > 0.0 { iter <= end } else { iter >= end } {
                        self.jump(sbx(op));
                        self.stack[base + a + 3] = Value::Num(iter);
                    } else {
                        // clearFromIndex(a)
                        let idx = base + a;
                        if self.top < idx {
                            self.set_top(idx)?;
                        }
                        for v in &mut self.stack[idx..self.top] {
                            *v = Value::Nil;
                        }
                    }
                }
                OP_TFORLOOP => {
                    let a = a8(op);
                    let c = c9(op);
                    if self.forgive.on && self.stack[base + a].is_nil() {
                        // The iterator of a function that is not there.
                        self.frames.last_mut().unwrap().pc += 1;
                        continue;
                    }
                    self.set_top(base + a + 6)?;
                    for i in 0..3 {
                        self.stack[base + a + 3 + i] = self.stack[base + a + i].clone();
                    }
                    self.call_at(base + a + 3, 2)?;
                    // clearFromIndex(a + 3 + c)
                    let idx = base + a + 3 + c;
                    if self.top < idx {
                        self.set_top(idx)?;
                    }
                    for v in &mut self.stack[idx..self.top] {
                        *v = Value::Nil;
                    }
                    self.set_top(base + proto.max_stack_size as usize)?;
                    let v = self.stack[base + a + 3].clone();
                    if !v.is_nil() {
                        self.stack[base + a + 2] = v;
                    } else {
                        self.frames.last_mut().unwrap().pc += 1;
                    }
                }
                OP_SETLIST => {
                    let a = a8(op);
                    let mut b = b9(op);
                    let mut c = c9(op);
                    if b == 0 {
                        b = self.top - (base + a) - 1;
                    }
                    if c == 0 {
                        let f = self.frames.last_mut().unwrap();
                        c = proto.code[f.pc] as usize;
                        f.pc += 1;
                    }
                    let offset = (c - 1) * FIELDS_PER_FLUSH;
                    let Value::Table(t) = self.stack[base + a].clone() else {
                        return Err(LuaError::runtime("SETLIST on non-table"));
                    };
                    for i in 1..=b {
                        table_raw_set(
                            &t,
                            &Value::Num((offset + i) as f64),
                            &self.stack[base + a + i],
                        )?;
                    }
                }
                OP_CLOSE => self.close_upvalues(base + a8(op)),
                OP_CLOSURE => {
                    let a = a8(op);
                    let np = proto.prototypes[bx(op)].clone();
                    let nup = np.num_upvalues as usize;
                    let mut ups = Vec::with_capacity(nup);
                    for _ in 0..nup {
                        let f = self.frames.last_mut().unwrap();
                        let uop = proto.code[f.pc];
                        f.pc += 1;
                        let b = b9(uop);
                        match uop & 63 {
                            OP_MOVE => ups.push(self.find_upvalue(base + b)),
                            _ => ups.push(closure.upvalues[b].clone()),
                        }
                    }
                    let env = closure.env.borrow().clone();
                    self.stack[base + a] = Value::Closure(LuaClosure::with_upvalues(np, env, ups));
                }
                OP_VARARG => {
                    let a = a8(op);
                    let b = b9(op) as isize - 1;
                    self.push_varargs(base, a, b, proto)?;
                }
                _ => return Err(LuaError::runtime(format!("bad opcode {}", op & 63))),
            }
        }
    }

    fn jump(&mut self, off: isize) {
        let f = self.frames.last_mut().unwrap();
        f.pc = (f.pc as isize + off) as usize;
    }

    fn push_varargs(
        &mut self,
        base: usize,
        index: usize,
        n: isize,
        proto: &Prototype,
    ) -> LuaResult<()> {
        let nargs = self.frame().n_arguments;
        let nparams = proto.num_params as usize;
        let mut nvarargs = nargs.saturating_sub(nparams);
        let n = if n == -1 {
            self.set_top(base + index + nvarargs)?;
            nvarargs
        } else {
            n as usize
        };
        if nvarargs > n {
            nvarargs = n;
        }
        let src = base - nargs + nparams;
        for i in 0..nvarargs {
            self.stack[base + index + i] = self.stack[src + i].clone();
        }
        for i in nvarargs..n {
            self.stack[base + index + i] = Value::Nil;
        }
        Ok(())
    }

    fn op_call(&mut self, op: u32, base: usize, closure: &Rc<LuaClosure>) -> LuaResult<Flow> {
        let a = a8(op);
        let b = b9(op);
        let c = c9(op);
        let mut nargs = b as isize - 1;
        if nargs != -1 {
            self.set_top(base + a + nargs as usize + 1)?;
        } else {
            nargs = (self.top - base - a - 1) as isize;
        }
        let mut nargs = nargs as usize;
        self.frames.last_mut().unwrap().restore_top = c != 0;
        let mut local_base = base + a + 1;
        let return_base = base + a;
        let mut fun = self.stack[base + a].clone();
        if fun.is_nil() && self.forgive_missing(&closure.prototype) {
            self.set_top(return_base)?;
            if c != 0 {
                self.set_top(base + closure.prototype.max_stack_size as usize)?;
            }
            return Ok(Flow::Next);
        }
        if fun.is_nil() {
            let name = closure
                .debug_name
                .borrow()
                .clone()
                .or_else(|| closure.prototype.name.clone())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "unknown".into());
            return Err(LuaError::runtime(format!(
                "Object tried to call nil in {name}"
            )));
        }
        if !fun.is_function() {
            let m = self.get_meta_op(&fun, "__call")?;
            if m.is_nil() {
                return Err(LuaError::runtime(format!(
                    "Object {} did not have __call metatable set",
                    java_value_of(&fun)
                )));
            }
            local_base = return_base;
            nargs += 1;
            fun = m;
        }
        match fun {
            Value::Closure(lc) => {
                self.push_frame(lc, local_base, return_base, nargs, true)?;
                return Ok(Flow::Continue);
            }
            Value::Native(nf) => {
                self.call_native(&nf, local_base, return_base, nargs)?;
                if self.current.borrow().yielded.is_some() {
                    self.current.borrow_mut().yield_return_base = Some(return_base);
                    return Ok(Flow::Return);
                }
                if c != 0 {
                    self.set_top(base + closure.prototype.max_stack_size as usize)?;
                }
            }
            other => {
                return Err(LuaError::runtime(format!(
                    "Tried to call a non-function: {}",
                    java_value_of(&other)
                )))
            }
        }
        Ok(Flow::Next)
    }

    fn op_tailcall(&mut self, op: u32, base: usize) -> LuaResult<Flow> {
        self.close_upvalues(base);
        let a = a8(op);
        let b = b9(op);
        let mut nargs = b as isize - 1;
        if nargs == -1 {
            nargs = (self.top - base - a - 1) as isize;
        }
        let mut nargs = nargs as usize;
        self.frames.last_mut().unwrap().restore_top = false;
        let fun_obj = self.stack[base + a].clone();
        let return_base = self.frame().return_base;
        if fun_obj.is_nil() {
            let proto = self.frame().closure.as_ref().unwrap().prototype.clone();
            if !self.forgive_missing(&proto) {
                return Err(LuaError::runtime(""));
            }
            self.set_top(return_base)?;
            return self.leave_frame();
        }
        let mut local_base = return_base + 1;
        let fun = if fun_obj.is_function() {
            fun_obj.clone()
        } else {
            let m = self.get_meta_op(&fun_obj, "__call")?;
            if m.is_nil() {
                return Err(LuaError::runtime(
                    "Object did not have __call metatable set",
                ));
            }
            local_base = return_base;
            nargs += 1;
            m
        };
        // stackCopy(base + a, returnBase, nArguments + 1)
        for i in 0..=nargs {
            self.stack[return_base + i] = self.stack[base + a + i].clone();
        }
        self.set_top(return_base + nargs + 1)?;
        if fun_obj.is_function() {
            // The callee sits at return_base already.
        } else {
            self.stack[return_base] = fun.clone();
        }
        match fun {
            Value::Closure(lc) => {
                let from_lua = self.frame().from_lua;
                self.frames.pop();
                self.push_frame(lc, local_base, return_base, nargs, from_lua)?;
                Ok(Flow::Continue)
            }
            Value::Native(nf) => {
                self.call_native(&nf, local_base, return_base, nargs)?;
                let fr = self.frames.pop().unwrap();
                if !fr.from_lua {
                    return Ok(Flow::Return);
                }
                if self.frame().restore_top {
                    let max = self
                        .frame()
                        .closure
                        .as_ref()
                        .unwrap()
                        .prototype
                        .max_stack_size as usize;
                    let lb = self.frame().local_base;
                    self.set_top(lb + max)?;
                }
                Ok(Flow::Continue)
            }
            other => Err(LuaError::runtime(format!(
                "Tried to call a non-function: {}",
                java_value_of(&other)
            ))),
        }
    }

    fn op_return(&mut self, op: u32, base: usize) -> LuaResult<Flow> {
        let a = a8(op);
        let mut b = b9(op) as isize - 1;
        self.close_upvalues(base);
        if b == -1 {
            b = (self.top - base - a) as isize;
        }
        let b = b as usize;
        let return_base = self.frame().return_base;
        for i in 0..b {
            self.stack[return_base + i] = self.stack[base + a + i].clone();
        }
        self.set_top(return_base + b)?;
        self.leave_frame()
    }

    /// Back to the caller of the frame on top, whose results are in place.
    fn leave_frame(&mut self) -> LuaResult<Flow> {
        let fr = self.frames.pop().unwrap();
        if !fr.from_lua {
            return Ok(Flow::Return);
        }
        let caller = self.frame();
        if caller.restore_top {
            let max = caller.closure.as_ref().unwrap().prototype.max_stack_size as usize;
            let lb = caller.local_base;
            self.set_top(lb + max)?;
        }
        Ok(Flow::Continue)
    }

    // ---- coroutines ----

    /// Swap the running coroutine's state out and `co`'s in.
    fn switch_to(&mut self, co: &CoroutineRef) {
        {
            let mut cur = self.current.borrow_mut();
            cur.stack = std::mem::take(&mut self.stack);
            cur.top = self.top;
            cur.frames = std::mem::take(&mut self.frames);
            cur.open_upvalues = std::mem::take(&mut self.open_upvalues);
        }
        {
            let mut n = co.borrow_mut();
            self.stack = std::mem::take(&mut n.stack);
            if self.stack.is_empty() {
                self.stack = vec![Value::Nil; 64];
            }
            self.top = n.top;
            self.frames = std::mem::take(&mut n.frames);
            self.open_upvalues = std::mem::take(&mut n.open_upvalues);
        }
        self.current = co.clone();
    }

    /// `coroutine.create`.
    pub fn create_coroutine(&self, f: Rc<LuaClosure>) -> CoroutineRef {
        let env = f.env.borrow().clone();
        let mut stack = vec![Value::Nil; 64];
        stack[0] = Value::Closure(f);
        Rc::new(RefCell::new(Coroutine {
            stack,
            top: 1,
            env: Some(env),
            ..Default::default()
        }))
    }

    pub fn coroutine_status(&self, co: &CoroutineRef) -> &'static str {
        if Rc::ptr_eq(co, &self.current) {
            return "running";
        }
        match co.borrow().status {
            CoStatus::Suspended => "suspended",
            CoStatus::Running => "running",
            CoStatus::Normal => "normal",
            CoStatus::Dead => "dead",
        }
    }

    pub fn current_coroutine(&self) -> Option<CoroutineRef> {
        if Rc::ptr_eq(&self.current, &self.root) {
            None
        } else {
            Some(self.current.clone())
        }
    }

    /// `coroutine.resume`: `Ok(values)` when it yields or returns,
    /// `Err((message, trace))` when it errors.
    pub fn resume(
        &mut self,
        co: &CoroutineRef,
        args: &[Value],
    ) -> LuaResult<Result<Vec<Value>, (Value, String)>> {
        let status = self.coroutine_status(co);
        if status != "suspended" {
            return Err(LuaError::runtime(format!(
                "Can not resume coroutine that is in status: {status}"
            )));
        }
        let parent = self.current.clone();
        parent.borrow_mut().status = CoStatus::Normal;
        co.borrow_mut().parent = Some(parent.clone());
        co.borrow_mut().status = CoStatus::Running;
        self.switch_to(co);
        let started = std::mem::replace(&mut co.borrow_mut().started, true);
        co.borrow_mut().resume_level = self.exec_level + 1;
        let result = if !started {
            // First resume: call the body with the arguments.
            self.set_top(1 + args.len())?;
            for (i, a) in args.iter().enumerate() {
                self.stack[1 + i] = a.clone();
            }
            match self.call_at(0, args.len()) {
                Ok(n) => Ok(self.stack[0..n].to_vec()),
                Err(e) => Err(e),
            }
        } else {
            // Resumed after a yield: the resume arguments are the results
            // of the pending yield call.
            let pending = self.frames.last().cloned();
            let rb = co.borrow_mut().yield_return_base.take().unwrap_or(self.top);
            self.set_top(rb + args.len())?;
            for (i, a) in args.iter().enumerate() {
                self.stack[rb + i] = a.clone();
            }
            if let Some(f) = pending {
                if f.restore_top {
                    let max = f.closure.as_ref().unwrap().prototype.max_stack_size as usize;
                    self.set_top(f.local_base + max)?;
                }
            }
            match self.execute_coroutine_body() {
                Ok(()) => Ok(self.stack[0..self.top].to_vec()),
                Err(e) => Err(e),
            }
        };
        let yielded = co.borrow_mut().yielded.take();
        let out = match (result, yielded) {
            (_, Some(vals)) => {
                co.borrow_mut().status = CoStatus::Suspended;
                Ok(vals)
            }
            (Ok(vals), None) => {
                co.borrow_mut().status = CoStatus::Dead;
                Ok(vals)
            }
            (Err(e), None) => {
                co.borrow_mut().status = CoStatus::Dead;
                let trace = std::mem::take(&mut co.borrow_mut().stack_trace);
                let msg = match e.diagnostic() {
                    LuaError::Kahlua(v) => v.clone(),
                    LuaError::Runtime { message, .. } => Value::from(message.clone()),
                    LuaError::WithCause { .. } => unreachable!("leaf diagnostic"),
                };
                Err((msg, trace))
            }
        };
        self.switch_to(&parent);
        parent.borrow_mut().status = CoStatus::Running;
        co.borrow_mut().parent = None;
        Ok(out)
    }

    fn execute_coroutine_body(&mut self) -> LuaResult<()> {
        if self.frames.is_empty() {
            return Ok(());
        }
        self.execute()
    }

    /// `coroutine.yield` from a native called directly by coroutine code.
    pub fn yield_values(&mut self, values: Vec<Value>) -> LuaResult<()> {
        if Rc::ptr_eq(&self.current, &self.root)
            || self.current.borrow().resume_level != self.exec_level
        {
            return Err(LuaError::runtime("Can not yield outside of a coroutine"));
        }
        self.current.borrow_mut().yielded = Some(values);
        Ok(())
    }
}

trait CopyWithin {
    fn copy_within_values(&mut self, src: usize, dst: usize, len: usize);
}
impl CopyWithin for Vec<Value> {
    fn copy_within_values(&mut self, src: usize, dst: usize, len: usize) {
        if dst > src {
            for i in (0..len).rev() {
                self[dst + i] = self[src + i].clone();
            }
        } else {
            for i in 0..len {
                self[dst + i] = self[src + i].clone();
            }
        }
    }
}

fn num(v: &Value) -> f64 {
    match v {
        Value::Num(n) => *n,
        _ => f64::NAN,
    }
}

/// `KahluaThread.primitiveMath`.
pub fn primitive_math(v1: f64, v2: f64, op: u32) -> f64 {
    match op {
        OP_ADD => v1 + v2,
        OP_SUB => v1 - v2,
        OP_MUL => v1 * v2,
        OP_DIV => v1 / v2,
        OP_MOD => {
            if v2 == 0.0 {
                f64::NAN
            } else {
                let ipart = (v1 / v2) as i32; // Java (int) cast: saturating
                v1 - ipart as f64 * v2
            }
        }
        OP_POW => libm::pow(v1, v2),
        _ => 0.0,
    }
}

fn closure_name(c: &LuaClosure) -> String {
    if let Some(n) = c.debug_name.borrow().as_ref() {
        return n.to_string();
    }
    c.prototype.name.as_deref().unwrap_or("unknown").to_string()
}

fn frame_trace(fr: &CallFrame) -> String {
    if let Some(c) = &fr.closure {
        let lines = &c.prototype.lines;
        if fr.pc >= 1 && fr.pc - 1 < lines.len() {
            return format!(
                "at {}:{}\n",
                c.prototype.name.as_deref().unwrap_or("null"),
                lines[fr.pc - 1]
            );
        }
        return String::new();
    }
    match &fr.native {
        Some(n) => format!("at {}\n", n.name),
        None => String::new(),
    }
}
