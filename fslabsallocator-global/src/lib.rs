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
