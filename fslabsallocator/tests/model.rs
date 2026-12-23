//! Model-based fuzzing: random allocator operations checked against a model.
//!
//! Every live block is tracked in an interval map so that any overlap
//! between two live blocks, any lost byte, misalignment or non-zeroed
//! `alloc_zeroed` is caught. Iterations scale with `FSLABS_FUZZ_ITERS`.

use fslabsallocator::Fslabs;
use std::alloc::{GlobalAlloc, Layout};
use std::collections::BTreeMap;

#[global_allocator]
static A: Fslabs = Fslabs;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let x = self.0;
        (x ^ (x >> 33)).wrapping_mul(0xff51afd7ed558ccd) ^ (x >> 29)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn size(&mut self) -> usize {
        // Sizes cluster around every interesting boundary.
        let edges = [
            8usize,
            16,
            128,
            1024,
            4096,
            65_536,
            262_144,
            262_145,
            1 << 20,
            4 << 20,
            (4 << 20) - 65_536,
            8 << 20,
        ];
        match self.below(10) {
            0..=5 => self.below(300) as usize + 1,
            6 | 7 => self.below(20_000) as usize + 1,
            8 => {
                let e = edges[self.below(edges.len() as u64) as usize] as i64;
                (e + self.below(17) as i64 - 8).max(1) as usize
            }
            _ => self.below(3 << 20) as usize + 1,
        }
    }
    fn align(&mut self) -> usize {
        match self.below(20) {
            0..=14 => 8,
            15 | 16 => 16,
            17 => 1 << self.below(13),
            18 => 1 << (13 + self.below(5)),
            _ => 1 << (18 + self.below(5)), // up to 4 MiB
        }
    }
}

struct Block {
    layout: Layout,
    tag: u8,
}

struct Model {
    live: BTreeMap<usize, Block>,
}

fn pattern(tag: u8, i: usize) -> u8 {
    tag ^ (i as u8) ^ ((i >> 8) as u8)
}

impl Model {
    fn insert(&mut self, p: *mut u8, layout: Layout, tag: u8) {
        let a = p as usize;
        assert!(!p.is_null());
        assert_eq!(a % layout.align(), 0, "misaligned {:?}", layout);
        let usable = unsafe { fslabsallocator::usable_size(p) };
        assert!(usable >= layout.size(), "usable {} < {:?}", usable, layout);
        if let Some((&b, blk)) = self.live.range(..=a).next_back() {
            assert!(b + blk.layout.size() <= a, "overlap with block below");
        }
        if let Some((&b, _)) = self.live.range(a..).next() {
            assert!(a + layout.size() <= b, "overlap with block above");
        }
        for i in 0..layout.size() {
            unsafe { *p.add(i) = pattern(tag, i) };
        }
        self.live.insert(a, Block { layout, tag });
    }

    fn verify(p: *const u8, len: usize, tag: u8) {
        for i in 0..len {
            let got = unsafe { *p.add(i) };
            assert_eq!(got, pattern(tag, i), "corrupted byte {} of {}", i, len);
        }
    }
}

fn run(seed: u64, iters: usize, max_live: usize) {
    let offset: u64 = std::env::var("FSLABS_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut rng = Rng(seed.wrapping_add(offset.wrapping_mul(0x9E37_79B9_7F4A_7C15)));
    let mut m = Model {
        live: BTreeMap::new(),
    };
    for _ in 0..iters {
        let op = rng.below(10);
        if (op < 4 && m.live.len() < max_live) || m.live.is_empty() {
            let layout = Layout::from_size_align(rng.size(), rng.align()).unwrap();
            let zeroed = rng.below(4) == 0;
            let p = unsafe {
                if zeroed {
                    Fslabs.alloc_zeroed(layout)
                } else {
                    Fslabs.alloc(layout)
                }
            };
            if zeroed {
                let s = unsafe { std::slice::from_raw_parts(p, layout.size()) };
                assert!(
                    s.iter().all(|&b| b == 0),
                    "alloc_zeroed not zeroed {:?}",
                    layout
                );
            }
            m.insert(p, layout, rng.next() as u8);
        } else {
            let idx = rng.below(m.live.len() as u64) as usize;
            let addr = *m.live.keys().nth(idx).unwrap();
            let blk = m.live.remove(&addr).unwrap();
            let p = addr as *mut u8;
            Model::verify(p, blk.layout.size(), blk.tag);
            if op < 7 {
                unsafe { Fslabs.dealloc(p, blk.layout) };
            } else {
                let new = rng.size();
                let q = unsafe { Fslabs.realloc(p, blk.layout, new) };
                let keep = new.min(blk.layout.size());
                Model::verify(q, keep, blk.tag);
                let layout = Layout::from_size_align(new, blk.layout.align()).unwrap();
                m.insert(q, layout, rng.next() as u8);
            }
        }
    }
    for (addr, blk) in std::mem::take(&mut m.live) {
        Model::verify(addr as *const u8, blk.layout.size(), blk.tag);
        unsafe { Fslabs.dealloc(addr as *mut u8, blk.layout) };
    }
}

fn iters() -> usize {
    std::env::var("FSLABS_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20_000)
}

#[test]
fn single_thread_model() {
    run(1, iters(), 2_000);
}

#[test]
fn small_live_set_high_reuse() {
    run(2, iters() * 2, 16);
}

#[test]
fn parallel_models() {
    let hs: Vec<_> = (0..8)
        .map(|t| std::thread::spawn(move || run(100 + t, iters(), 500)))
        .collect();
    for h in hs {
        h.join().unwrap();
    }
}
