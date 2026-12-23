// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! A tiny test-and-test-and-set spin lock that yields under contention.
//!
//! The allocator cannot use `std::sync::Mutex` for its global state because
//! the locks must be taken and released across `fork` (see `fork.rs`), which
//! needs explicit `lock`/`unlock` rather than guards.

use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, Ordering};

pub struct RawLock {
    locked: AtomicBool,
}

impl RawLock {
    pub const fn new() -> Self {
        RawLock {
            locked: AtomicBool::new(false),
        }
    }

    #[inline(always)]
    pub fn lock(&self) {
        if self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            self.lock_slow();
        }
    }

    #[cold]
    #[inline(never)]
    fn lock_slow(&self) {
        let mut spins = 0u32;
        loop {
            while self.locked.load(Ordering::Relaxed) {
                if spins < 64 {
                    for _ in 0..(1u32 << (spins / 8).min(6)) {
                        spin_loop();
                    }
                    spins += 1;
                } else {
                    std::thread::yield_now();
                }
            }
            if self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                return;
            }
        }
    }

    /// # Safety
    /// The lock must be held by the caller (or by the forking thread, in the
    /// child after `fork`).
    #[inline(always)]
    pub unsafe fn unlock(&self) {
        self.locked.store(false, Ordering::Release);
    }
}
