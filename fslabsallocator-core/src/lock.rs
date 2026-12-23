// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
//
// Licensed under either of:
//   * Apache License, Version 2.0 (see LICENSE-APACHE or http://www.apache.org/licenses/LICENSE-2.0)
//   * FinSentry Labs Public License, Version 1.0 (see LICENSE-FINSENTRY)
// at your option.
//
// Under the FinSentry Labs Public License, Version 1.0, this Source Code Form
// is "Incompatible With Secondary Licenses". See NOTICE for attribution and
// good-faith notices.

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
