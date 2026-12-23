//! Multi-threaded stress: random sizes, cross-thread frees, content checks.

use fslabsallocator::Fslabs;
use std::sync::mpsc;
use std::thread;

#[global_allocator]
static A: Fslabs = Fslabs;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn size(&mut self) -> usize {
        match self.next() % 100 {
            0..=69 => (self.next() % 256 + 1) as usize,
            70..=94 => (self.next() % 16_384 + 1) as usize,
            95..=98 => (self.next() % 600_000 + 1) as usize,
            _ => (self.next() % (6 << 20) + 1) as usize,
        }
    }
}

fn fill(v: &mut [u8], tag: u8) {
    for (i, b) in v.iter_mut().enumerate() {
        *b = tag.wrapping_add(i as u8);
    }
}

fn check(v: &[u8], tag: u8) {
    for (i, &b) in v.iter().enumerate().step_by(97) {
        assert_eq!(b, tag.wrapping_add(i as u8));
    }
}

#[test]
fn random_churn_with_cross_thread_frees() {
    const THREADS: usize = 8;
    const OPS: usize = 40_000;
    let (txs, rxs): (Vec<_>, Vec<_>) = (0..THREADS)
        .map(|_| mpsc::channel::<(Vec<u8>, u8)>())
        .unzip();
    let handles: Vec<_> = rxs
        .into_iter()
        .enumerate()
        .map(|(t, rx)| {
            let txs = txs.clone();
            thread::spawn(move || {
                let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ ((t as u64 + 1) * 0x1234_5678));
                let mut live: Vec<(Vec<u8>, u8)> = Vec::new();
                for i in 0..OPS {
                    match rng.next() % 4 {
                        0 | 1 => {
                            let mut v = vec![0u8; rng.size()];
                            let tag = rng.next() as u8;
                            fill(&mut v, tag);
                            live.push((v, tag));
                        }
                        2 if !live.is_empty() => {
                            let idx = (rng.next() as usize) % live.len();
                            let (mut v, tag) = live.swap_remove(idx);
                            check(&v, tag);
                            let new = rng.size();
                            let old = v.len();
                            v.resize(new, 0);
                            if new > old {
                                fill(&mut v[old..], tag.wrapping_add(old as u8));
                            }
                            v.shrink_to_fit();
                            check(&v, tag);
                            live.push((v, tag));
                        }
                        _ if !live.is_empty() => {
                            let idx = (rng.next() as usize) % live.len();
                            let item = live.swap_remove(idx);
                            check(&item.0, item.1);
                            // Hand every other block to another thread to free.
                            if i % 2 == 0 {
                                let _ = txs[(t + 1 + i) % THREADS].send(item);
                            }
                        }
                        _ => {}
                    }
                    while let Ok((v, tag)) = rx.try_recv() {
                        check(&v, tag);
                    }
                }
                drop(txs);
                for (v, tag) in live {
                    check(&v, tag);
                }
                rx
            })
        })
        .collect();
    drop(txs);
    for h in handles {
        let rx = h.join().unwrap();
        for (v, tag) in rx.try_iter() {
            check(&v, tag);
        }
    }
}

#[test]
fn many_short_lived_threads() {
    for _ in 0..200 {
        thread::spawn(|| {
            let v: Vec<Box<[u8; 48]>> = (0..500).map(|_| Box::new([7u8; 48])).collect();
            assert!(v.iter().all(|b| b[47] == 7));
        })
        .join()
        .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn fork_while_allocating() {
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let stop = stop.clone();
            thread::spawn(move || {
                let mut n = 0u64;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let v: Vec<Vec<u8>> = (0..64).map(|i| vec![0u8; 16 << (i % 12)]).collect();
                    n += v.len() as u64;
                }
                n
            })
        })
        .collect();
    for _ in 0..20 {
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // Child: allocate heavily, then exit without running destructors.
            let v: Vec<Vec<u8>> = (0..1000).map(|i| vec![1u8; i * 37 + 1]).collect();
            let ok = v.iter().enumerate().all(|(i, x)| x.len() == i * 37 + 1);
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        unsafe { libc::waitpid(pid, &mut status, 0) };
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for w in workers {
        w.join().unwrap();
    }
}
