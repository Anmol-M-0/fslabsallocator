// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Size classes.
//!
//! Small requests are rounded up to one of [`NUM_CLASSES`] size classes laid
//! out like jemalloc's: `8, 16, 32, 48, ..., 128`, then four classes per
//! doubling (`160, 192, 224, 256, 320, ...`) up to [`SMALL_MAX`]. The internal
//! fragmentation of any small request is therefore at most 25%.
//!
//! Each class is served from *spans*: runs of one or more 64 KiB units carved
//! from a segment and split into equally sized objects.

use crate::{UNIT, UNIT_SHIFT};

/// Number of small size classes.
pub const NUM_CLASSES: usize = 53;
/// Largest small size class (256 KiB). Bigger requests are "large" or "huge".
pub const SMALL_MAX: usize = 256 << 10;
/// Alignment guaranteed for any request of at least 16 bytes.
pub const MIN_ALIGN: usize = 16;

const fn build_sizes() -> [usize; NUM_CLASSES] {
    let mut s = [0usize; NUM_CLASSES];
    s[0] = 8;
    let mut i = 1;
    while i <= 8 {
        s[i] = 16 * i; // 16 ..= 128
        i += 1;
    }
    let mut lg = 7;
    while i < NUM_CLASSES {
        let base = 1usize << lg;
        let delta = base >> 2;
        let mut k = 1;
        while k <= 4 {
            s[i] = base + k * delta;
            i += 1;
            k += 1;
        }
        lg += 1;
    }
    s
}

/// Object size of every class.
pub static CLASS_SIZE: [usize; NUM_CLASSES] = build_sizes();

const SIZES: [usize; NUM_CLASSES] = build_sizes();

/// Number of 64 KiB units in one span of the class: the smallest count that
/// holds at least 8 objects with at most 1/8 tail waste (capped at 16 units).
const fn build_units() -> [u8; NUM_CLASSES] {
    let mut u = [0u8; NUM_CLASSES];
    let mut c = 0;
    while c < NUM_CLASSES {
        let size = SIZES[c];
        let mut n = 1;
        while n < 16 {
            let bytes = n * UNIT;
            let cap = bytes / size;
            let waste = bytes - cap * size;
            if cap >= 8 && waste * 8 <= bytes {
                break;
            }
            n += 1;
        }
        u[c] = n as u8;
        c += 1;
    }
    u
}

/// Units per span, per class.
pub static CLASS_UNITS: [u8; NUM_CLASSES] = build_units();

const UNITS: [u8; NUM_CLASSES] = build_units();

const fn build_caps() -> [u32; NUM_CLASSES] {
    let mut out = [0u32; NUM_CLASSES];
    let mut c = 0;
    while c < NUM_CLASSES {
        out[c] = ((UNITS[c] as usize * UNIT) / SIZES[c]) as u32;
        c += 1;
    }
    out
}

/// Objects per span, per class.
pub static CLASS_CAP: [u32; NUM_CLASSES] = build_caps();

/// Thread-cache capacity per class: about 128 KiB per class, 4..=256 objects.
const fn build_tcache_max() -> [u32; NUM_CLASSES] {
    let mut out = [0u32; NUM_CLASSES];
    let mut c = 0;
    while c < NUM_CLASSES {
        let mut n = (128 << 10) / SIZES[c];
        if n > 256 {
            n = 256;
        }
        if n < 4 {
            n = 4;
        }
        out[c] = n as u32;
        c += 1;
    }
    out
}

/// Thread-cache capacity per class.
pub static TCACHE_MAX: [u32; NUM_CLASSES] = build_tcache_max();

const TC_MAX: [u32; NUM_CLASSES] = build_tcache_max();

const fn tcache_slots() -> usize {
    let mut total = 0;
    let mut c = 0;
    while c < NUM_CLASSES {
        total += TC_MAX[c] as usize;
        c += 1;
    }
    total
}

/// Pointer slots in one thread cache, all classes together.
pub const TCACHE_SLOTS: usize = tcache_slots();

/// Class index for sizes `1..=1024`, indexed by `(size + 7) >> 3`.
const fn build_lut() -> [u8; 129] {
    let mut lut = [0u8; 129];
    let mut i = 1;
    let mut c = 0;
    while i <= 128 {
        let size = i << 3;
        while SIZES[c] < size {
            c += 1;
        }
        lut[i] = c as u8;
        i += 1;
    }
    lut
}

// A `const` (not a `static`) so the table is emitted next to the inlined
// lookup code and read with a direct PC-relative load instead of via the GOT.
const LUT: [u8; 129] = build_lut();

/// The class of a request of `size` bytes, `1 <= size <= SMALL_MAX`.
#[inline(always)]
pub fn class_of(size: usize) -> usize {
    debug_assert!(size != 0 && size <= SMALL_MAX);
    if size <= 1024 {
        LUT[(size + 7) >> 3] as usize
    } else {
        let x = size - 1;
        let lg = (usize::BITS - 1 - x.leading_zeros()) as usize; // floor(log2(x)) >= 10
        9 + (lg - 7) * 4 + ((x >> (lg - 2)) - 4)
    }
}

/// The class serving `size` bytes at alignment `align`, if one exists.
///
/// Objects of a class lie at multiples of its size from a 64 KiB aligned span
/// start, so a class can serve `align` when its size is a multiple of it.
#[inline(always)]
pub fn class_of_aligned(size: usize, align: usize) -> Option<usize> {
    if align <= MIN_ALIGN && size <= SMALL_MAX {
        // Every class of 16 bytes and more is a multiple of 16; class 0 (8 bytes)
        // is used only when 8-byte alignment suffices.
        let c = class_of(if size < align { align } else { size });
        return Some(c);
    }
    class_of_aligned_slow(size, align)
}

#[cold]
fn class_of_aligned_slow(size: usize, align: usize) -> Option<usize> {
    if align > UNIT {
        return None;
    }
    let size = if size < align { align } else { size };
    if size > SMALL_MAX {
        return None;
    }
    let mut c = class_of(size);
    while c < NUM_CLASSES {
        if CLASS_SIZE[c] & (align - 1) == 0 {
            return Some(c);
        }
        c += 1;
    }
    None
}

/// Units needed for `size` bytes.
#[inline]
pub fn units_for(size: usize) -> usize {
    (size + UNIT - 1) >> UNIT_SHIFT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_shape() {
        assert_eq!(CLASS_SIZE[0], 8);
        assert_eq!(CLASS_SIZE[8], 128);
        assert_eq!(CLASS_SIZE[9], 160);
        assert_eq!(CLASS_SIZE[NUM_CLASSES - 1], SMALL_MAX);
        for c in 1..NUM_CLASSES {
            assert!(CLASS_SIZE[c] > CLASS_SIZE[c - 1]);
            assert!(CLASS_CAP[c] >= 4, "class {} cap {}", c, CLASS_CAP[c]);
        }
    }

    #[test]
    fn class_of_is_tight() {
        for size in 1..=SMALL_MAX {
            let c = class_of(size);
            assert!(CLASS_SIZE[c] >= size, "size {}", size);
            if c > 0 {
                assert!(CLASS_SIZE[c - 1] < size, "size {}", size);
            }
        }
    }

    #[test]
    fn aligned_classes() {
        for lg in 0..=16 {
            let align = 1usize << lg;
            for size in [1, 7, 8, 9, 100, 4096, 5000, 70000] {
                if let Some(c) = class_of_aligned(size, align) {
                    assert!(CLASS_SIZE[c] >= size);
                    assert_eq!(CLASS_SIZE[c] % align.min(UNIT), 0, "{} {}", size, align);
                }
            }
        }
    }
}
