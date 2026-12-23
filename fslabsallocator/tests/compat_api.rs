// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Tests for `fslabsallocator_core::compat`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use fslabsallocator::core_engine::{self, compat};
use fslabsallocator::Fslabs;

#[global_allocator]
static GLOBAL: Fslabs = Fslabs;

#[test]
fn flag_encoding_matches_alignment() {
    assert_eq!(compat::MALLOC_ALIGNMENT, core_engine::MIN_ALIGN);
    for shift in 0..=12usize {
        let align = 1usize << shift;
        assert_eq!(compat::MALLOCX_LG_ALIGN(shift), shift as _);
        assert_eq!(compat::MALLOCX_ALIGN(align), shift as _);
        assert_eq!(
            compat::MALLOCX_ALIGN(align) | compat::MALLOCX_ZERO,
            (shift as core::ffi::c_int) | compat::MALLOCX_ZERO
        );
    }
}

#[test]
fn malloc_free_and_zero_size_behavior() {
    unsafe {
        // Freeing null is a no-op.
        compat::free(ptr::null_mut());

        // Zero-byte requests yield distinct, non-null, freeable addresses.
        let p1 = compat::malloc(0);
        let p2 = compat::malloc(0);
        assert!(!p1.is_null());
        assert!(!p2.is_null());
        assert_ne!(p1, p2);
        compat::free(p1);
        compat::free(p2);

        // Allocations at or above MALLOC_ALIGNMENT respect default alignment.
        for &size in &[
            compat::MALLOC_ALIGNMENT,
            compat::MALLOC_ALIGNMENT + 3,
            512,
            core_engine::SMALL_MAX,
            core_engine::SMALL_MAX + 128,
        ] {
            let p = compat::malloc(size);
            assert!(!p.is_null());
            assert_eq!(p as usize % compat::MALLOC_ALIGNMENT, 0);
            ptr::write_bytes(p.cast::<u8>(), 0x5E, size);
            compat::free_sized(p, size);
        }

        // Impossible sizes return null.
        assert!(compat::malloc(usize::MAX).is_null());
        assert!(compat::malloc(isize::MAX as usize).is_null());
    }
}

#[test]
fn calloc_zeroes_and_rejects_overflow() {
    unsafe {
        // Overflow and sizes above isize::MAX fail cleanly.
        assert!(compat::calloc(usize::MAX, 2).is_null());
        assert!(compat::calloc((isize::MAX as usize) + 1, 1).is_null());
        assert!(compat::calloc((isize::MAX as usize) / 4 + 1, 8).is_null());

        // Zero element count or size still returns a non-null freeable pointer.
        let z0 = compat::calloc(0, 64);
        let z1 = compat::calloc(64, 0);
        assert!(!z0.is_null() && !z1.is_null());
        compat::free(z0);
        compat::free(z1);

        // Dirty memory released and reallocated via calloc must be zeroed.
        for &(count, elem) in &[(37usize, 3usize), (2048, 8), (128, 4096)] {
            let total = count * elem;
            let dirty = compat::malloc(total);
            assert!(!dirty.is_null());
            ptr::write_bytes(dirty.cast::<u8>(), 0xDD, total);
            compat::free(dirty);

            let zeroed = compat::calloc(count, elem).cast::<u8>();
            assert!(!zeroed.is_null());
            assert!(core::slice::from_raw_parts(zeroed, total)
                .iter()
                .all(|&b| b == 0));
            compat::free(zeroed.cast());
        }
    }
}

#[test]
fn posix_memalign_and_aligned_alloc_validation() {
    unsafe {
        // Invalid alignments return EINVAL and leave `out` untouched.
        let sentinel = 0x1234usize as *mut c_void;
        let mut out: *mut c_void = sentinel;
        assert_eq!(compat::posix_memalign(&mut out, 0, 32), libc::EINVAL);
        assert_eq!(compat::posix_memalign(&mut out, 3, 32), libc::EINVAL);
        assert_eq!(
            compat::posix_memalign(&mut out, size_of::<usize>() / 2, 32),
            libc::EINVAL
        );
        assert_eq!(out, sentinel);

        // Unsatisfiable size returns ENOMEM and leaves `out` untouched.
        assert_eq!(
            compat::posix_memalign(&mut out, 64, isize::MAX as usize),
            libc::ENOMEM
        );
        assert_eq!(out, sentinel);

        // Valid alignments across word size to page size.
        for &align in &[size_of::<usize>(), 16, 64, 512, 4096] {
            assert_eq!(compat::posix_memalign(&mut out, align, 0), 0);
            assert!(!out.is_null());
            assert_eq!(out as usize % align, 0);
            compat::free(out);

            assert_eq!(compat::posix_memalign(&mut out, align, 99), 0);
            assert!(!out.is_null());
            assert_eq!(out as usize % align, 0);
            compat::free(out);
        }

        // aligned_alloc rejects non-powers-of-two and honors valid alignments.
        assert!(compat::aligned_alloc(0, 64).is_null());
        assert!(compat::aligned_alloc(6, 64).is_null());
        assert!(compat::aligned_alloc(48, 64).is_null());

        for &align in &[1usize, 8, 32, 4096] {
            let p = compat::aligned_alloc(align, 77);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0);
            compat::free_aligned_sized(p, align, 77);
        }
    }
}

#[test]
fn realloc_null_zero_and_category_transitions() {
    unsafe {
        // realloc(null, n) allocates.
        let mut p = compat::realloc(ptr::null_mut(), 29).cast::<u8>();
        assert!(!p.is_null());
        for i in 0..29usize {
            *p.add(i) = (i as u8).wrapping_mul(7);
        }

        // Walk through small, large (above SMALL_MAX), huge, and back down.
        let sizes = [
            128usize,
            core_engine::SMALL_MAX + 512,
            5 << 20,
            core_engine::SMALL_MAX,
            19,
        ];
        let mut preserved = 29usize;
        for &next in &sizes {
            let grown = compat::realloc(p.cast(), next).cast::<u8>();
            assert!(!grown.is_null());
            let check = preserved.min(next);
            for i in 0..check {
                assert_eq!(*grown.add(i), (i as u8).wrapping_mul(7));
            }
            p = grown;
            preserved = check;
        }

        // realloc(p, 0) frees and yields null.
        assert!(compat::realloc(p.cast(), 0).is_null());
        // realloc(null, 0) returns a unique minimal allocation.
        let z = compat::realloc(ptr::null_mut(), 0);
        assert!(!z.is_null());
        compat::free(z);
    }
}

#[test]
fn mallocx_queries_and_sized_free() {
    unsafe {
        // Overflow yields 0 from nallocx and null from mallocx.
        assert_eq!(compat::nallocx(usize::MAX - 8, 0), 0);
        assert_eq!(compat::nallocx(isize::MAX as usize, 0), 0);
        assert!(compat::mallocx(isize::MAX as usize, 0).is_null());

        for &(size, align) in &[(13usize, 1usize), (45, 64), (1500, 256), (300_000, 4096)] {
            let flags = compat::MALLOCX_ALIGN(align);
            let expected = compat::nallocx(size, flags);
            assert!(expected >= size);

            // Dirty then reallocate with MALLOCX_ZERO to ensure zeroing happens.
            let dirty = compat::mallocx(size, flags);
            assert!(!dirty.is_null());
            ptr::write_bytes(dirty.cast::<u8>(), 0xAA, size);
            compat::sdallocx(dirty, size, flags);

            let p = compat::mallocx(size, flags | compat::MALLOCX_ZERO);
            assert!(!p.is_null());
            assert_eq!(p as usize % align, 0);
            assert_eq!(compat::sallocx(p, 0), expected);
            assert_eq!(compat::malloc_usable_size(p), expected);
            assert!(core::slice::from_raw_parts(p.cast::<u8>(), size)
                .iter()
                .all(|&b| b == 0));
            compat::dallocx(p, 0);
        }
    }
}

#[test]
fn rallocx_alignment_zero_and_failure() {
    unsafe {
        let initial = 40usize;
        let mut p = compat::mallocx(initial, compat::MALLOCX_ALIGN(32)).cast::<u8>();
        assert!(!p.is_null());
        assert_eq!(p as usize % 32, 0);
        for i in 0..initial {
            *p.add(i) = 0x30 ^ (i as u8);
        }

        // Grow while strengthening alignment and zeroing the tail.
        for &(next, align) in &[
            (256usize, 128usize),
            (core_engine::SMALL_MAX + 4096, 4096),
            (6 << 20, 4096),
            (64, 64),
        ] {
            let old_usable = compat::sallocx(p.cast(), 0);
            let flags = compat::MALLOCX_ALIGN(align) | compat::MALLOCX_ZERO;
            let resized = compat::rallocx(p.cast(), next, flags).cast::<u8>();
            assert!(!resized.is_null());
            assert_eq!(resized as usize % align, 0);
            for i in 0..initial {
                assert_eq!(*resized.add(i), 0x30 ^ (i as u8));
            }
            if next > old_usable {
                assert!(
                    core::slice::from_raw_parts(resized.add(old_usable), next - old_usable)
                        .iter()
                        .all(|&b| b == 0)
                );
            }
            p = resized;
        }

        // Failed rallocx returns null and leaves existing bytes valid.
        assert!(compat::rallocx(p.cast(), isize::MAX as usize, 0).is_null());
        for i in 0..initial {
            assert_eq!(*p.add(i), 0x30 ^ (i as u8));
        }

        compat::dallocx(p.cast(), 0);
    }
}

#[test]
fn xallocx_in_place_paths_and_zeroing() {
    unsafe {
        // Large block (above SMALL_MAX) supports in-place expansion and shrink.
        let base_size = core_engine::SMALL_MAX + 65_536;
        let p = compat::mallocx(base_size, 0).cast::<u8>();
        assert!(!p.is_null());
        ptr::write_bytes(p, 0xC3, base_size);
        let original = compat::sallocx(p.cast(), 0);

        // No-op when target equals current usable size or is zero.
        assert_eq!(compat::xallocx(p.cast(), 0, 0, 0), original);
        assert_eq!(compat::xallocx(p.cast(), original, 0, 0), original);

        // Saturating addition on `extra` must not wrap or corrupt the block.
        let after_sat = compat::xallocx(p.cast(), original, usize::MAX, 0);
        assert!(after_sat >= original);
        assert_eq!(*p, 0xC3);

        // Shrink in place, fill tail check, then grow back with MALLOCX_ZERO.
        let shrunk_req = core_engine::SMALL_MAX + 1;
        let shrunk_usable = compat::xallocx(p.cast(), shrunk_req, 0, 0);
        assert!(shrunk_usable <= original);
        assert_eq!(compat::sallocx(p.cast(), 0), shrunk_usable);
        assert!(core::slice::from_raw_parts(p, shrunk_req)
            .iter()
            .all(|&b| b == 0xC3));

        let regrown = compat::xallocx(p.cast(), shrunk_usable, 128_000, compat::MALLOCX_ZERO);
        assert_eq!(compat::sallocx(p.cast(), 0), regrown);
        if regrown > shrunk_usable {
            assert!(
                core::slice::from_raw_parts(p.add(shrunk_usable), regrown - shrunk_usable)
                    .iter()
                    .all(|&b| b == 0)
            );
        }

        compat::free(p.cast());
    }
}
