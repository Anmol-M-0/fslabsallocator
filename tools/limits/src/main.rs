use std::hint::black_box;
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

#[cfg(feature = "fslabs")]
#[global_allocator]
static A: fslabsallocator::Fslabs = fslabsallocator::Fslabs;
#[cfg(feature = "jemalloc")]
#[global_allocator]
static A: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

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

fn rss_kib() -> usize {
    let s = std::fs::read_to_string("/proc/self/status").unwrap();
    let l = s.lines().find(|l| l.starts_with("VmRSS")).unwrap();
    l.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn purge() {
    #[cfg(feature = "fslabs")]
    {
        fslabsallocator::flush_thread_cache();
        fslabsallocator::purge();
    }
    #[cfg(feature = "jemalloc")]
    unsafe {
        let r = tikv_jemalloc_sys::mallctl(
            b"arena.4096.purge\0".as_ptr().cast(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        );
        assert_eq!(r, 0);
    }
}

fn par<F: Fn(usize) + Send + Sync + 'static>(threads: usize, f: F) -> Duration {
    let f = Arc::new(f);
    let barrier = Arc::new(Barrier::new(threads + 1));
    let hs: Vec<_> = (0..threads)
        .map(|t| {
            let (f, b) = (f.clone(), barrier.clone());
            std::thread::spawn(move || {
                b.wait();
                f(t)
            })
        })
        .collect();
    // Start the clock before releasing the workers: once released they may
    // run to completion before this thread is scheduled again.
    let t0 = Instant::now();
    barrier.wait();
    for h in hs {
        h.join().unwrap();
    }
    t0.elapsed()
}

/// Small random churn with a private live window, per thread.
fn churn(t: usize, ops: usize, max: u64) {
    let mut rng = Rng(0x1234_5678 + t as u64);
    let mut slots: Vec<Vec<u8>> = (0..1024).map(|_| Vec::new()).collect();
    for _ in 0..ops {
        let i = (rng.next() % 1024) as usize;
        slots[i] = Vec::with_capacity((rng.next() % max + 1) as usize);
        black_box(slots[i].as_ptr());
    }
}

fn ms(d: Duration) -> String {
    format!("{:.1}", d.as_secs_f64() * 1e3)
}

fn main() {
    let test = std::env::args().nth(1).expect("test name");
    let arg: usize = std::env::args().nth(2).and_then(|a| a.parse().ok()).unwrap_or(0);
    match test.as_str() {
        // Thread scaling of small churn: total ops fixed at 16M.
        "scale" => {
            let ops = 16_000_000 / arg;
            println!("{}", ms(par(arg, move |t| churn(t, ops, 256))));
        }
        // Every thread hammers ONE size class with a shared pool: all frees cross threads.
        "contend" => {
            let pool: Arc<Vec<std::sync::Mutex<Vec<Box<[u8; 48]>>>>> =
                Arc::new((0..64).map(|_| std::sync::Mutex::new(Vec::new())).collect());
            let ops = 8_000_000 / arg;
            println!(
                "{}",
                ms(par(arg, move |t| {
                    let mut rng = Rng(t as u64 + 1);
                    let mut mine: Vec<Box<[u8; 48]>> = Vec::with_capacity(256);
                    for i in 0..ops {
                        mine.push(Box::new([0u8; 48]));
                        if mine.len() == 256 {
                            let slot = (rng.next() % 64) as usize;
                            let taken = std::mem::replace(&mut *pool[slot].lock().unwrap(), std::mem::take(&mut mine));
                            mine = taken;
                            mine.clear();
                        }
                        black_box(i);
                    }
                }))
            );
        }
        // Medium/large objects (64 KiB .. 3 MiB) churned by N threads.
        "large" => {
            let ops = 200_000 / arg;
            println!(
                "{}",
                ms(par(arg, move |t| {
                    let mut rng = Rng(t as u64 + 7);
                    let mut slots: Vec<Vec<u8>> = (0..16).map(|_| Vec::new()).collect();
                    for _ in 0..ops {
                        let i = (rng.next() % 16) as usize;
                        let mut v = Vec::with_capacity((rng.next() % (3 << 20) + 65_536) as usize);
                        unsafe { v.set_len(1) };
                        v[0] = 1;
                        slots[i] = v;
                    }
                }))
            );
        }
        // Huge (8-32 MiB) alloc, touch one page, free.
        "huge" => {
            let t0 = Instant::now();
            let mut rng = Rng(3);
            for _ in 0..20_000 {
                let mut v: Vec<u8> = Vec::with_capacity((rng.next() % (24 << 20) + (8 << 20)) as usize);
                unsafe { v.set_len(1) };
                v[0] = 1;
                black_box(&v);
            }
            println!("{}", ms(t0.elapsed()));
        }
        // RSS after allocating ~1 GiB of small objects and freeing all of it.
        "retain" => {
            let base = rss_kib();
            let mut v: Vec<Box<[u8]>> = Vec::new();
            let mut rng = Rng(9);
            let mut bytes = 0;
            while bytes < (1 << 30) {
                let n = (rng.next() % 512 + 1) as usize;
                v.push(vec![1u8; n].into_boxed_slice());
                bytes += n;
            }
            let peak = rss_kib();
            drop(v);
            let after = rss_kib();
            std::thread::sleep(Duration::from_secs(12));
            let later = rss_kib();
            purge();
            let purged = rss_kib();
            println!(
                "peak {} MiB, after free {} MiB, after 12s {} MiB, after purge {} MiB",
                (peak - base) / 1024,
                after.saturating_sub(base) / 1024,
                later.saturating_sub(base) / 1024,
                purged.saturating_sub(base) / 1024
            );
        }
        // Fragmentation: allocate 1 GiB small objects, free a random 90%, measure RSS
        // relative to live bytes; then allocate a different size class and see reuse.
        "frag" => {
            let base = rss_kib();
            let mut rng = Rng(11);
            let mut v: Vec<Option<Box<[u8]>>> = Vec::new();
            let mut bytes = 0usize;
            while bytes < (1 << 30) {
                let n = (rng.next() % 256 + 1) as usize;
                v.push(Some(vec![1u8; n].into_boxed_slice()));
                bytes += n;
            }
            let mut live = 0usize;
            for s in v.iter_mut() {
                if rng.next() % 10 != 0 {
                    *s = None;
                } else {
                    live += s.as_ref().unwrap().len();
                }
            }
            purge();
            let after = rss_kib() - base;
            // New allocations of a different (larger) class.
            let mut w: Vec<Box<[u8]>> = Vec::new();
            let mut b2 = 0;
            while b2 < (256 << 20) {
                w.push(vec![2u8; 1000].into_boxed_slice());
                b2 += 1000;
            }
            let after2 = rss_kib() - base;
            println!(
                "live {} MiB -> rss {} MiB ({:.2}x); +256 MiB of 1000B objects -> rss {} MiB",
                live >> 20,
                after / 1024,
                (after as f64 * 1024.0) / live as f64,
                after2 / 1024
            );
            black_box((v, w));
        }
        // Per-thread overhead: N threads each allocate a few small objects and park.
        "threads_mem" => {
            let base = rss_kib();
            let barrier = Arc::new(Barrier::new(arg + 1));
            let done = Arc::new(Barrier::new(arg + 1));
            let hs: Vec<_> = (0..arg)
                .map(|i| {
                    let (b, d) = (barrier.clone(), done.clone());
                    std::thread::Builder::new()
                        .stack_size(64 << 10)
                        .spawn(move || {
                            let v: Vec<Box<[u8]>> = (0..53)
                                .map(|k| vec![i as u8; 8 << (k % 15)].into_boxed_slice())
                                .collect();
                            b.wait();
                            d.wait();
                            black_box(v);
                        })
                        .unwrap()
                })
                .collect();
            barrier.wait();
            let rss = rss_kib() - base;
            done.wait();
            for h in hs {
                h.join().unwrap();
            }
            println!("{} KiB per thread", rss / arg);
        }
        // Thread create/exit cost with a little allocation in each.
        "spawn" => {
            let t0 = Instant::now();
            for _ in 0..arg {
                std::thread::spawn(|| {
                    let v: Vec<Box<u64>> = (0..100).map(Box::new).collect();
                    black_box(v);
                })
                .join()
                .unwrap();
            }
            println!("{}", ms(t0.elapsed()));
        }
        // Heap-size scaling: hold `arg` GiB live in ~1 MiB blocks, then time
        // further 1 MiB alloc/free pairs and small allocations of a new class.
        "bigheap" => {
            let mut hold: Vec<Vec<u8>> = Vec::new();
            let mut rng = Rng(5);
            for _ in 0..(arg << 10) {
                let mut v = Vec::with_capacity(((rng.next() % 512) as usize + 768) << 10);
                unsafe { v.set_len(1) };
                v[0] = 1;
                hold.push(v);
            }
            let t0 = Instant::now();
            for i in 0..20_000 {
                let mut v: Vec<u8> = Vec::with_capacity((1 << 20) + (i % 7) * 4096);
                unsafe { v.set_len(1) };
                v[0] = 1;
                black_box(&v);
            }
            let large = t0.elapsed();
            let t1 = Instant::now();
            let small: Vec<Box<[u8; 3000]>> = (0..200_000).map(|_| Box::new([0u8; 3000])).collect();
            let smallt = t1.elapsed();
            black_box((&hold, small));
            println!("1MiB alloc+free x20k {} ms, 200k new 3000B {} ms", ms(large), ms(smallt));
        }
        // Huge-alignment requests.
        "bigalign" => {
            let t0 = Instant::now();
            for i in 0..20_000 {
                let l = std::alloc::Layout::from_size_align(4096 + i % 100, 1 << 21).unwrap();
                unsafe {
                    let p = black_box(std::alloc::alloc(l));
                    assert!(!p.is_null());
                    *p = 1;
                    std::alloc::dealloc(black_box(p), l);
                }
            }
            println!("{}", ms(t0.elapsed()));
        }
        // OOM behaviour: how much can be requested before null, under RLIMIT_AS.
        "oom" => {
            unsafe {
                let lim = libc_rlimit(4 << 30);
                assert_eq!(lim, 0);
            }
            let mut got = 0usize;
            let mut hold = Vec::new();
            loop {
                let l = std::alloc::Layout::from_size_align(64 << 20, 8).unwrap();
                let p = unsafe { std::alloc::alloc(l) };
                if p.is_null() {
                    break;
                }
                got += 64;
                hold.push(p as usize);
            }
            // After exhaustion, small allocations should still work or fail cleanly.
            let mut small_ok = 0;
            for _ in 0..1000 {
                let l = std::alloc::Layout::from_size_align(100, 8).unwrap();
                if !unsafe { std::alloc::alloc(l) }.is_null() {
                    small_ok += 1;
                }
            }
            println!("reached {} MiB of 4096 MiB limit; {} / 1000 small allocs ok after", got, small_ok);
        }
        _ => panic!("unknown test"),
    }
}

extern "C" {
    fn setrlimit(resource: i32, rlim: *const [u64; 2]) -> i32;
}
unsafe fn libc_rlimit(bytes: u64) -> i32 {
    const RLIMIT_AS: i32 = 9;
    setrlimit(RLIMIT_AS, &[bytes, bytes])
}
