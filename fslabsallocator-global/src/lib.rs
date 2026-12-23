// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Sets `fslabsallocator` as the `#[global_allocator]`.
//!
//! ```toml
//! [dependencies]
//! fslabsallocator-global = "0.1"
//! ```
//!
//! Link the crate from your binary:
//!
//! ```rust
//! use fslabsallocator_global as _;
//! ```
//!
//! fslabsallocator is pure Rust, so unlike jemalloc it is enabled on every
//! target.

#![no_std]

/// The global allocator.
#[global_allocator]
pub static FSLABS: fslabsallocator::Fslabs = fslabsallocator::Fslabs;

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec::Vec;

    #[test]
    fn is_global() {
        let _ = super::FSLABS;
        let v: Vec<u32> = (0..100).collect();
        assert_eq!(v.len(), 100);
    }
}
