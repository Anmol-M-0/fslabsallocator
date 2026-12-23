// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! `core::alloc::Allocator` support (feature `alloc_trait`).

use core::alloc::{AllocError, Allocator, Layout};
use core::ptr::NonNull;

use fslabsallocator_core as engine;

use super::Fslabs;

#[inline]
fn block(base: NonNull<u8>, len: usize) -> NonNull<[u8]> {
    NonNull::slice_from_raw_parts(base, len)
}

#[inline]
fn zero_block(layout: &Layout) -> NonNull<[u8]> {
    // An aligned, non-null pointer that refers to no allocator memory.
    let dangling = unsafe { NonNull::new_unchecked(layout.align() as *mut u8) };
    block(dangling, 0)
}

impl Fslabs {
    #[inline(always)]
    unsafe fn resize(
        &self,
        ptr: NonNull<u8>,
        old: Layout,
        new: Layout,
        zeroed: bool,
    ) -> Result<NonNull<[u8]>, AllocError> {
        if old.size() == 0 {
            return if zeroed {
                self.allocate_zeroed(new)
            } else {
                self.allocate(new)
            };
        }
        if new.size() == 0 {
            unsafe { self.deallocate(ptr, old) };
            return Ok(zero_block(&new));
        }
        let p = unsafe {
            engine::realloc_aligned(
                ptr.as_ptr(),
                old.size(),
                old.align(),
                new.size(),
                new.align(),
                zeroed,
            )
        };
        NonNull::new(p)
            .map(|p| block(p, new.size()))
            .ok_or(AllocError)
    }
}

unsafe impl Allocator for Fslabs {
    #[inline]
    fn allocate(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(zero_block(&layout));
        }
        NonNull::new(unsafe { engine::alloc(layout.size(), layout.align()) })
            .map(|p| block(p, layout.size()))
            .ok_or(AllocError)
    }

    #[inline]
    fn allocate_zeroed(&self, layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if layout.size() == 0 {
            return Ok(zero_block(&layout));
        }
        NonNull::new(unsafe { engine::alloc_zeroed(layout.size(), layout.align()) })
            .map(|p| block(p, layout.size()))
            .ok_or(AllocError)
    }

    #[inline]
    unsafe fn deallocate(&self, ptr: NonNull<u8>, layout: Layout) {
        if layout.size() != 0 {
            unsafe { engine::dealloc(ptr.as_ptr(), layout.size(), layout.align()) }
        }
    }

    #[inline]
    unsafe fn grow(
        &self,
        ptr: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        unsafe { self.resize(ptr, old, new, false) }
    }

    #[inline]
    unsafe fn grow_zeroed(
        &self,
        ptr: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        unsafe { self.resize(ptr, old, new, true) }
    }

    #[inline]
    unsafe fn shrink(
        &self,
        ptr: NonNull<u8>,
        old: Layout,
        new: Layout,
    ) -> Result<NonNull<[u8]>, AllocError> {
        unsafe { self.resize(ptr, old, new, false) }
    }
}
