//! `compare <file.bik> <planes.yuv>`: decodes the file and compares every
//! plane of every frame with raw planar 4:2:0 frames written by another
//! decoder. Prints the frames that differ and the time per frame.

use std::io::Read;

use pz_video::bink::{split_packet, BinkFile};
use pz_video::decoder_for;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut file = BinkFile::open(args[1].as_ref()).expect("a Bink file");
    let mut other = std::io::BufReader::new(std::fs::File::open(&args[2]).expect("the planes"));
    let h = file.header.clone();
    let mut decoder = decoder_for(&h).expect("a decoder");
    let (w, ht) = (h.width as usize, h.height as usize);
    let (mut bad_frames, mut bad_values, mut worst) = (0, 0u64, 0);
    let mut spent = std::time::Duration::ZERO;
    let mut painting = std::time::Duration::ZERO;
    let mut rgba = vec![0; w * ht * 4];
    let mut frames = 0;
    for i in 0..h.frames {
        let data = file.read_frame(i).unwrap();
        let packet = split_packet(&data, h.audio.len()).unwrap();
        let t = std::time::Instant::now();
        if let Err(e) = decoder.decode(i, packet.video, file.index[i as usize].key) {
            println!("frame {i}: {e}");
        }
        spent += t.elapsed();
        let p = decoder.planes().expect("a frame");
        let t = std::time::Instant::now();
        pz_video::yuv::copy_rgba(&p, &mut rgba, 4 * w);
        painting += t.elapsed();
        let mut bad = 0;
        for (name, plane, w, ht) in
            [("y", p.y, w, ht), ("cb", p.cb, w.div_ceil(2), ht.div_ceil(2)), ("cr", p.cr, w.div_ceil(2), ht.div_ceil(2))]
        {
            let mut theirs = vec![0; w * ht];
            if other.read_exact(&mut theirs).is_err() {
                println!("{frames} frames compared, {bad_frames} differ ({bad_values} values, by {worst} at most), {:?} per frame and {:?} to RGBA", spent / frames.max(1), painting / frames.max(1));
                return;
            }
            for y in 0..ht {
                for x in 0..w {
                    let d = (i32::from(plane.data[y * plane.pitch + x]) - i32::from(theirs[y * w + x])).abs();
                    if d != 0 && bad == 0 {
                        println!("frame {i} {name} at {x},{y}: {d}");
                    }
                    bad += u64::from(d != 0);
                    worst = worst.max(d);
                }
            }
        }
        frames += 1;
        bad_frames += u32::from(bad > 0);
        bad_values += bad;
    }
    println!("{frames} frames compared, {bad_frames} differ ({bad_values} values, by {worst} at most), {:?} per frame and {:?} to RGBA", spent / frames.max(1), painting / frames.max(1));
}
