//! The Bink 1 video bitstream (`BIKd`..`BIKi`).
//!
//! A frame is up to four planes (alpha, Y, and the two chroma planes, which
//! are Cr first from revision `h` on), each a grid of 8x8 blocks coded on
//! top of the frame before. What the blocks need is not interleaved with
//! them: every row of blocks starts with *bundles*, runs of one kind of
//! value (block types, colours, patterns, motion, DC coefficients, run
//! lengths) long enough for the rows to come, and only DCT coefficients and
//! residues are read block by block.
//!
//! The code words, scan orders and quantisers are the format's; the code
//! that reads them is ours. `examples/compare.rs` checks a file against
//! the planes another decoder wrote.

use std::sync::OnceLock;

use crate::bink::Header;
use crate::yuv::{self, FramePlanes};
use crate::FrameDecoder;

type Fail = &'static str;

/// The code words of the 16 prefix codes of 16 symbols, in reading order.
const CODES: [&str; 16] = [
    "0000 1000 0100 1100 0010 1010 0110 1110 0001 1001 0101 1101 0011 1011 0111 1111",
    "0 1000 11000 10100 11100 10010 11010 10110 11110 11001 10101 11101 10011 11011 10111 11111",
    "00 01 1000 1001 10100 10101 10110 10111 11000 11001 11010 11011 11100 11101 11110 11111",
    "00 010 011 1000 1001 1010 10110 10111 11000 11001 11010 11011 11100 11101 11110 11111",
    "000 001 010 011 1000 1001 1010 1011 11000 11001 11010 11011 11100 11101 11110 11111",
    "000 001 0100 0101 0110 0111 1000 1001 1010 1011 1100 1101 11100 11101 11110 11111",
    "00 0100 0101 0110 0111 1000 1001 1010 1011 1100 11010 11011 11100 11101 11110 11111",
    "0 100 101 11000 11001 11010 110110 110111 111000 111001 111010 111011 111100 111101 111110 111111",
    "0 10 11000 11001 110100 110101 110110 110111 111000 111001 111010 111011 111100 111101 111110 111111",
    "0 100 1010 1011 11000 11001 11010 11011 111000 111001 111010 111011 111100 111101 111110 111111",
    "00 01 100 1010 1011 11000 11001 11010 11011 11100 111010 111011 111100 111101 111110 111111",
    "0 1000 1001 1010 1011 11000 11001 11010 11011 11100 111010 111011 111100 111101 111110 111111",
    "00 01 10 11000 11001 11010 110110 110111 111000 111001 111010 111011 111100 111101 111110 111111",
    "0 100 101 110 111000 111001 111010 111011 1111000 1111001 1111010 1111011 1111100 1111101 1111110 1111111",
    "0 100 101 110 11100 111010 1110110 1110111 1111000 1111001 1111010 1111011 1111100 1111101 1111110 1111111",
    "00 01 100 101 110 111000 111001 111010 111011 111100 1111010 1111011 1111100 1111101 1111110 1111111",
];

/// The orders a run block can be painted in.
const PATTERNS: [&[u8; 64]; 16] = [
    b"08GOWemuvnfXPH912AIQYgowxphZRJB34CKSaiqyzrjbTLD56EMUcks-_tldVNF7",
    b"xwvumnophgfeWXYZRQPOGHIJBA9801234567FEDCKLMNVUTSabcdlkjiqrst_-zy",
    b"PHIQRJB32A9108GOWemuvnfgowxphZYXTLMUVNF76ED54CKSaiqyzrjks-_tldcb",
    b"3B2A1908GOHPIQJRZhYgXfWemunvowpxyqzr-s_tldkcjbiaSKTLUMVNF7E6D5C4",
    b"OPGH890123ABIJQRSTKLCD4567EFMNUVdclkts_-zyrqjibaZYhgpoxwvunmfeXW",
    b"012389ABGHIJOPQRWXYZefghmnopuvwx4567CDEFKLMNSTUVabcdijklqrstyz-_",
    b"67FED5C43B2A9108GOHPIQJRKSLTMUNVdlckbjaiZhYgXfWenmuvwoxpyqzrst_-",
    b"01234567FEDCBA98GHIJKLMNVUTSRQPOWXYZabcdlkjihgfemnopqrst_-zyxwvu",
    b"089123BAIJRQPHGOWefXYZhgonmuvwxpqyz-_tsrjiabckldVNMUTSKLDC456EF7",
    b"OPGH890123ABIJQRSTKLCD4567EFMNUVcdklst-_yzqrijabYZghopwxuvmnefWX",
    b"08192A3BJRIQHPGOWeXfYgZhpxownvmuyqzr-s_tldkcjbiaVNUMTLSKC4D5E6F7",
    b"08GOPQRJB3219HIA4CKSTUVNF765DLMEaiqyz-_tldcbjrskWemuvwxphZYXfnog",
    b"089123BAJRQIHGOPXWefgYZhpxwonvumqyzrs-_tldckjiabTSKLMUVNEF765DC4",
    b"OG80123BJRQPHA9ISKC4567FNVUTLEDMyqiabcdlt_-zrkjsumeWXYZhpxwvngfo",
    b"08912AIHGOPQRJB376EFNMLD54CKSTUV_-stlkjrzyqiabcdumnvwogfeWXYZhpx",
    b"0189GHOPWXefmnuvwxopghYZQRIJAB2345CDKLSTabijqryz-_stklcdUVMNEF67",
];

/// The order of the DCT coefficients.
#[rustfmt::skip]
const SCAN: [u8; 64] = [
     0,  1,  8,  9,  2,  3, 10, 11,  4,  5, 12, 13,  6,  7, 14, 15,
    20, 21, 28, 29, 22, 23, 30, 31, 16, 17, 24, 25, 32, 33, 40, 41,
    34, 35, 42, 43, 48, 49, 56, 57, 50, 51, 58, 59, 18, 19, 26, 27,
    36, 37, 44, 45, 38, 39, 46, 47, 52, 53, 60, 61, 54, 55, 62, 63,
];

/// Quantiser steps in 16ths, by row and column.
#[rustfmt::skip]
const INTRA_STEPS: [u8; 64] = [
    16, 16, 16, 19, 16, 19, 22, 22, 22, 22, 26, 24, 26, 22, 22, 27,
    27, 27, 26, 26, 26, 29, 29, 29, 27, 27, 27, 26, 34, 34, 34, 29,
    29, 29, 27, 27, 37, 34, 34, 32, 32, 29, 29, 38, 37, 35, 35, 34,
    35, 40, 40, 40, 38, 38, 48, 48, 46, 46, 58, 56, 56, 69, 69, 83,
];
#[rustfmt::skip]
const INTER_STEPS: [u8; 64] = [
    16, 17, 17, 18, 18, 18, 19, 19, 19, 19, 20, 20, 20, 20, 20, 21,
    21, 21, 21, 21, 21, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23,
    23, 23, 23, 23, 24, 24, 24, 25, 24, 24, 24, 25, 26, 26, 26, 26,
    25, 27, 27, 27, 27, 27, 28, 28, 28, 28, 30, 30, 30, 31, 31, 33,
];
/// The 16 qualities, as multiples of the steps.
#[rustfmt::skip]
const QUALITY: [(i128, i128); 16] = [
    (1, 1), (4, 3), (5, 3), (2, 1), (8, 3), (7, 2), (4, 1), (5, 1),
    (6, 1), (8, 1), (12, 1), (17, 1), (22, 1), (28, 1), (34, 1), (44, 1),
];
/// Quantisers (by quality, a bit per coefficient) the format rounds up
/// where the exact product rounds down.
#[rustfmt::skip]
const INTER_UP: [u64; 16] = [
    0x0000100000000000, 0x0000800000000000, 0x0000000000000000, 0x0000000020000000,
    0x0000000100000000, 0x0000000000000000, 0x0000000000000000, 0x0000100000000000,
    0x0000000020000000, 0x0800000100000000, 0x0002000040000020, 0x0000100809010800,
    0x0000600020404000, 0x0000003800000000, 0x1000600020100040, 0x200080008a100400,
];
#[rustfmt::skip]
const INTRA_UP: [u64; 16] = [
    0x0000000000000000, 0x0000000000000000, 0x0000000000000000, 0x0000000000000000,
    0x0000000000000000, 0x0000000020000000, 0x0200001000000000, 0x0000000400020040,
    0x0000000000000000, 0x0000000204000004, 0x0000001008000000, 0x0000000224051010,
    0x00020a0040000000, 0x0400001000890490, 0x000070040a0a00ca, 0x0044001400020000,
];
/// `sqrt(2) * cos(k * pi / 16)` (1 for `k` = 0), 30 fraction bits: what the
/// transform leaves for the quantisers to scale.
const SCALE: [i128; 8] =
    [1073741824, 1489322693, 1402911301, 1262586814, 1073741824, 843633538, 581104888, 296244703];

/// A prefix code by its next 7 bits: symbol, and length in the high half.
type Lookup = [u8; 128];

struct Tables {
    codes: [Lookup; 16],
    patterns: [[u8; 64]; 16],
    /// By quality, then in scan order.
    intra: [[i32; 64]; 16],
    inter: [[i32; 64]; 16],
}

fn quantisers(steps: &[u8; 64], up: &[u64; 16]) -> [[i32; 64]; 16] {
    let mut out = [[0; 64]; 16];
    for (q, &(n, d)) in QUALITY.iter().enumerate() {
        for (k, &at) in SCAN.iter().enumerate() {
            let at = usize::from(at);
            let den = d << 48;
            let v = (i128::from(steps[at]) * SCALE[at / 8] * SCALE[at % 8] * n + den / 2) / den;
            out[q][k] = v as i32 + (up[q] >> k & 1) as i32;
        }
    }
    out
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut codes = [[0; 128]; 16];
        for (table, words) in codes.iter_mut().zip(CODES) {
            for (symbol, word) in words.split(' ').enumerate() {
                let low = word.bytes().rev().fold(0usize, |v, b| v << 1 | usize::from(b == b'1'));
                for i in (low..128).step_by(1 << word.len()) {
                    table[i] = symbol as u8 | (word.len() as u8) << 4;
                }
            }
        }
        let digit = |b: u8| match b {
            b'0'..=b'9' => b - b'0',
            b'A'..=b'Z' => b - b'A' + 10,
            b'a'..=b'z' => b - b'a' + 36,
            b'-' => 62,
            _ => 63,
        };
        Tables {
            codes,
            patterns: PATTERNS.map(|p| p.map(digit)),
            intra: quantisers(&INTRA_STEPS, &INTRA_UP),
            inter: quantisers(&INTER_STEPS, &INTER_UP),
        }
    })
}

/// Bits from the low end of each byte. Past the end everything is 0.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    #[inline]
    fn peek(&self) -> u32 {
        let byte = self.at >> 3;
        let word = match self.data.get(byte..byte + 8) {
            Some(b) => u64::from_le_bytes(b.try_into().unwrap()),
            None => {
                let mut b = [0; 8];
                let rest = self.data.get(byte..).unwrap_or(&[]);
                b[..rest.len()].copy_from_slice(rest);
                u64::from_le_bytes(b)
            }
        };
        (word >> (self.at & 7)) as u32
    }

    #[inline]
    fn get(&mut self, n: u32) -> u32 {
        let v = self.peek() & ((1u32 << n) - 1);
        self.at += n as usize;
        v
    }

    #[inline]
    fn bit(&mut self) -> bool {
        self.get(1) != 0
    }

    /// `v` with the sign that follows it.
    #[inline]
    fn signed(&mut self, v: i32) -> i32 {
        if self.bit() {
            -v
        } else {
            v
        }
    }

    fn done(&self) -> bool {
        self.at >= self.data.len() * 8
    }

    /// Planes start at multiples of 32 bits.
    fn align(&mut self) {
        self.at = (self.at + 31) & !31;
    }
}

/// A prefix code whose symbols were given their own order.
#[derive(Clone, Copy)]
struct Code {
    table: usize,
    symbols: [u8; 16],
}

impl Default for Code {
    fn default() -> Self {
        Code { table: 0, symbols: std::array::from_fn(|i| i as u8) }
    }
}

impl Code {
    fn read(bits: &mut Bits<'_>) -> Code {
        let mut code = Code { table: bits.get(4) as usize, ..Default::default() };
        if code.table == 0 {
            return code;
        }
        if bits.bit() {
            // The first symbols one by one, the others in order.
            let given = bits.get(3) as usize + 1;
            let mut used = 0u32;
            for s in &mut code.symbols[..given] {
                *s = bits.get(4) as u8;
                used |= 1 << *s;
            }
            let rest = (0..16u8).filter(|s| used & 1 << s == 0);
            for (slot, s) in code.symbols[given..].iter_mut().zip(rest) {
                *slot = s;
            }
        } else {
            // A merge sort told step by step.
            for step in 0..=bits.get(2) {
                let half = 1usize << step;
                let from = code.symbols;
                for (out, both) in code.symbols.chunks_mut(2 * half).zip(from.chunks(2 * half)) {
                    let (mut a, mut b) = (0, half);
                    for slot in out {
                        let second = a == half || (b < 2 * half && bits.bit());
                        let i = if second { &mut b } else { &mut a };
                        *slot = both[*i];
                        *i += 1;
                    }
                }
            }
        }
        code
    }

    #[inline]
    fn next(&self, bits: &mut Bits<'_>) -> u8 {
        let e = tables().codes[self.table][(bits.peek() & 127) as usize];
        bits.at += usize::from(e >> 4);
        self.symbols[usize::from(e & 15)]
    }
}

/// Values read ahead of the blocks that use them.
#[derive(Default)]
struct Bundle {
    /// The bits of a run's length.
    len_bits: u32,
    code: Code,
    values: Vec<i16>,
    next: usize,
    /// No more runs come for this plane.
    over: bool,
}

impl Bundle {
    fn start(&mut self, count: usize) {
        self.len_bits = usize::BITS - (count + 511).leading_zeros();
        self.values.clear();
        self.next = 0;
        self.over = false;
    }

    /// The length of the next run, when it is time for one.
    fn run(&mut self, bits: &mut Bits<'_>) -> Option<usize> {
        if self.over || self.next < self.values.len() {
            return None;
        }
        let n = bits.get(self.len_bits) as usize;
        self.values.clear();
        self.next = 0;
        self.over = n == 0;
        (n > 0).then_some(n)
    }

    #[inline]
    fn take(&mut self) -> Result<i32, Fail> {
        let v = *self.values.get(self.next).ok_or("a bundle is too short")?;
        self.next += 1;
        Ok(i32::from(v))
    }

    fn small(&mut self, bits: &mut Bits<'_>) {
        let Some(n) = self.run(bits) else { return };
        if bits.bit() {
            let v = bits.get(4) as i16;
            self.values.resize(n, v);
        } else {
            let code = self.code;
            self.values.extend((0..n).map(|_| i16::from(code.next(bits))));
        }
    }

    fn block_types(&mut self, bits: &mut Bits<'_>) -> Result<(), Fail> {
        let Some(n) = self.run(bits) else { return Ok(()) };
        if bits.bit() {
            let v = bits.get(4) as i16;
            self.values.resize(n, v);
            return Ok(());
        }
        let mut last = 0;
        while self.values.len() < n {
            let v = self.code.next(bits);
            if v < 12 {
                last = i16::from(v);
                self.values.push(last);
            } else {
                let to = self.values.len() + [4, 8, 12, 32][usize::from(v - 12)];
                if to > n {
                    return Err("block types run past the end");
                }
                self.values.resize(to, last);
            }
        }
        Ok(())
    }

    fn motion(&mut self, bits: &mut Bits<'_>) {
        let Some(n) = self.run(bits) else { return };
        let one = |bits: &mut Bits<'_>, v: i32| if v == 0 { 0 } else { bits.signed(v) as i16 };
        if bits.bit() {
            let v = bits.get(4) as i32;
            let v = one(bits, v);
            self.values.resize(n, v);
        } else {
            let code = self.code;
            self.values.extend((0..n).map(|_| {
                let v = i32::from(code.next(bits));
                one(bits, v)
            }));
        }
    }

    fn patterns(&mut self, bits: &mut Bits<'_>) {
        let Some(n) = self.run(bits) else { return };
        let code = self.code;
        self.values.extend((0..n).map(|_| {
            let low = code.next(bits);
            i16::from(low | code.next(bits) << 4)
        }));
    }

    /// DC coefficients: a first value, then differences in groups of 8.
    fn dc(&mut self, bits: &mut Bits<'_>, signed: bool) -> Result<(), Fail> {
        let Some(n) = self.run(bits) else { return Ok(()) };
        let mut v = bits.get(11 - u32::from(signed)) as i32;
        if v != 0 && signed {
            v = bits.signed(v);
        }
        self.values.push(v as i16);
        while self.values.len() < n {
            let group = (n - self.values.len()).min(8);
            let size = bits.get(4);
            for _ in 0..group {
                if size > 0 {
                    let d = bits.get(size) as i32;
                    v += if d == 0 { 0 } else { bits.signed(d) };
                    if i32::from(v as i16) != v {
                        return Err("a DC coefficient is too big");
                    }
                }
                self.values.push(v as i16);
            }
        }
        Ok(())
    }
}

/// The colours: the high half of each depends on the one before.
#[derive(Default)]
struct Colours {
    bundle: Bundle,
    high: [Code; 16],
    last: u8,
}

impl Colours {
    fn read(&mut self, bits: &mut Bits<'_>, shifted: bool) {
        let Some(n) = self.bundle.run(bits) else { return };
        let (high, code) = (&self.high, self.bundle.code);
        let last = &mut self.last;
        let mut one = |bits: &mut Bits<'_>| {
            *last = high[usize::from(*last)].next(bits);
            let v = *last << 4 | code.next(bits);
            if !shifted {
                return i16::from(v);
            }
            // Before revision `i` a colour is a sign and a size around 128.
            let size = i16::from(v & 0x7f);
            128 + if v & 0x80 != 0 { -size } else { size }
        };
        if bits.bit() {
            let v = one(bits);
            self.bundle.values.resize(n, v);
        } else {
            for _ in 0..n {
                let v = one(bits);
                self.bundle.values.push(v);
            }
        }
    }
}

/// The tree both kinds of coefficients are sent in: groups of 4 are opened
/// when something in them reaches the current bit.
struct Tree {
    /// (first coefficient, kind); kind 0 with coefficient 0 is empty.
    items: [(u8, u8); 128],
    start: usize,
    end: usize,
}

/// A group of 4 and what follows it.
const GROUP_AND_REST: u8 = 0;
/// Three more groups to add.
const REST: u8 = 1;
const GROUP: u8 = 2;
const ONE: u8 = 3;

impl Tree {
    fn new(more: &[(u8, u8)]) -> Tree {
        let mut t = Tree { items: [(0, 0); 128], start: 64, end: 64 };
        for &item in [(4, GROUP_AND_REST), (24, GROUP_AND_REST), (44, GROUP_AND_REST)].iter().chain(more) {
            t.push(item);
        }
        t
    }

    fn push(&mut self, item: (u8, u8)) {
        self.items[self.end] = item;
        self.end += 1;
    }

    /// One pass over the tree; `leaf` reads a coefficient that starts at
    /// this bit and says whether to go on.
    fn pass(&mut self, bits: &mut Bits<'_>, mut leaf: impl FnMut(&mut Bits<'_>, usize) -> bool) -> bool {
        let mut i = self.start;
        while i < self.end {
            let (first, kind) = self.items[i];
            if (first, kind) == (0, 0) || !bits.bit() {
                i += 1;
                continue;
            }
            match kind {
                REST => {
                    self.items[i].1 = GROUP;
                    for k in 1..=3 {
                        self.push((first + 4 * k, GROUP));
                    }
                }
                ONE => {
                    self.items[i] = (0, 0);
                    i += 1;
                    if !leaf(bits, usize::from(first)) {
                        return false;
                    }
                }
                _ => {
                    if kind == GROUP {
                        self.items[i] = (0, 0);
                        i += 1;
                    } else {
                        self.items[i] = (first + 4, REST);
                    }
                    for c in first..first + 4 {
                        if bits.bit() {
                            self.start -= 1;
                            self.items[self.start] = (c, ONE);
                        } else if !leaf(bits, usize::from(c)) {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }
}

type Block = [i32; 64];

/// The coefficients of a DCT block, scaled back.
fn read_dct(bits: &mut Bits<'_>, dc: i32, quantisers: &[[i32; 64]; 16]) -> Block {
    let mut block = [0; 64];
    let mut seen = 0u64;
    let mut tree = Tree::new(&[(1, ONE), (2, ONE), (3, ONE)]);
    for size in (0..bits.get(4)).rev() {
        tree.pass(bits, |bits, c| {
            let v = bits.get(size) as i32 | 1 << size;
            block[usize::from(SCAN[c])] = bits.signed(v);
            seen |= 1 << c;
            true
        });
    }
    let q = &quantisers[bits.get(4) as usize];
    block[0] = dc.wrapping_mul(q[0]) >> 11;
    while seen != 0 {
        let c = seen.trailing_zeros() as usize;
        seen &= seen - 1;
        let v = &mut block[usize::from(SCAN[c])];
        *v = v.wrapping_mul(q[c]) >> 11;
    }
    block
}

/// A block of differences, bit by bit from the highest; `budget` is how
/// many bits set it has.
fn read_residue(bits: &mut Bits<'_>, budget: u32) -> Block {
    let mut block = [0i32; 64];
    let mut seen = [0u8; 64];
    let mut count = 0;
    let mut left = budget as i32;
    let mut tree = Tree::new(&[(0, GROUP)]);
    for size in (0..=bits.get(3)).rev() {
        let mask = 1i32 << size;
        for &at in &seen[..count] {
            if !bits.bit() {
                continue;
            }
            let v = &mut block[usize::from(at)];
            *v += if *v < 0 { -mask } else { mask };
            left -= 1;
            if left < 0 {
                return block;
            }
        }
        let go = tree.pass(bits, |bits, c| {
            seen[count] = SCAN[c];
            count += 1;
            block[usize::from(SCAN[c])] = bits.signed(mask);
            left -= 1;
            left >= 0
        });
        if !go {
            break;
        }
    }
    block
}

/// The inverse transform of 8 values.
#[inline(always)]
fn idct8(s: [i32; 8]) -> [i32; 8] {
    let mul = |a: i32, b: i32| a.wrapping_mul(b) >> 11;
    let (a0, a1) = (s[0] + s[4], s[0] - s[4]);
    let (a2, a3) = (s[2] + s[6], mul(2896, s[2] - s[6]));
    let (a4, a5) = (s[5] + s[3], s[5] - s[3]);
    let (a6, a7) = (s[1] + s[7], s[1] - s[7]);
    let b0 = a4 + a6;
    let b1 = mul(3784, a5 + a7);
    let b2 = mul(-5352, a5) - b0 + b1;
    let b3 = mul(2896, a6 - a4) - b2;
    let b4 = mul(2217, a7) + b3 - b1;
    let (c0, c1) = (a0 + a2, a0 - a2);
    let (c2, c3) = (a1 + a3 - a2, a1 - a3 + a2);
    [c0 + b0, c2 + b2, c3 + b3, c1 - b4, c1 + b4, c3 - b3, c2 - b2, c0 - b0]
}

fn idct(block: &Block) -> [u8; 64] {
    let mut mid = [0i32; 64];
    for x in 0..8 {
        let col: [i32; 8] = std::array::from_fn(|y| block[8 * y + x]);
        let out = if col[1..] == [0; 7] { [col[0]; 8] } else { idct8(col) };
        for (y, v) in out.into_iter().enumerate() {
            mid[8 * y + x] = v;
        }
    }
    let mut px = [0u8; 64];
    for (out, row) in px.chunks_exact_mut(8).zip(mid.chunks_exact(8)) {
        for (p, v) in out.iter_mut().zip(idct8(row.try_into().unwrap())) {
            *p = ((v + 0x7f) >> 8) as u8;
        }
    }
    px
}

/// The kinds of blocks.
const SKIP: i32 = 0;
const SCALED: i32 = 1;
const MOTION: i32 = 2;
const RUN: i32 = 3;
const RESIDUE: i32 = 4;
const INTRA: i32 = 5;
const FILL: i32 = 6;
const INTER: i32 = 7;
const PATTERN: i32 = 8;
const RAW: i32 = 9;

/// The bundles of a plane.
#[derive(Default)]
struct Bundles {
    types: Bundle,
    scaled_types: Bundle,
    colours: Colours,
    patterns: Bundle,
    x: Bundle,
    y: Bundle,
    intra_dc: Bundle,
    inter_dc: Bundle,
    runs: Bundle,
}

impl Bundles {
    fn start(&mut self, bits: &mut Bits<'_>, width: usize, blocks: usize) {
        let width = width.max(8).next_multiple_of(8);
        for (b, count) in [
            (&mut self.types, width >> 3),
            (&mut self.scaled_types, width >> 4),
            (&mut self.colours.bundle, blocks * 64),
            (&mut self.patterns, blocks * 8),
            (&mut self.x, width >> 3),
            (&mut self.y, width >> 3),
            (&mut self.intra_dc, width >> 3),
            (&mut self.inter_dc, width >> 3),
            (&mut self.runs, blocks * 48),
        ] {
            b.start(count);
        }
        self.types.code = Code::read(bits);
        self.scaled_types.code = Code::read(bits);
        for c in &mut self.colours.high {
            *c = Code::read(bits);
        }
        self.colours.last = 0;
        self.colours.bundle.code = Code::read(bits);
        self.patterns.code = Code::read(bits);
        self.x.code = Code::read(bits);
        self.y.code = Code::read(bits);
        self.runs.code = Code::read(bits);
    }

    /// What a new row of blocks needs.
    fn fill(&mut self, bits: &mut Bits<'_>, shifted: bool) -> Result<(), Fail> {
        self.types.block_types(bits)?;
        self.scaled_types.block_types(bits)?;
        self.colours.read(bits, shifted);
        self.patterns.patterns(bits);
        self.x.motion(bits);
        self.y.motion(bits);
        self.intra_dc.dc(bits, false)?;
        self.inter_dc.dc(bits, true)?;
        self.runs.small(bits);
        Ok(())
    }

    /// The pixels of a block that does not look at the frame before.
    fn own_pixels(&mut self, kind: i32, bits: &mut Bits<'_>) -> Result<[u8; 64], Fail> {
        let colours = &mut self.colours.bundle;
        let mut px = [0u8; 64];
        match kind {
            RUN => {
                let order = &tables().patterns[bits.get(4) as usize];
                let mut i = 0;
                while i < 63 {
                    let n = self.runs.take()? as usize + 1;
                    let run = order.get(i..i + n).ok_or("a run leaves its block")?;
                    if bits.bit() {
                        let v = colours.take()? as u8;
                        run.iter().for_each(|&at| px[usize::from(at)] = v);
                    } else {
                        for &at in run {
                            px[usize::from(at)] = colours.take()? as u8;
                        }
                    }
                    i += n;
                }
                if i == 63 {
                    px[usize::from(order[63])] = colours.take()? as u8;
                }
            }
            INTRA => {
                let dc = self.intra_dc.take()?;
                px = idct(&read_dct(bits, dc, &tables().intra));
            }
            FILL => px = [colours.take()? as u8; 64],
            PATTERN => {
                let two = [colours.take()? as u8, colours.take()? as u8];
                for row in px.chunks_exact_mut(8) {
                    let v = self.patterns.take()?;
                    for (x, p) in row.iter_mut().enumerate() {
                        *p = two[(v >> x & 1) as usize];
                    }
                }
            }
            RAW => {
                for p in &mut px {
                    *p = colours.take()? as u8;
                }
            }
            _ => return Err("unknown block type"),
        }
        Ok(px)
    }
}

/// One plane, padded to whole 16x16 blocks.
#[derive(Clone, Default)]
struct Plane {
    /// The size that is seen.
    width: usize,
    height: usize,
    pitch: usize,
    rows: usize,
    data: Vec<u8>,
}

impl Plane {
    fn new(width: usize, height: usize, value: u8) -> Plane {
        let (pitch, rows) = (width.next_multiple_of(16), height.next_multiple_of(16));
        Plane { width, height, pitch, rows, data: vec![value; pitch * rows] }
    }

    fn put(&mut self, x: usize, y: usize, px: &[u8; 64]) {
        for (row, out) in px.chunks_exact(8).zip(self.data[y * self.pitch + x..].chunks_mut(self.pitch)) {
            out[..8].copy_from_slice(row);
        }
    }

    fn put_double(&mut self, x: usize, y: usize, px: &[u8; 64]) {
        for (i, out) in self.data[y * self.pitch + x..].chunks_mut(self.pitch).take(16).enumerate() {
            for (j, p) in out[..16].iter_mut().enumerate() {
                *p = px[i / 2 * 8 + j / 2];
            }
        }
    }

    fn block(&self, x: i32, y: i32) -> Result<[u8; 64], Fail> {
        if x < 0 || y < 0 || x as usize + 8 > self.pitch || y as usize + 8 > self.rows {
            return Err("motion from outside of the picture");
        }
        let mut px = [0; 64];
        let from = self.data[y as usize * self.pitch + x as usize..].chunks(self.pitch);
        for (out, row) in px.chunks_exact_mut(8).zip(from) {
            out.copy_from_slice(&row[..8]);
        }
        Ok(px)
    }
}

/// The decoder of one video.
pub struct Bink1 {
    revision: u8,
    /// Y, Cb, Cr and alpha: the last frame, and the one before (which is
    /// what the next one is written over).
    last: [Plane; 4],
    next: [Plane; 4],
    alpha: bool,
    bundles: Bundles,
    decoded: bool,
}

impl Bink1 {
    /// `None` for the revisions coded in another way (`b` and `k`).
    pub fn new(h: &Header) -> Option<Bink1> {
        if !matches!(h.revision, b'd'..=b'i') {
            return None;
        }
        let (w, ht) = (h.width as usize, h.height as usize);
        let planes = [
            Plane::new(w, ht, 0),
            Plane::new(w.div_ceil(2), ht.div_ceil(2), 128),
            Plane::new(w.div_ceil(2), ht.div_ceil(2), 128),
            if h.has_alpha() { Plane::new(w, ht, 255) } else { Plane::default() },
        ];
        Some(Bink1 {
            revision: h.revision,
            next: planes.clone(),
            last: planes,
            alpha: h.has_alpha(),
            bundles: Bundles::default(),
            decoded: false,
        })
    }

    fn frame(&mut self, video: &[u8]) -> Result<(), Fail> {
        let mut bits = Bits { data: video, at: 0 };
        let sizes = self.revision == b'i';
        if self.alpha {
            if sizes {
                bits.at += 32;
            }
            self.plane(&mut bits, 3)?;
        }
        if sizes {
            bits.at += 32;
        }
        let chroma = if self.revision >= b'h' { [2, 1] } else { [1, 2] };
        for i in [0, chroma[0], chroma[1]] {
            if bits.done() {
                // It says nothing about this plane.
                self.next[i].data.copy_from_slice(&self.last[i].data);
            } else {
                self.plane(&mut bits, i)?;
            }
        }
        Ok(())
    }

    fn plane(&mut self, bits: &mut Bits<'_>, index: usize) -> Result<(), Fail> {
        let shifted = self.revision < b'i';
        let Bink1 { last, next, bundles: b, .. } = self;
        let (last, next) = (&last[index], &mut next[index]);
        let (blocks_x, blocks_y) = (next.width.div_ceil(8), next.height.div_ceil(8));
        b.start(bits, next.width, blocks_x);
        for by in 0..blocks_y {
            b.fill(bits, shifted)?;
            let y = 8 * by;
            let mut bx = 0;
            while bx < blocks_x {
                let x = 8 * bx;
                let (xi, yi) = (x as i32, y as i32);
                bx += 1;
                let kind = b.types.take()?;
                match kind {
                    SKIP => next.put(x, y, &last.block(xi, yi)?),
                    // Two blocks wide and two rows tall: the second row
                    // only repeats that it is there.
                    SCALED if by & 1 == 1 => bx += 1,
                    SCALED => {
                        if x + 16 > next.pitch {
                            return Err("a big block leaves the picture");
                        }
                        let kind = b.scaled_types.take()?;
                        next.put_double(x, y, &b.own_pixels(kind, bits)?);
                        bx += 1;
                    }
                    MOTION | RESIDUE | INTER => {
                        let from = (xi + b.x.take()?, yi + b.y.take()?);
                        let mut px = last.block(from.0, from.1)?;
                        let change = match kind {
                            RESIDUE => {
                                let budget = bits.get(7);
                                read_residue(bits, budget).map(|v| v as u8)
                            }
                            INTER => {
                                let dc = b.inter_dc.take()?;
                                idct(&read_dct(bits, dc, &tables().inter))
                            }
                            _ => {
                                next.put(x, y, &px);
                                continue;
                            }
                        };
                        for (p, c) in px.iter_mut().zip(change) {
                            *p = p.wrapping_add(c);
                        }
                        next.put(x, y, &px);
                    }
                    kind => next.put(x, y, &b.own_pixels(kind, bits)?),
                }
            }
        }
        bits.align();
        Ok(())
    }
}

impl FrameDecoder for Bink1 {
    fn decode(&mut self, _index: u32, video: &[u8], _key: bool) -> Result<(), String> {
        self.frame(video)?;
        std::mem::swap(&mut self.last, &mut self.next);
        self.decoded = true;
        Ok(())
    }

    fn planes(&self) -> Option<FramePlanes<'_>> {
        let plane = |i: usize| yuv::Plane { data: &self.last[i].data, pitch: self.last[i].pitch };
        self.decoded.then(|| FramePlanes {
            width: self.last[0].width,
            height: self.last[0].height,
            y: plane(0),
            cb: plane(1),
            cr: plane(2),
            a: self.alpha.then(|| plane(3)),
        })
    }
}

#[cfg(test)]
mod tests;
