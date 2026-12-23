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
