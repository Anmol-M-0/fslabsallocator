// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! fslabsallocator: a fast general-purpose memory allocator for Rust,
//! written entirely in Rust.
//!
//! This crate is the successor of `tikv-jemallocator`. Instead of binding the
//! jemalloc C library it is backed by [`fslabsallocator_core`], a pure-Rust
//! allocator with the same overall design (size-classed slabs, per-thread
//! caches, segment-backed large runs, in-place huge resizing). No C compiler,
//! no build script and no `unsafe extern` symbols are involved.
//!
//! The main export is [`Fslabs`], which implements [`GlobalAlloc`] (and the
//! unstable `Allocator` trait with the `alloc_trait` feature):
//!
//! ```rust
//! use fslabsallocator::Fslabs;
//!
//! #[global_allocator]
//! static GLOBAL: Fslabs = Fslabs;
//!
//! fn main() {
//!     let v: Vec<u64> = (0..1000).collect();
//!     assert_eq!(v.iter().sum::<u64>(), 499_500);
//! }
//! ```
//!
//! `GlobalAlloc` passes the original layout to the engine, so deallocation
//! needs no metadata lookup for small blocks.

#![deny(missing_docs)]
#![no_std]
#![cfg_attr(feature = "alloc_trait", feature(allocator_api))]
#![cfg_attr(feature = "alloc_trait", allow(stable_features))]

use core::alloc::{GlobalAlloc, Layout};

pub use fslabsallocator_core as core_engine;

/// Handle to the fslabsallocator allocator.
///
/// The type has no state; every instance refers to the same process-wide
/// allocator.
#[derive(Copy, Clone, Default, Debug)]
pub struct Fslabs;

/// Name kept for code migrating from `tikv-jemallocator`.
#[deprecated(note = "use `Fslabs`")]
pub type Jemalloc = Fslabs;

// Assumes a condition that always holds under the `GlobalAlloc` contract.
macro_rules! assume {
    ($e:expr) => {
        debug_assert!($e);
        if !($e) {
            unsafe { core::hint::unreachable_unchecked() }
        }
    };
}

unsafe impl GlobalAlloc for Fslabs {
    #[inline(always)]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        assume!(layout.size() != 0);
        fslabsallocator_core::alloc(layout.size(), layout.align())
    }

    #[inline(always)]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        assume!(layout.size() != 0);
        fslabsallocator_core::alloc_zeroed(layout.size(), layout.align())
    }

    #[inline(always)]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        assume!(!ptr.is_null());
        assume!(layout.size() != 0);
        fslabsallocator_core::dealloc(ptr, layout.size(), layout.align())
    }

    #[inline(always)]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        assume!(layout.size() != 0);
        assume!(new_size != 0);
        fslabsallocator_core::realloc(ptr, layout.size(), layout.align(), new_size)
    }
}

#[cfg(feature = "alloc_trait")]
mod allocator;

/// Return the usable size of the allocation pointed to by `ptr`.
///
/// The value may be larger than the size requested. It is provided for
/// introspection only; writing past the requested size is not allowed.
///
/// # Safety
///
/// `ptr` must be the base address of a live allocation made by `Fslabs`.
/// Zero-sized blocks from the `Allocator` API (dangling pointers) do not count.
#[inline]
pub unsafe fn usable_size<T>(ptr: *const T) -> usize {
    fslabsallocator_core::usable_size(ptr as *const u8)
}

/// Return every object the calling thread has cached to the shared pools.
/// Threads do this automatically when they exit.
#[inline]
pub fn flush_thread_cache() {
    fslabsallocator_core::flush_thread_cache()
}

/// Return unused memory to the operating system; returns the bytes released.
///
/// Pooled memory is also returned automatically after about a second of
/// disuse, but free space inside partly used segments is only released here.
/// Services whose heap shrinks a lot should call this periodically.
#[inline]
pub fn purge() -> usize {
    fslabsallocator_core::purge()
}
