// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! A malloc-style interface mirroring the functions `tikv-jemalloc-sys`
//! exposed (`malloc`, `mallocx`, `sdallocx`, `nallocx`, ...), implemented in
//! Rust on top of this crate. These are ordinary Rust functions: they do not
//! export or replace the C symbols of the same names.
//!
//! Flags use jemalloc's encoding: the low 6 bits hold log2 of the alignment
//! ([`MALLOCX_ALIGN`], [`MALLOCX_LG_ALIGN`]) and [`MALLOCX_ZERO`] requests
//! zeroed memory.

#![allow(non_snake_case)]

use core::ffi::{c_int, c_void};
use core::ptr;

/// Alignment of every allocation of at least this many bytes made without an
/// explicit alignment.
pub const MALLOC_ALIGNMENT: usize = crate::MIN_ALIGN;

/// Request zeroed memory.
pub const MALLOCX_ZERO: c_int = 0x40;

/// Align to `1 << la` bytes.
#[inline]
pub const fn MALLOCX_LG_ALIGN(la: usize) -> c_int {
    la as c_int
}

/// Align to `align` bytes (a power of two).
#[inline]
pub const fn MALLOCX_ALIGN(align: usize) -> c_int {
    align.trailing_zeros() as c_int
}

#[inline]
fn flags_align(flags: c_int) -> usize {
    1usize << (flags & 0x3f)
}

#[inline]
fn nonzero(size: usize) -> usize {
    if size == 0 {
        1
    } else {
        size
    }
}

/// `malloc`: `size` bytes, aligned to [`MALLOC_ALIGNMENT`] when `size` is at
/// least that large. Zero bytes yields a unique minimal allocation.
#[inline]
pub unsafe fn malloc(size: usize) -> *mut c_void {
    crate::alloc(nonzero(size), 1).cast()
}

/// `calloc`: zeroed array of `number` items of `size` bytes, null on overflow.
#[inline]
pub unsafe fn calloc(number: usize, size: usize) -> *mut c_void {
    match number.checked_mul(size) {
        Some(n) if n <= isize::MAX as usize => crate::alloc_zeroed(nonzero(n), 1).cast(),
        _ => ptr::null_mut(),
    }
}

/// `posix_memalign`. Returns 0, `EINVAL` or `ENOMEM`.
pub unsafe fn posix_memalign(out: *mut *mut c_void, alignment: usize, size: usize) -> c_int {
    if !alignment.is_power_of_two() || alignment < core::mem::size_of::<usize>() {
        return libc::EINVAL;
    }
    let p = crate::alloc(nonzero(size), alignment);
    if p.is_null() {
        return libc::ENOMEM;
    }
    *out = p.cast();
    0
}

/// `aligned_alloc`. Null for a non-power-of-two alignment.
pub unsafe fn aligned_alloc(alignment: usize, size: usize) -> *mut c_void {
    if !alignment.is_power_of_two() {
        return ptr::null_mut();
    }
    crate::alloc(nonzero(size), alignment).cast()
}

/// `realloc`. Null `ptr` allocates; size 0 frees and returns null.
pub unsafe fn realloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if size == 0 && !ptr.is_null() {
        crate::free(ptr.cast());
        return ptr::null_mut();
    }
    crate::realloc_unsized(ptr.cast(), 1, nonzero(size)).cast()
}

/// `free`. Null is ignored.
#[inline]
pub unsafe fn free(ptr: *mut c_void) {
    crate::free(ptr.cast())
}

/// `free_sized`.
#[inline]
pub unsafe fn free_sized(ptr: *mut c_void, _size: usize) {
    crate::free(ptr.cast())
}

/// `free_aligned_sized` (C23): frees a block from `aligned_alloc`.
#[inline]
pub unsafe fn free_aligned_sized(ptr: *mut c_void, _alignment: usize, _size: usize) {
    crate::free(ptr.cast())
}

/// `mallocx`: allocation with alignment/zero flags. `size` must be nonzero.
#[inline]
pub unsafe fn mallocx(size: usize, flags: c_int) -> *mut c_void {
    let align = flags_align(flags);
    if flags & MALLOCX_ZERO != 0 {
        crate::alloc_zeroed(size, align).cast()
    } else {
        crate::alloc(size, align).cast()
    }
}

/// `rallocx`: resize with flags, moving if needed. Null on failure.
pub unsafe fn rallocx(ptr: *mut c_void, size: usize, flags: c_int) -> *mut c_void {
    let align = flags_align(flags);
    if flags & MALLOCX_ZERO != 0 {
        let old = crate::usable_size(ptr.cast());
        let p = crate::realloc_unsized(ptr.cast(), align, size);
        if !p.is_null() && size > old {
            ptr::write_bytes(p.add(old), 0, size - old);
        }
        return p.cast();
    }
    crate::realloc_unsized(ptr.cast(), align, size).cast()
}

/// `xallocx`: resize in place to at least `size` (and up to `size + extra`
/// if possible). Returns the resulting usable size.
pub unsafe fn xallocx(ptr: *mut c_void, size: usize, extra: usize, flags: c_int) -> usize {
    let align = flags_align(flags);
    let p = ptr as *mut u8;
    let old = crate::usable_size(p);
    let target = size.saturating_add(extra);
    for want in [target, size] {
        if want == 0 || want == old {
            continue;
        }
        if crate::resize_in_place(p, old, align, want) {
            break;
        }
    }
    let new = crate::usable_size(p);
    if flags & MALLOCX_ZERO != 0 && new > old {
        ptr::write_bytes(p.add(old), 0, new - old);
    }
    new
}

/// `sallocx`: usable size of a live block.
#[inline]
pub unsafe fn sallocx(ptr: *const c_void, _flags: c_int) -> usize {
    crate::usable_size(ptr.cast())
}

/// `dallocx`: free.
#[inline]
pub unsafe fn dallocx(ptr: *mut c_void, _flags: c_int) {
    crate::free(ptr.cast())
}

/// `sdallocx`: sized free. `size` must be the size requested (or any size
/// between it and the usable size, for blocks never resized in place).
#[inline]
pub unsafe fn sdallocx(ptr: *mut c_void, size: usize, flags: c_int) {
    crate::dealloc(ptr.cast(), size, flags_align(flags))
}

/// `nallocx`: usable size a `mallocx(size, flags)` would return, 0 if none.
#[inline]
pub fn nallocx(size: usize, flags: c_int) -> usize {
    crate::good_size(size, flags_align(flags))
}

/// `malloc_usable_size`.
#[inline]
pub unsafe fn malloc_usable_size(ptr: *const c_void) -> usize {
    crate::usable_size(ptr.cast())
}
