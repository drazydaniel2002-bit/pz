//! How fast the Lua VM runs the kinds of code the game's own Lua is made
//! of: objects with inherited methods, UI layout arithmetic, lists,
//! strings, closures and calls into the engine.
//!
//! `cargo run --release -p pz-kahlua --example speed -- [filter] [runs]`

use pz_kahlua::{stdlib, TableRef, Thread};
use std::time::Instant;

const CASES: &[(&str, &str)] = &[
    ("methods", "
        local Base = {} Base.__index = Base
        function Base:getX() return self.x end
        function Base:setX(x) self.x = x end
        local Mid = setmetatable({}, Base) Mid.__index = Mid
        local Leaf = setmetatable({}, Mid) Leaf.__index = Leaf
        function Leaf:step() self:setX(self:getX() + 1) return self.x end
        local o = setmetatable({x = 0, y = 0, width = 10, height = 10}, Leaf)
        for i = 1, 300000 do o:step() end
        return o.x"),
    ("arithmetic", "
        local x, y, s = 0.5, 0.25, 0
        for i = 1, 2000000 do
            x = x + y * 0.5
            if x > 100 then x = x - 100 end
            s = s + x % 7
        end
        return s"),
    ("lists", "
        local n = 0
        for r = 1, 40 do
            local t = {}
            for i = 1, 5000 do t[#t + 1] = i * 2 end
            for i = 1, #t do n = n + t[i] end
            for i = 1, 2500 do table.remove(t) end
            n = n + #t
        end
        return n"),
    ("records", "
        local n = 0
        for i = 1, 150000 do
            local r = {x = i, y = i + 1, name = 'item', count = 3}
            r.count = r.count + 1
            n = n + r.x + r.y + r.count
        end
        return n"),
    ("pairs", "
        local t = {}
        for i = 1, 500 do t['key' .. i] = i end
        local n = 0
        for r = 1, 400 do for k, v in table.pairs(t) do n = n + v end end
        return n"),
    ("strings", "
        local n = 0
        for i = 1, 60000 do
            local s = 'Base.' .. tostring(i) .. '_' .. (i % 10)
            if string.sub(s, 1, 5) == 'Base.' then n = n + #s end
        end
        return n"),
    ("closures", "
        local n = 0
        for i = 1, 200000 do
            local f = function(a) n = n + a + i % 3 end
            f(1)
        end
        return n"),
    ("natives", "
        local floor, abs = math.floor, math.abs
        local n = 0
        for i = 1, 600000 do n = abs(n + floor(i / 3)) end
        return n"),
    ("globals", "
        counter = 0
        function bump(by) counter = counter + by end
        for i = 1, 600000 do bump(1) end
        return counter"),
];

fn main() {
    let filter = std::env::args().nth(1).unwrap_or_default();
    let runs: usize = std::env::args().nth(2).map_or(15, |n| n.parse().expect("a number of runs"));
    let mut log_sum = 0.0;
    let mut cases = 0;
    for (name, src) in CASES.iter().filter(|(n, _)| n.contains(&filter)) {
        let env = TableRef::new();
        let mut t = Thread::new(env.clone());
        stdlib::install(&mut t, None).expect("stdlib");
        let f = stdlib::load_string(src, Some(name), env).expect("compiles");
        let mut times: Vec<f64> = (0..runs)
            .map(|_| {
                let start = Instant::now();
                t.call(&f, &[]).expect("runs");
                start.elapsed().as_secs_f64() * 1000.0
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!("{name:<11} {:8.2} ms", times[times.len() / 2]);
        log_sum += times[times.len() / 2].ln();
        cases += 1;
    }
    println!("{:<11} {:8.2} ms", "mean", (log_sum / f64::from(cases)).exp());
}
