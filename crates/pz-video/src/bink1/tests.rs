use super::*;

/// Bits written the way [`Bits`] reads them.
#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
    at: usize,
}

impl Writer {
    fn put(&mut self, v: u32, n: u32) {
        for i in 0..n {
            if self.at & 7 == 0 {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((v >> i & 1) as u8) << (self.at & 7);
            self.at += 1;
        }
    }

    /// The bundles of a plane that is filled block by block with `colours`
    /// (one row of blocks), or skipped.
    fn plane(&mut self, colours: Option<&[u8]>) {
        // 2 + 16 + 1 + 5 codes, all of them plain 4-bit numbers.
        (0..23).for_each(|_| self.put(0, 4));
        let blocks = colours.map_or(1, <[u8]>::len) as u32;
        // Block types: all the same.
        self.put(blocks, 10);
        self.put(1, 1);
        self.put(if colours.is_some() { FILL as u32 } else { SKIP as u32 }, 4);
        // Scaled types: counted in pairs of blocks.
        self.put(0, if blocks == 1 { 9 } else { 10 });
        match colours {
            Some(c) => {
                self.put(blocks, 10);
                self.put(0, 1);
                for v in c {
                    self.put(u32::from(v >> 4), 4);
                    self.put(u32::from(v & 15), 4);
                }
            }
            None => self.put(0, 10),
        }
        self.put(0, 10); // patterns
        self.put(0, 10); // motion
        self.put(0, 10);
        self.put(0, 10); // DC
        self.put(0, 10);
        self.put(0, 10); // runs
        while self.at & 31 != 0 {
            self.put(0, 1);
        }
    }
}

fn header(w: u32, h: u32) -> Header {
    Header {
        revision: b'i',
        frames: 2,
        largest_frame: 0,
        width: w,
        height: h,
        fps_num: 30,
        fps_den: 1,
        flags: 0,
        audio: Vec::new(),
    }
}

#[test]
fn the_code_words_leave_no_gap() {
    for (i, table) in tables().codes.iter().enumerate() {
        for (at, e) in table.iter().enumerate() {
            assert!((1..=7).contains(&(e >> 4)), "code {i}: {at:07b} is no word");
        }
    }
    for p in &tables().patterns {
        let mut seen = 0u64;
        p.iter().for_each(|&at| seen |= 1 << at);
        assert_eq!(seen, u64::MAX);
    }
}

#[test]
fn symbols_can_be_given_or_merged() {
    let mut w = Writer::default();
    w.put(3, 4);
    w.put(1, 1);
    w.put(1, 3); // two given
    w.put(9, 4);
    w.put(2, 4);
    let code = Code::read(&mut Bits { data: &w.bytes, at: 0 });
    assert_eq!(code.symbols, [9, 2, 0, 1, 3, 4, 5, 6, 7, 8, 10, 11, 12, 13, 14, 15]);

    let mut w = Writer::default();
    w.put(3, 4);
    w.put(0, 1);
    w.put(0, 2); // pairs only
    w.put(0b0000_0001, 8); // the first pair the other way round
    let code = Code::read(&mut Bits { data: &w.bytes, at: 0 });
    assert_eq!(code.symbols[..4], [1, 0, 2, 3]);
}

#[test]
fn a_flat_block_has_only_its_first_coefficient() {
    // 16ths of a step, times 8, over 2^11 (the scale) and 2^8 (the end).
    let mut block = [0; 64];
    block[0] = 100 << 8;
    assert_eq!(idct(&block), [100; 64]);
    assert_eq!(tables().intra[0][0], 1 << 16);
    assert_eq!(tables().inter[15][0], 44 << 16);
}

#[test]
fn a_frame_is_painted_and_then_kept() {
    let mut d = Bink1::new(&header(16, 8)).unwrap();
    assert!(d.planes().is_none());
    let mut w = Writer::default();
    w.put(0, 32);
    w.plane(Some(&[200, 17]));
    w.plane(Some(&[90]));
    w.plane(Some(&[30]));
    d.decode(0, &w.bytes, true).unwrap();
    let see = |d: &Bink1| {
        let p = d.planes().unwrap();
        assert_eq!((p.width, p.height), (16, 8));
        [p.y.data[0], p.y.data[7 * p.y.pitch + 8], p.cr.data[0], p.cb.data[0]]
    };
    assert_eq!(see(&d), [200, 17, 90, 30]);
    // One run of a single block: the second one has no type.
    let mut w = Writer::default();
    w.put(0, 32);
    w.plane(None);
    assert!(d.decode(1, &w.bytes, false).is_err());
    assert_eq!(see(&d), [200, 17, 90, 30], "a broken frame shows the one before");
    // A frame that ends after the luma keeps the colours.
    let mut w = Writer::default();
    w.put(0, 32);
    w.plane(Some(&[1, 2]));
    d.decode(2, &w.bytes, false).unwrap();
    assert_eq!(see(&d), [1, 2, 90, 30]);
}

#[test]
fn broken_data_ends_in_an_error_or_a_picture_but_never_worse() {
    let mut d = Bink1::new(&header(64, 48)).unwrap();
    let mut seed = 0x1234_5678u32;
    for round in 0..300 {
        let bytes: Vec<u8> = (0..40 + round * 7)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                seed as u8
            })
            .collect();
        let _ = d.decode(0, &bytes, false);
    }
}

#[test]
fn the_oldest_and_the_newest_revision_do_not_open() {
    for r in *b"bk" {
        assert!(Bink1::new(&Header { revision: r, ..header(16, 16) }).is_none());
    }
}
