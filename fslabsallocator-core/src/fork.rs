// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Fork safety: every allocator lock is taken before `fork` and released in
//! both parent and child, so the child never inherits a lock held by a thread
//! that no longer exists.

use core::sync::atomic::{AtomicBool, Ordering};

static REGISTERED: AtomicBool = AtomicBool::new(false);

#[inline]
pub fn ensure_registered() {
    if !REGISTERED.load(Ordering::Relaxed) {
        register();
    }
}

#[cold]
fn register() {
    let first = !REGISTERED.swap(true, Ordering::AcqRel);
    #[cfg(unix)]
    if first {
        unsafe {
            libc::pthread_atfork(Some(prepare), Some(release), Some(release));
        }
    }
    #[cfg(not(unix))]
    let _ = first;
}

#[cfg(unix)]
unsafe extern "C" fn prepare() {
    crate::small::lock_all();
    crate::segment::lock_all();
}

#[cfg(unix)]
unsafe extern "C" fn release() {
    crate::segment::unlock_all();
    crate::small::unlock_all();
}
