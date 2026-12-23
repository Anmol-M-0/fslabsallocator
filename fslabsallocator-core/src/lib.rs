// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! The fslabsallocator engine: a general-purpose memory allocator written
//! entirely in Rust.
//!
//! It follows the same broad design as jemalloc, without any C code:
//!
//! * requests up to [`SMALL_MAX`] (256 KiB) are rounded to one of 53 size
//!   classes (at most 25% internal fragmentation) and served from *slab spans*;
//! * each thread keeps a lock-free cache of free objects per class, which
//!   refills from and flushes to per-class central lists in batches;
//! * medium requests are served as runs of 64 KiB units inside 4 MiB
//!   segments and can grow and shrink in place; segments are split over up
//!   to 16 arenas with independent locks;
//! * huge requests get dedicated mappings that grow and shrink in place, move
//!   with `mremap` instead of copying on Linux, and are cached after free;
//! * free segments go to a bounded shared pool and are returned to the OS
//!   after about a second of disuse, or at once by [`purge`];
//! * metadata lookup is a mask and two loads: no radix tree, no hashing.
//!
//! See `docs/ARCHITECTURE.md` in the repository for the full design and
//! `docs/LIMITS.md` for known limits.
//!
//! The functions here are the raw interface. Most users want the
//! `fslabsallocator` crate, which wraps them in `GlobalAlloc` and `Allocator`
//! implementations.
//!
//! # Safety contract
//!
//! The `unsafe` functions follow the `GlobalAlloc` rules: sizes are nonzero,
//! alignments are powers of two, and a block is released with the size and
//! alignment it was allocated (or last resized) with, unless the function is
//! documented as unsized.

#![deny(missing_docs)]
#![allow(clippy::missing_safety_doc)]

use core::ptr;

mod fork;
mod lock;
mod os;
mod segment;
pub mod size_class;
mod small;

pub mod compat;

use segment::{CLASS_LARGE, KIND_HUGE};
use size_class::{class_of_aligned, units_for, CLASS_SIZE};

pub use size_class::{MIN_ALIGN, SMALL_MAX};

/// log2 of the segment size.
pub const SEG_SHIFT: usize = 22;
/// Segment size and alignment (4 MiB).
pub const SEG_SIZE: usize = 1 << SEG_SHIFT;
pub(crate) const SEG_MASK: usize = SEG_SIZE - 1;
/// log2 of the unit size.
pub const UNIT_SHIFT: usize = 16;
/// Allocation unit inside a segment (64 KiB).
pub const UNIT: usize = 1 << UNIT_SHIFT;
pub(crate) const UNITS_PER_SEG: usize = SEG_SIZE / UNIT;

/// Largest alignment served from segments; larger ones get huge mappings.
const MAX_LARGE_ALIGN_UNITS: usize = 32;

/// Shape of a large run: (units, alignment in units).
#[inline]
fn large_shape(size: usize, align: usize) -> Option<(usize, usize)> {
    let a = align >> UNIT_SHIFT;
    if a > MAX_LARGE_ALIGN_UNITS || size > SEG_SIZE {
        return None;
    }
    let a = if a == 0 { 1 } else { a };
    let n = units_for(size);
    if n <= UNITS_PER_SEG - a {
        Some((n, a))
    } else {
        None
    }
}

/// Allocates `size` bytes aligned to `align`. Returns null on failure.
///
/// # Safety
/// `size` must be nonzero and `align` a power of two.
#[inline(always)]
pub unsafe fn alloc(size: usize, align: usize) -> *mut u8 {
    // The common case is kept free of calls so it needs no stack frame;
    // everything else is a tail call.
    if align <= MIN_ALIGN && size <= SMALL_MAX {
        let s = if size < align { align } else { size };
        return small::alloc_small(size_class::class_of(s));
    }
    alloc_other(size, align)
}

#[cold]
#[inline(never)]
unsafe fn alloc_other(size: usize, align: usize) -> *mut u8 {
    match class_of_aligned(size, align) {
        Some(c) => small::alloc_small(c),
        None => alloc_big(size, align, false),
    }
}

/// Like [`alloc`], but the first `size` bytes are zeroed.
///
/// # Safety
/// Same as [`alloc`].
#[inline]
pub unsafe fn alloc_zeroed(size: usize, align: usize) -> *mut u8 {
    match class_of_aligned(size, align) {
        Some(c) => {
            let p = small::alloc_small(c);
            if !p.is_null() {
                ptr::write_bytes(p, 0, size);
            }
            p
        }
        None => alloc_big(size, align, true),
    }
}

#[cold]
unsafe fn alloc_big(size: usize, align: usize, zero: bool) -> *mut u8 {
    if let Some((n, a)) = large_shape(size, align) {
        if let Some((span, clean)) = segment::alloc_run(n, a, CLASS_LARGE) {
            let p = (*span).start;
            if zero && !clean {
                ptr::write_bytes(p, 0, size);
            }
            return p;
        }
        return ptr::null_mut();
    }
    segment::huge_alloc(size, align, zero)
}

/// Releases a block allocated with this `size` and `align`.
///
/// # Safety
/// `ptr` must be a live block from this allocator with that layout.
#[inline(always)]
pub unsafe fn dealloc(ptr: *mut u8, size: usize, align: usize) {
    if align <= MIN_ALIGN && size <= SMALL_MAX {
        let s = if size < align { align } else { size };
        return small::dealloc_small(ptr, size_class::class_of(s));
    }
    dealloc_other(ptr, size, align)
}

#[cold]
#[inline(never)]
unsafe fn dealloc_other(ptr: *mut u8, size: usize, align: usize) {
    match class_of_aligned(size, align) {
        Some(c) => small::dealloc_small(ptr, c),
        None => free_big(ptr),
    }
}

#[cold]
unsafe fn free_big(ptr: *mut u8) {
    if segment::kind_of(ptr) == KIND_HUGE {
        segment::huge_free(ptr)
    } else {
        segment::free_run(segment::span_of(ptr))
    }
}

/// Releases a block without knowing its layout. Null is ignored.
///
/// # Safety
/// `ptr` must be null or a live block from this allocator.
#[inline]
pub unsafe fn free(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    if segment::kind_of(ptr) == KIND_HUGE {
        return segment::huge_free(ptr);
    }
    let span = segment::span_of(ptr);
    let class = (*span).class;
    if class == CLASS_LARGE {
        segment::free_run(span)
    } else {
        small::dealloc_small(ptr, class as usize)
    }
}

/// Bytes usable at `ptr`: at least the requested size.
///
/// # Safety
/// `ptr` must be a live block from this allocator.
#[inline]
pub unsafe fn usable_size(ptr: *const u8) -> usize {
    if segment::kind_of(ptr) == KIND_HUGE {
        return (*segment::huge_of(ptr)).usable;
    }
    let span = segment::span_of(ptr);
    let class = (*span).class;
    if class == CLASS_LARGE {
        ((*span).nunits as usize) << UNIT_SHIFT
    } else {
        CLASS_SIZE[class as usize]
    }
}

/// The usable size a request of `size` bytes at `align` would get, or 0 if
/// it cannot be served.
pub fn good_size(size: usize, align: usize) -> usize {
    let size = if size == 0 { 1 } else { size };
    if !align.is_power_of_two() {
        return 0;
    }
    if let Some(c) = class_of_aligned(size, align) {
        return CLASS_SIZE[c];
    }
    if let Some((n, _)) = large_shape(size, align) {
        return n << UNIT_SHIFT;
    }
    match size.checked_add(UNIT - 1) {
        Some(s) if s <= isize::MAX as usize => s & !(UNIT - 1),
        _ => 0,
    }
}

/// Resizes a large or huge block without copying. Returns the block (which
/// only moves for huge blocks with `may_move`) or null, and the offset from
/// which the bytes are known to be zero.
unsafe fn resize_big(ptr: *mut u8, new_size: usize, may_move: bool) -> (*mut u8, usize) {
    if new_size > isize::MAX as usize {
        return (ptr::null_mut(), 0);
    }
    if segment::kind_of(ptr) == KIND_HUGE {
        let old_usable = (*segment::huge_of(ptr)).usable;
        let p = segment::huge_resize(ptr, new_size, may_move);
        return (p, old_usable);
    }
    let span = segment::span_of(ptr);
    let old_n = (*span).nunits as usize;
    let new_n = units_for(new_size);
    if new_n == old_n {
        (ptr, usize::MAX)
    } else if new_n < old_n {
        if new_n == 0 {
            return (ptr::null_mut(), 0);
        }
        segment::shrink_run(span, new_n);
        (ptr, usize::MAX)
    } else if new_n < UNITS_PER_SEG {
        match segment::grow_run(span, new_n) {
            Some(true) => (ptr, old_n << UNIT_SHIFT),
            Some(false) => (ptr, usize::MAX),
            None => (ptr::null_mut(), 0),
        }
    } else {
        (ptr::null_mut(), 0)
    }
}

#[inline]
unsafe fn zero_tail(p: *mut u8, old_size: usize, new_size: usize, zero_from: usize) {
    let end = if new_size < zero_from {
        new_size
    } else {
        zero_from
    };
    if end > old_size {
        ptr::write_bytes(p.add(old_size), 0, end - old_size);
    }
}

/// Resizes a block in place, keeping its address. Returns whether it did.
///
/// # Safety
/// `ptr` must be a live block allocated with `old_size` and `align`;
/// `new_size` must be nonzero. On success the block's layout becomes
/// `new_size`/`align`; bytes past `old_size` are uninitialised.
pub unsafe fn resize_in_place(
    ptr: *mut u8,
    old_size: usize,
    align: usize,
    new_size: usize,
) -> bool {
    match class_of_aligned(old_size, align) {
        Some(c) => class_of_aligned(new_size, align) == Some(c),
        None => {
            class_of_aligned(new_size, align).is_none()
                && !resize_big(ptr, new_size, false).0.is_null()
        }
    }
}

/// Resizes a block, moving it if needed. Returns null on failure, leaving
/// the original block untouched.
///
/// # Safety
/// `ptr` must be a live block allocated with `old_size` and `align`;
/// `new_size` must be nonzero.
#[inline]
pub unsafe fn realloc(ptr: *mut u8, old_size: usize, align: usize, new_size: usize) -> *mut u8 {
    realloc_inner(ptr, old_size, align, new_size, false)
}

/// Like [`realloc`], but bytes from `old_size` to `new_size` are zeroed.
///
/// # Safety
/// Same as [`realloc`].
#[inline]
pub unsafe fn realloc_zeroed(
    ptr: *mut u8,
    old_size: usize,
    align: usize,
    new_size: usize,
) -> *mut u8 {
    realloc_inner(ptr, old_size, align, new_size, true)
}

#[inline(always)]
unsafe fn realloc_inner(
    ptr: *mut u8,
    old_size: usize,
    align: usize,
    new_size: usize,
    zero: bool,
) -> *mut u8 {
    let new_class = class_of_aligned(new_size, align);
    match class_of_aligned(old_size, align) {
        Some(c) => {
            if new_class == Some(c) {
                if zero {
                    zero_tail(ptr, old_size, new_size, usize::MAX);
                }
                return ptr;
            }
        }
        None if new_class.is_none() => {
            let (p, zero_from) = resize_big(ptr, new_size, true);
            if !p.is_null() {
                if zero {
                    zero_tail(p, old_size, new_size, zero_from);
                }
                return p;
            }
        }
        None => {}
    }
    realloc_move(ptr, old_size, align, new_size, zero)
}

#[cold]
unsafe fn realloc_move(
    ptr: *mut u8,
    old_size: usize,
    align: usize,
    new_size: usize,
    zero: bool,
) -> *mut u8 {
    let new = if zero {
        alloc_zeroed(new_size, align)
    } else {
        alloc(new_size, align)
    };
    if !new.is_null() {
        let n = if old_size < new_size {
            old_size
        } else {
            new_size
        };
        ptr::copy_nonoverlapping(ptr, new, n);
        dealloc(ptr, old_size, align);
    }
    new
}

/// Resizes a block to a layout with a different alignment. The block stays
/// in place when its address already meets `new_align` and both layouts map
/// to the same size class (or both are large/huge and can be resized in
/// place); otherwise it moves. Bytes from `old_size` to `new_size` are
/// zeroed when `zero` is set. Returns null on failure, leaving the original
/// block untouched.
///
/// # Safety
/// `ptr` must be a live block allocated with `old_size` and `old_align`;
/// `new_size` must be nonzero and `new_align` a power of two.
pub unsafe fn realloc_aligned(
    ptr: *mut u8,
    old_size: usize,
    old_align: usize,
    new_size: usize,
    new_align: usize,
    zero: bool,
) -> *mut u8 {
    if old_align == new_align {
        return realloc_inner(ptr, old_size, old_align, new_size, zero);
    }
    if (ptr as usize) & (new_align - 1) == 0 {
        match (
            class_of_aligned(old_size, old_align),
            class_of_aligned(new_size, new_align),
        ) {
            (Some(a), Some(b)) if a == b => {
                if zero {
                    zero_tail(ptr, old_size, new_size, usize::MAX);
                }
                return ptr;
            }
            (None, None) => {
                let (p, zero_from) = resize_big(ptr, new_size, false);
                if !p.is_null() {
                    if zero {
                        zero_tail(p, old_size, new_size, zero_from);
                    }
                    return p;
                }
            }
            _ => {}
        }
    }
    let new = if zero {
        alloc_zeroed(new_size, new_align)
    } else {
        alloc(new_size, new_align)
    };
    if !new.is_null() {
        let n = if old_size < new_size {
            old_size
        } else {
            new_size
        };
        ptr::copy_nonoverlapping(ptr, new, n);
        dealloc(ptr, old_size, old_align);
    }
    new
}

/// Resizes a block without knowing its layout, like C `realloc` with an
/// alignment. Null `ptr` allocates.
///
/// # Safety
/// `ptr` must be null or a live block from this allocator; `new_size` must
/// be nonzero.
pub unsafe fn realloc_unsized(ptr: *mut u8, align: usize, new_size: usize) -> *mut u8 {
    if ptr.is_null() {
        return alloc(new_size, align);
    }
    let new_class = class_of_aligned(new_size, align);
    let old_usable = usable_size(ptr);
    if (ptr as usize) & (align - 1) == 0 {
        if segment::kind_of(ptr) == KIND_HUGE || (*segment::span_of(ptr)).class == CLASS_LARGE {
            if new_class.is_none() {
                let (p, _) = resize_big(ptr, new_size, true);
                if !p.is_null() {
                    return p;
                }
            }
        } else if new_class == Some((*segment::span_of(ptr)).class as usize) {
            return ptr;
        }
    }
    let new = alloc(new_size, align);
    if !new.is_null() {
        let n = if old_usable < new_size {
            old_usable
        } else {
            new_size
        };
        ptr::copy_nonoverlapping(ptr, new, n);
        free(ptr);
    }
    new
}

/// Returns every object cached by the calling thread to the shared lists.
/// Threads flush automatically when they exit.
pub fn flush_thread_cache() {
    small::flush_thread_cache()
}

/// Returns unused memory to the operating system: the shared segment pool,
/// the huge-block cache, fully free segments and the free units of partly
/// used segments (purged with `madvise` on Unix). Returns the number of bytes
/// released or purged.
///
/// Memory is also returned automatically (pooled memory after about a second
/// of disuse), but free units inside partly used segments only go back here.
/// Long-running programs whose heap shrinks a lot should call this
/// periodically, for example every few seconds.
pub fn purge() -> usize {
    small::drain_all();
    segment::purge()
}

/// Allocator-wide statistics, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stats {
    /// Bytes in blocks handed out (thread-cached small objects count as allocated).
    pub allocated: usize,
    /// Small-class bytes handed out.
    pub small_allocated: usize,
    /// Large-run bytes handed out.
    pub large_allocated: usize,
    /// Huge-mapping bytes handed out.
    pub huge_allocated: usize,
    /// Bytes in spans, runs and huge mappings in use.
    pub active: usize,
    /// Bytes mapped from the operating system.
    pub mapped: usize,
    /// Segments mapped.
    pub segments: usize,
    /// Small spans in use.
    pub spans: usize,
}

/// A snapshot of allocator statistics.
pub fn stats() -> Stats {
    use core::sync::atomic::Ordering::Relaxed;
    let mut s = Stats::default();
    for (c, &size) in CLASS_SIZE.iter().enumerate() {
        let (out, spans) = small::class_stats(c);
        s.small_allocated += out * size;
        s.spans += spans;
    }
    let seg = segment::seg_stats();
    s.large_allocated = seg.large;
    s.huge_allocated = segment::HUGE_ACTIVE.load(Relaxed);
    s.allocated = s.small_allocated + s.large_allocated + s.huge_allocated;
    s.active = seg.active + s.huge_allocated;
    s.mapped = segment::MAPPED.load(Relaxed);
    s.segments = seg.segments;
    s
}
