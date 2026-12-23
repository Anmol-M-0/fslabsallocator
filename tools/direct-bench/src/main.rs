//! Allocator throughput comparison against tikv-jemallocator and the system
//! allocator: `cargo run --release` (add `--rss=fslabs|jemalloc|system` for
//! the peak-RSS check).
//!
//! Every workload calls the allocators through `GlobalAlloc` directly, so
//! several allocators can be compared in one process. Add other allocators
//! to `ALLOCATORS` to compare against them (for example `tikv-jemallocator`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::time::{Duration, Instant};

use fslabsallocator::Fslabs;

struct Rng(u64);
impl Rng {
    #[inline]
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn small_churn<A: GlobalAlloc>(a: &A, iters: usize, seed: u64) {
    // A live window of 1024 small blocks, replaced in random order.
    let mut rng = Rng(seed);
    let mut slots: Vec<(*mut u8, Layout)> = Vec::with_capacity(1024);
    unsafe {
        for _ in 0..1024 {
            let l = Layout::from_size_align_unchecked((rng.next() % 512 + 1) as usize, 8);
            slots.push((a.alloc(l), l));
        }
        for _ in 0..iters {
            let i = (rng.next() % 1024) as usize;
            let (p, l) = slots[i];
            a.dealloc(p, l);
            let l = Layout::from_size_align_unchecked((rng.next() % 512 + 1) as usize, 8);
            let p = a.alloc(l);
            *p = 1;
            slots[i] = (p, l);
        }
        for (p, l) in slots {
            a.dealloc(p, l);
        }
    }
}

fn lifo_pairs<A: GlobalAlloc>(a: &A, iters: usize) {
    unsafe {
        let l = Layout::from_size_align_unchecked(64, 8);
        for _ in 0..iters {
            let p = a.alloc(l);
            core::ptr::write_volatile(p, 1);
            a.dealloc(p, l);
        }
    }
}

fn mixed_sizes<A: GlobalAlloc>(a: &A, iters: usize, seed: u64) {
    let mut rng = Rng(seed);
    let mut slots: Vec<(*mut u8, Layout)> = Vec::with_capacity(4096);
    unsafe {
        for _ in 0..4096 {
            let l = Layout::from_size_align_unchecked(8, 8);
            slots.push((a.alloc(l), l));
        }
        for _ in 0..iters {
            let i = (rng.next() % 4096) as usize;
            let (p, l) = slots[i];
            a.dealloc(p, l);
            let size = match rng.next() % 100 {
                0..=79 => rng.next() % 256 + 1,
                80..=97 => rng.next() % 32_768 + 1,
                _ => rng.next() % 1_000_000 + 1,
            } as usize;
            let l = Layout::from_size_align_unchecked(size, 8);
            let p = a.alloc(l);
            *p = 1;
            slots[i] = (p, l);
        }
        for (p, l) in slots {
            a.dealloc(p, l);
        }
    }
}

fn realloc_growth<A: GlobalAlloc>(a: &A, rounds: usize) {
    unsafe {
        for _ in 0..rounds {
            let mut l = Layout::from_size_align_unchecked(16, 8);
            let mut p = a.alloc(l);
            while l.size() < (64 << 20) {
                let new = l.size() * 3 / 2;
                p = a.realloc(p, l, new);
                *p.add(new - 1) = 1;
                l = Layout::from_size_align_unchecked(new, 8);
            }
            a.dealloc(p, l);
        }
    }
}

fn producer_consumer<A: GlobalAlloc + Sync>(a: &'static A, items: usize) {
    let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<usize>>(64);
    let producer = std::thread::spawn(move || unsafe {
        let mut batch = Vec::with_capacity(256);
        for i in 0..items {
            let l = Layout::from_size_align_unchecked(16 + (i % 7) * 16, 8);
            batch.push(a.alloc(l) as usize);
            if batch.len() == 256 {
                tx.send(std::mem::replace(&mut batch, Vec::with_capacity(256))).unwrap();
            }
        }
    });
    let mut i = 0;
    for batch in rx {
        for p in batch {
            unsafe { a.dealloc(p as *mut u8, Layout::from_size_align_unchecked(16 + (i % 7) * 16, 8)) };
            i += 1;
        }
    }
    producer.join().unwrap();
}

fn threaded<A: GlobalAlloc + Sync>(a: &'static A, threads: usize, iters: usize) {
    let hs: Vec<_> = (0..threads)
        .map(|t| std::thread::spawn(move || small_churn(a, iters, 0x1234 + t as u64)))
        .collect();
    for h in hs {
        h.join().unwrap();
    }
}

fn time(f: impl Fn()) -> Duration {
    f(); // warm up
    (0..5)
        .map(|_| {
            let t = Instant::now();
            f();
            t.elapsed()
        })
        .min()
        .unwrap()
}

macro_rules! run_all {
    ($($name:expr => $a:expr),* $(,)?) => {{
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        println!("{:<28}{}", "workload", [$(format!("{:>14}", $name)),*].join(""));
        let rows: Vec<(String, Vec<Duration>)> = vec![
            ("lifo 64B x10M".into(), vec![$(time(|| lifo_pairs(&$a, 10_000_000))),*]),
            ("small churn x10M".into(), vec![$(time(|| small_churn(&$a, 10_000_000, 7))),*]),
            ("mixed sizes x2M".into(), vec![$(time(|| mixed_sizes(&$a, 2_000_000, 9))),*]),
            ("realloc growth to 64MiB x20".into(), vec![$(time(|| realloc_growth(&$a, 20))),*]),
            (format!("{} threads churn x2M", threads), vec![$(time(|| threaded(&$a, threads, 2_000_000))),*]),
            ("producer->consumer x4M".into(), vec![$(time(|| producer_consumer(&$a, 4_000_000))),*]),
        ];
        for (name, ds) in rows {
            let cells: String = ds.iter().map(|d| format!("{:>11.1} ms", d.as_secs_f64() * 1e3)).collect();
            println!("{:<28}{}", name, cells);
        }
    }};
}

fn rss_run<A: GlobalAlloc + Sync>(a: &'static A) {
    mixed_sizes(a, 2_000_000, 9);
    threaded(a, 4, 1_000_000);
    // Hold 200k mixed objects live.
    let mut rng = Rng(5);
    let mut live = Vec::new();
    let mut bytes = 0usize;
    for _ in 0..200_000 {
        let size = (match rng.next() % 10 { 0 => rng.next() % 20_000, _ => rng.next() % 300 } + 1) as usize;
        bytes += size;
        unsafe { let l = Layout::from_size_align_unchecked(size, 8); let p = a.alloc(l); core::ptr::write_bytes(p, 1, size); live.push((p, l)); }
    }
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let hwm = status.lines().find(|l| l.starts_with("VmHWM")).unwrap();
    let rss = status.lines().find(|l| l.starts_with("VmRSS")).unwrap();
    println!("live bytes {} KiB | {} | {}", bytes / 1024, hwm, rss);
}

fn main() {
    if let Some(which) = std::env::args().nth(1).filter(|a| a.starts_with("--rss=")) {
        match &which[6..] {
            "fslabs" => rss_run(&Fslabs),
            "jemalloc" => rss_run(&tikv_jemallocator::Jemalloc),
            _ => rss_run(&System),
        }
        return;
    }
    if std::env::args().any(|a| a == "--list") {
        return;
    }
    run_all!("fslabs" => Fslabs, "jemalloc" => tikv_jemallocator::Jemalloc, "system" => System);
}
