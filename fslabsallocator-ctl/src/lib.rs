// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Control and introspection for `fslabsallocator`.
//!
//! This is the counterpart of `tikv-jemalloc-ctl`. jemalloc exposes its
//! controls through string-keyed `mallctl` calls into C; fslabsallocator is a
//! Rust library, so the same information is available as plain functions.
//! The module layout follows `tikv-jemalloc-ctl` where a counterpart exists.
//!
//! Statistics are always live: unlike jemalloc there is no cached snapshot to
//! refresh, so [`epoch::advance`] only exists for source compatibility.
//!
//! ```
//! #[global_allocator]
//! static ALLOC: fslabsallocator::Fslabs = fslabsallocator::Fslabs;
//!
//! use fslabsallocator_ctl::{epoch, stats};
//!
//! let v = vec![0u8; 1 << 20];
//! epoch::advance();
//! assert!(stats::allocated::read() >= v.len());
//! assert!(stats::mapped::read() >= stats::active::read());
//! ```

#![deny(missing_docs)]

use core::sync::atomic::{AtomicU64, Ordering};

use fslabsallocator_core as engine;

pub use engine::Stats;

/// Version of the allocator engine.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A full statistics snapshot.
pub fn snapshot() -> Stats {
    engine::stats()
}

macro_rules! stat {
    ($name:ident, $field:ident, $doc:expr) => {
        #[doc = $doc]
        pub mod $name {
            /// Reads the current value, in bytes.
            pub fn read() -> usize {
                fslabsallocator_core::stats().$field
            }
        }
    };
}

/// Allocator-wide statistics.
pub mod stats {
    stat!(
        allocated,
        allocated,
        "Bytes in blocks allocated by the application."
    );
    stat!(
        active,
        active,
        "Bytes in pages backing live spans, runs and huge blocks."
    );
    stat!(mapped, mapped, "Bytes mapped from the operating system.");
    stat!(small, small_allocated, "Bytes in small (slab) blocks.");
    stat!(
        large,
        large_allocated,
        "Bytes in large (segment run) blocks."
    );
    stat!(
        huge,
        huge_allocated,
        "Bytes in huge (dedicated mapping) blocks."
    );

    /// Upper bound of physically resident allocator memory: the active bytes.
    pub mod resident {
        /// Reads the current value, in bytes.
        pub fn read() -> usize {
            fslabsallocator_core::stats().active
        }
    }
}

/// Statistics epoch, kept for `tikv-jemalloc-ctl` source compatibility.
pub mod epoch {
    use super::*;

    static EPOCH: AtomicU64 = AtomicU64::new(1);

    /// Advances the epoch and returns the new value. Statistics are always
    /// current, so this has no other effect.
    pub fn advance() -> u64 {
        EPOCH.fetch_add(1, Ordering::Relaxed) + 1
    }
}

/// Per-thread controls.
pub mod thread {
    /// Returns every object cached by the calling thread to the shared pools.
    pub fn flush() {
        fslabsallocator_core::flush_thread_cache()
    }
}

/// Size-class information.
pub mod arenas {
    use fslabsallocator_core::size_class;

    /// Number of small size classes ("bins").
    pub fn nbins() -> usize {
        size_class::NUM_CLASSES
    }

    /// Object size of bin `i`, or `None` if out of range.
    pub fn bin_size(i: usize) -> Option<usize> {
        size_class::CLASS_SIZE.get(i).copied()
    }

    /// Objects per slab span of bin `i`.
    pub fn bin_nregs(i: usize) -> Option<u32> {
        size_class::CLASS_CAP.get(i).copied()
    }

    /// Bytes per slab span of bin `i`.
    pub fn bin_slab_size(i: usize) -> Option<usize> {
        size_class::CLASS_UNITS
            .get(i)
            .map(|&u| u as usize * fslabsallocator_core::UNIT)
    }

    /// Minimum alignment of allocations of at least this many bytes.
    pub fn quantum() -> usize {
        fslabsallocator_core::MIN_ALIGN
    }

    /// Largest small size class.
    pub fn small_max() -> usize {
        fslabsallocator_core::SMALL_MAX
    }
}

/// Returns unused memory to the operating system (like jemalloc's
/// `arena.<i>.purge`). Returns the number of bytes released.
pub fn purge() -> usize {
    engine::purge()
}

/// Usable size of a request, like `nallocx`.
pub fn good_size(size: usize, align: usize) -> usize {
    engine::good_size(size, align)
}
