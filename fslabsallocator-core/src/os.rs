// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Virtual memory from the operating system.
//!
//! On Unix this uses `mmap`/`munmap`/`madvise` (and `mremap` on Linux).
//! Elsewhere it falls back to the platform's system allocator, which keeps
//! the crate portable at the cost of the trimming and purging optimisations.

/// Whether fresh mappings may be partially unmapped (trimmed).
#[cfg(unix)]
pub const CAN_TRIM: bool = true;
#[cfg(not(unix))]
pub const CAN_TRIM: bool = false;

#[cfg(unix)]
mod imp {
    use core::ptr;

    #[inline]
    pub unsafe fn map(size: usize) -> *mut u8 {
        let p = libc::mmap(
            ptr::null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        if p == libc::MAP_FAILED {
            ptr::null_mut()
        } else {
            p as *mut u8
        }
    }

    #[inline]
    pub unsafe fn unmap(p: *mut u8, size: usize, _align: usize) {
        if size != 0 {
            libc::munmap(p as *mut libc::c_void, size);
        }
    }

    /// Maps `size` zeroed bytes aligned to `align` (a power of two, at least a page).
    pub unsafe fn map_aligned(size: usize, align: usize) -> *mut u8 {
        // Optimistically map exactly; most kernels hand out increasing or
        // decreasing addresses so this succeeds often for large alignments.
        let p = map(size);
        if p.is_null() {
            return p;
        }
        if (p as usize) & (align - 1) == 0 {
            return p;
        }
        unmap(p, size, align);
        let total = match size.checked_add(align) {
            Some(t) => t,
            None => return ptr::null_mut(),
        };
        let raw = map(total);
        if raw.is_null() {
            return raw;
        }
        let aligned = ((raw as usize + align - 1) & !(align - 1)) as *mut u8;
        let head = aligned as usize - raw as usize;
        let tail = total - head - size;
        unmap(raw, head, 0);
        unmap(aligned.add(size), tail, 0);
        aligned
    }

    /// Releases physical memory; the range stays mapped and reads back as zero
    /// on Linux (`MADV_DONTNEED` on private anonymous memory).
    #[inline]
    pub unsafe fn purge(p: *mut u8, size: usize) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            libc::madvise(p as *mut libc::c_void, size, libc::MADV_DONTNEED) == 0
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            // Other systems may keep the contents; report "not zeroed".
            libc::madvise(p as *mut libc::c_void, size, libc::MADV_DONTNEED);
            false
        }
    }

    /// Tries to extend a mapping in place.
    #[inline]
    pub unsafe fn grow_in_place(p: *mut u8, old: usize, new: usize) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            libc::mremap(p as *mut libc::c_void, old, new, 0) != libc::MAP_FAILED
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (p, old, new);
            false
        }
    }

    /// Moves the pages of `[old, old + len)` over `[dst, dst + len)` without
    /// copying. `dst` must be a mapping this allocator owns.
    #[inline]
    pub unsafe fn move_pages(old: *mut u8, len: usize, dst: *mut u8) -> bool {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            libc::mremap(
                old as *mut libc::c_void,
                len,
                len,
                libc::MREMAP_MAYMOVE | libc::MREMAP_FIXED,
                dst as *mut libc::c_void,
            ) == dst as *mut libc::c_void
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = (old, len, dst);
            false
        }
    }
}

#[cfg(not(unix))]
mod imp {
    use std::alloc::{GlobalAlloc, Layout, System};

    pub unsafe fn map_aligned(size: usize, align: usize) -> *mut u8 {
        match Layout::from_size_align(size, align) {
            Ok(l) => System.alloc_zeroed(l),
            Err(_) => core::ptr::null_mut(),
        }
    }

    pub unsafe fn unmap(p: *mut u8, size: usize, align: usize) {
        System.dealloc(p, Layout::from_size_align_unchecked(size, align));
    }

    pub unsafe fn purge(_p: *mut u8, _size: usize) -> bool {
        false
    }

    pub unsafe fn grow_in_place(_p: *mut u8, _old: usize, _new: usize) -> bool {
        false
    }

    pub unsafe fn move_pages(_old: *mut u8, _len: usize, _dst: *mut u8) -> bool {
        false
    }
}

pub use imp::*;
