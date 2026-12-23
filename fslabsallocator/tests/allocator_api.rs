#![feature(allocator_api)]
#![allow(stable_features)]

use fslabsallocator::Fslabs;
use std::alloc::{Allocator, Layout};

#[test]
fn vec_in() {
    let mut v: Vec<u64, Fslabs> = Vec::new_in(Fslabs);
    for i in 0..100_000 {
        v.push(i);
    }
    assert_eq!(v.iter().sum::<u64>(), 99_999 * 100_000 / 2);
    v.truncate(3);
    v.shrink_to_fit();
    assert_eq!(&v[..], &[0, 1, 2]);
}

#[test]
fn zero_sized() {
    let l = Layout::from_size_align(0, 64).unwrap();
    let b = Fslabs.allocate(l).unwrap();
    assert_eq!(b.len(), 0);
    assert_eq!(b.cast::<u8>().as_ptr() as usize % 64, 0);
    unsafe { Fslabs.deallocate(b.cast(), l) };
}

#[test]
fn grow_zeroed_and_shrink() {
    for &(from, to) in &[
        (8usize, 24usize),
        (100, 5000),
        (70_000, 200_000),
        (300_000, 3 << 20),
        (5 << 20, 9 << 20),
    ] {
        unsafe {
            let old = Layout::from_size_align(from, 8).unwrap();
            let new = Layout::from_size_align(to, 8).unwrap();
            let p = Fslabs.allocate(old).unwrap().cast::<u8>();
            std::ptr::write_bytes(p.as_ptr(), 0xEE, from);
            let g = Fslabs.grow_zeroed(p, old, new).unwrap();
            assert_eq!(g.len(), to);
            let s = std::slice::from_raw_parts(g.cast::<u8>().as_ptr(), to);
            assert!(s[..from].iter().all(|&b| b == 0xEE));
            assert!(s[from..].iter().all(|&b| b == 0), "{} -> {}", from, to);
            let sh = Fslabs.shrink(g.cast(), new, old).unwrap();
            assert!(std::slice::from_raw_parts(sh.cast::<u8>().as_ptr(), from)
                .iter()
                .all(|&b| b == 0xEE));
            Fslabs.deallocate(sh.cast(), old);
        }
    }
}

#[test]
fn realign() {
    unsafe {
        let old = Layout::from_size_align(100, 8).unwrap();
        let new = Layout::from_size_align(200, 4096).unwrap();
        let p = Fslabs.allocate(old).unwrap().cast::<u8>();
        *p.as_ptr() = 7;
        let g = Fslabs.grow(p, old, new).unwrap().cast::<u8>();
        assert_eq!(g.as_ptr() as usize % 4096, 0);
        assert_eq!(*g.as_ptr(), 7);
        Fslabs.deallocate(g, new);
    }
}

#[test]
fn allocate_zeroed_across_categories() {
    let small_max = fslabsallocator::core_engine::SMALL_MAX;
    for &(size, align) in &[
        (0usize, 128usize),
        (24, 16),
        (small_max, 64),
        (small_max + 4096, 4096),
        (5 << 20, 4096),
    ] {
        let l = Layout::from_size_align(size, align).unwrap();
        let dirty = Fslabs.allocate(l).unwrap();
        if size > 0 {
            unsafe { std::ptr::write_bytes(dirty.cast::<u8>().as_ptr(), 0x7F, size) };
        }
        unsafe { Fslabs.deallocate(dirty.cast(), l) };

        let zeroed = Fslabs.allocate_zeroed(l).unwrap();
        assert_eq!(zeroed.len(), size);
        assert_eq!(zeroed.cast::<u8>().as_ptr() as usize % align, 0);
        if size > 0 {
            let bytes = unsafe { std::slice::from_raw_parts(zeroed.cast::<u8>().as_ptr(), size) };
            assert!(bytes.iter().all(|&b| b == 0));
        }
        unsafe { Fslabs.deallocate(zeroed.cast(), l) };
    }
}

#[test]
fn grow_from_zero_and_shrink_to_zero() {
    let zero_small = Layout::from_size_align(0, 16).unwrap();
    let target = Layout::from_size_align(80, 32).unwrap();
    let huge_align_zero = Layout::from_size_align(0, 1usize << 20).unwrap();

    unsafe {
        let z = Fslabs.allocate(zero_small).unwrap();
        let grown = Fslabs.grow(z.cast(), zero_small, target).unwrap();
        assert_eq!(grown.len(), target.size());
        assert_eq!(grown.cast::<u8>().as_ptr() as usize % target.align(), 0);
        Fslabs.deallocate(grown.cast(), target);

        let z2 = Fslabs.allocate(zero_small).unwrap();
        let grown_z = Fslabs.grow_zeroed(z2.cast(), zero_small, target).unwrap();
        let slice = std::slice::from_raw_parts(grown_z.cast::<u8>().as_ptr(), target.size());
        assert!(slice.iter().all(|&b| b == 0));

        let shrunk_z = Fslabs
            .shrink(grown_z.cast(), target, huge_align_zero)
            .unwrap();
        assert_eq!(shrunk_z.len(), 0);
        assert_eq!(
            shrunk_z.cast::<u8>().as_ptr() as usize % huge_align_zero.align(),
            0
        );
        Fslabs.deallocate(shrunk_z.cast(), huge_align_zero);
    }
}

#[test]
fn failed_grow_returns_err_and_keeps_original() {
    let old = Layout::from_size_align(48, 8).unwrap();
    let impossible = Layout::from_size_align(isize::MAX as usize, 1).unwrap();
    let block = Fslabs.allocate(old).unwrap().cast::<u8>();

    unsafe {
        std::ptr::write_bytes(block.as_ptr(), 0x51, old.size());
        assert!(Fslabs.grow(block, old, impossible).is_err());
        assert!(Fslabs.grow_zeroed(block, old, impossible).is_err());
        let intact = std::slice::from_raw_parts(block.as_ptr(), old.size());
        assert!(intact.iter().all(|&b| b == 0x51));
        Fslabs.deallocate(block, old);
    }
}

#[test]
fn shrink_changes_alignment_and_preserves_prefix() {
    let old = Layout::from_size_align(4096, 8).unwrap();
    let stronger = Layout::from_size_align(128, 256).unwrap();
    let relaxed = Layout::from_size_align(64, 4).unwrap();

    unsafe {
        let p = Fslabs.allocate(old).unwrap().cast::<u8>();
        for i in 0..old.size() {
            *p.as_ptr().add(i) = (i % 251) as u8;
        }
        let s1 = Fslabs.shrink(p, old, stronger).unwrap();
        assert_eq!(s1.cast::<u8>().as_ptr() as usize % stronger.align(), 0);
        for i in 0..stronger.size() {
            assert_eq!(*s1.cast::<u8>().as_ptr().add(i), (i % 251) as u8);
        }
        let s2 = Fslabs.shrink(s1.cast(), stronger, relaxed).unwrap();
        assert_eq!(s2.cast::<u8>().as_ptr() as usize % relaxed.align(), 0);
        for i in 0..relaxed.size() {
            assert_eq!(*s2.cast::<u8>().as_ptr().add(i), (i % 251) as u8);
        }
        Fslabs.deallocate(s2.cast(), relaxed);
    }
}

#[test]
fn repeated_cross_boundary_resizes_zero_tail() {
    let small_max = fslabsallocator::core_engine::SMALL_MAX;
    let lo = Layout::from_size_align(small_max, 8).unwrap();
    let hi = Layout::from_size_align(small_max + 4096, 8).unwrap();

    unsafe {
        for _ in 0..64 {
            let p = Fslabs.allocate(lo).unwrap().cast::<u8>();
            std::ptr::write_bytes(p.as_ptr(), 0x99, lo.size());
            let grown = Fslabs.grow_zeroed(p, lo, hi).unwrap();
            let bytes = std::slice::from_raw_parts(grown.cast::<u8>().as_ptr(), hi.size());
            assert!(bytes[..lo.size()].iter().all(|&b| b == 0x99));
            assert!(bytes[lo.size()..].iter().all(|&b| b == 0));
            let shrunk = Fslabs.shrink(grown.cast(), hi, lo).unwrap();
            assert!(
                std::slice::from_raw_parts(shrunk.cast::<u8>().as_ptr(), lo.size())
                    .iter()
                    .all(|&b| b == 0x99)
            );
            Fslabs.deallocate(shrunk.cast(), lo);
        }
    }
}

#[test]
fn layout_matrix_roundtrip() {
    let sizes = [1usize, 3, 7, 8, 16, 24, 48, 96, 129, 4095, 4096, 65_537];
    let aligns = [1usize, 2, 4, 8, 16, 32, 64];

    unsafe {
        for &size in &sizes {
            for &align in &aligns {
                let l = Layout::from_size_align(size, align).unwrap();
                let block = Fslabs.allocate(l).unwrap();
                let raw = block.cast::<u8>();
                assert_eq!(block.len(), size);
                assert_eq!(raw.as_ptr() as usize % align, 0);
                std::ptr::write_bytes(raw.as_ptr(), 0xE2, size);
                Fslabs.deallocate(raw, l);
            }
        }
    }
}

#[test]
fn concurrent_slots_keep_alignment_and_zeroing() {
    let l = Layout::from_size_align(24, 16).unwrap();
    let pairs: Vec<_> = (0..16)
        .map(|_| {
            (
                Fslabs.allocate(l).unwrap(),
                Fslabs.allocate_zeroed(l).unwrap(),
            )
        })
        .collect();

    unsafe {
        for (plain, zeroed) in pairs {
            assert_eq!(plain.cast::<u8>().as_ptr() as usize % l.align(), 0);
            assert_eq!(zeroed.cast::<u8>().as_ptr() as usize % l.align(), 0);
            let bytes = std::slice::from_raw_parts(zeroed.cast::<u8>().as_ptr(), l.size());
            assert!(bytes.iter().all(|&b| b == 0));
            Fslabs.deallocate(plain.cast(), l);
            Fslabs.deallocate(zeroed.cast(), l);
        }
    }
}

#[test]
fn in_place_shrink_then_grow_zeroed_clears_tail() {
    let full = Layout::from_size_align(16, 1).unwrap();
    let smaller = Layout::from_size_align(9, 1).unwrap();

    unsafe {
        let block = Fslabs.allocate(full).unwrap().cast::<u8>();
        let addr = block.as_ptr() as usize;
        std::ptr::write_bytes(block.as_ptr(), 0xB7, full.size());

        let shrunk = Fslabs.shrink(block, full, smaller).unwrap();
        assert_eq!(shrunk.cast::<u8>().as_ptr() as usize, addr);

        // Growing back within the same size class must zero the exposed tail.
        let regrown = Fslabs.grow_zeroed(shrunk.cast(), smaller, full).unwrap();
        assert_eq!(regrown.cast::<u8>().as_ptr() as usize, addr);
        let bytes = std::slice::from_raw_parts(regrown.cast::<u8>().as_ptr(), full.size());
        assert_eq!(&bytes[..smaller.size()], &[0xB7; 9]);
        assert_eq!(&bytes[smaller.size()..], &[0; 7]);
        Fslabs.deallocate(regrown.cast(), full);
    }
}

#[test]
fn grow_zeroed_same_class_after_stronger_alignment_shrink() {
    let start = Layout::from_size_align(15, 1).unwrap();
    let mid = Layout::from_size_align(9, 16).unwrap();
    let end = Layout::from_size_align(16, 16).unwrap();

    unsafe {
        let block = Fslabs.allocate(start).unwrap().cast::<u8>();
        std::ptr::write_bytes(block.as_ptr(), 0x41, start.size());

        let s = Fslabs.shrink(block, start, mid).unwrap();
        assert_eq!(s.cast::<u8>().as_ptr() as usize % mid.align(), 0);
        let g = Fslabs.grow_zeroed(s.cast(), mid, end).unwrap();
        assert_eq!(g.cast::<u8>().as_ptr() as usize % end.align(), 0);

        let bytes = std::slice::from_raw_parts(g.cast::<u8>().as_ptr(), end.size());
        assert_eq!(&bytes[..mid.size()], &[0x41; 9]);
        assert_eq!(&bytes[mid.size()..], &[0; 7]);
        Fslabs.deallocate(g.cast(), end);
    }
}

#[test]
fn large_shrink_releases_usable_capacity() {
    let big = Layout::from_size_align(1 << 20, 1).unwrap();
    let small = Layout::from_size_align(65_537, 1).unwrap();

    unsafe {
        let block = Fslabs.allocate(big).unwrap().cast::<u8>();
        let before = fslabsallocator::usable_size(block.as_ptr());
        assert!(before >= big.size());
        std::ptr::write_bytes(block.as_ptr(), 0x6C, big.size());

        let shrunk = Fslabs.shrink(block, big, small).unwrap();
        let after = fslabsallocator::usable_size(shrunk.cast::<u8>().as_ptr());
        assert!(
            after < before,
            "expected usable size to shrink: {} vs {}",
            after,
            before
        );
        assert_eq!(*shrunk.cast::<u8>().as_ptr(), 0x6C);
        Fslabs.deallocate(shrunk.cast(), small);
    }
}

#[test]
fn alternating_grow_shrink_keeps_metadata_consistent() {
    let small_max = fslabsallocator::core_engine::SMALL_MAX;
    let first_large = fslabsallocator::core_engine::good_size(small_max + 1, 1);

    let pairs = [
        (80usize, 160usize, 512usize),
        (small_max, first_large, 128),
        (first_large, first_large * 2, 64),
    ];

    unsafe {
        for &(lo_size, hi_size, cycles) in &pairs {
            let lo = Layout::from_size_align(lo_size, 8).unwrap();
            let hi = Layout::from_size_align(hi_size, 8).unwrap();
            let mut block = Fslabs.allocate(lo).unwrap();
            std::ptr::write_bytes(block.cast::<u8>().as_ptr(), 0x2D, lo_size);

            for step in 0..cycles {
                let (next_l, cur_l, want_size) = if step % 2 == 0 {
                    (hi, lo, hi_size)
                } else {
                    (lo, hi, lo_size)
                };
                block = if step % 2 == 0 {
                    Fslabs.grow(block.cast(), cur_l, next_l).unwrap()
                } else {
                    Fslabs.shrink(block.cast(), cur_l, next_l).unwrap()
                };
                let ptr = block.cast::<u8>().as_ptr();
                assert_eq!(
                    fslabsallocator::core_engine::compat::sallocx(ptr.cast(), 0),
                    fslabsallocator::core_engine::compat::nallocx(want_size, 0),
                );
                let prefix = std::slice::from_raw_parts(ptr, lo_size);
                assert!(prefix.iter().all(|&b| b == 0x2D));
            }
            Fslabs.deallocate(block.cast(), lo);
        }
    }
}

#[test]
fn repeated_cross_class_shrink_frees_with_new_layout() {
    unsafe {
        for &(wide_sz, narrow_sz, iters) in
            &[(2000usize, 1000usize, 1000usize), (1 << 20, 65_537, 128)]
        {
            let wide = Layout::from_size_align(wide_sz, 1).unwrap();
            let narrow = Layout::from_size_align(narrow_sz, 1).unwrap();
            for _ in 0..iters {
                let block = Fslabs.allocate(wide).unwrap().cast::<u8>();
                *block.as_ptr() = 0x73;
                let shrunk = Fslabs.shrink(block, wide, narrow).unwrap();
                assert_eq!(shrunk.len(), narrow_sz);
                assert_eq!(*shrunk.cast::<u8>().as_ptr(), 0x73);
                Fslabs.deallocate(shrunk.cast(), narrow);
            }
        }
    }
}

#[test]
fn layout_matrix_roundtrip() {
    let sizes = [1usize, 3, 7, 8, 16, 24, 48, 96, 129, 4095, 4096, 65_537];
    let aligns = [1usize, 2, 4, 8, 16, 32, 64];

    unsafe {
        for &size in &sizes {
            for &align in &aligns {
                let l = Layout::from_size_align(size, align).unwrap();
                let block = Fslabs.allocate(l).unwrap();
                let raw = block.cast::<u8>();
                assert_eq!(block.len(), size);
                assert_eq!(raw.as_ptr() as usize % align, 0);
                std::ptr::write_bytes(raw.as_ptr(), 0xE2, size);
                Fslabs.deallocate(raw, l);
            }
        }
    }
}

#[test]
fn concurrent_slots_keep_alignment_and_zeroing() {
    let l = Layout::from_size_align(24, 16).unwrap();
    let pairs: Vec<_> = (0..16)
        .map(|_| {
            (
                Fslabs.allocate(l).unwrap(),
                Fslabs.allocate_zeroed(l).unwrap(),
            )
        })
        .collect();

    unsafe {
        for (plain, zeroed) in pairs {
            assert_eq!(plain.cast::<u8>().as_ptr() as usize % l.align(), 0);
            assert_eq!(zeroed.cast::<u8>().as_ptr() as usize % l.align(), 0);
            let bytes = std::slice::from_raw_parts(zeroed.cast::<u8>().as_ptr(), l.size());
            assert!(bytes.iter().all(|&b| b == 0));
            Fslabs.deallocate(plain.cast(), l);
            Fslabs.deallocate(zeroed.cast(), l);
        }
    }
}

#[test]
fn in_place_shrink_then_grow_zeroed_clears_tail() {
    let full = Layout::from_size_align(16, 1).unwrap();
    let smaller = Layout::from_size_align(9, 1).unwrap();

    unsafe {
        let block = Fslabs.allocate(full).unwrap().cast::<u8>();
        let addr = block.as_ptr() as usize;
        std::ptr::write_bytes(block.as_ptr(), 0xB7, full.size());

        let shrunk = Fslabs.shrink(block, full, smaller).unwrap();
        assert_eq!(shrunk.cast::<u8>().as_ptr() as usize, addr);

        // Growing back within the same size class must zero the exposed tail.
        let regrown = Fslabs.grow_zeroed(shrunk.cast(), smaller, full).unwrap();
        assert_eq!(regrown.cast::<u8>().as_ptr() as usize, addr);
        let bytes = std::slice::from_raw_parts(regrown.cast::<u8>().as_ptr(), full.size());
        assert_eq!(&bytes[..smaller.size()], &[0xB7; 9]);
        assert_eq!(&bytes[smaller.size()..], &[0; 7]);
        Fslabs.deallocate(regrown.cast(), full);
    }
}

#[test]
fn grow_zeroed_same_class_after_stronger_alignment_shrink() {
    let start = Layout::from_size_align(15, 1).unwrap();
    let mid = Layout::from_size_align(9, 16).unwrap();
    let end = Layout::from_size_align(16, 16).unwrap();

    unsafe {
        let block = Fslabs.allocate(start).unwrap().cast::<u8>();
        std::ptr::write_bytes(block.as_ptr(), 0x41, start.size());

        let s = Fslabs.shrink(block, start, mid).unwrap();
        assert_eq!(s.cast::<u8>().as_ptr() as usize % mid.align(), 0);
        let g = Fslabs.grow_zeroed(s.cast(), mid, end).unwrap();
        assert_eq!(g.cast::<u8>().as_ptr() as usize % end.align(), 0);

        let bytes = std::slice::from_raw_parts(g.cast::<u8>().as_ptr(), end.size());
        assert_eq!(&bytes[..mid.size()], &[0x41; 9]);
        assert_eq!(&bytes[mid.size()..], &[0; 7]);
        Fslabs.deallocate(g.cast(), end);
    }
}

#[test]
fn large_shrink_releases_usable_capacity() {
    let big = Layout::from_size_align(1 << 20, 1).unwrap();
    let small = Layout::from_size_align(65_537, 1).unwrap();

    unsafe {
        let block = Fslabs.allocate(big).unwrap().cast::<u8>();
        let before = fslabsallocator::usable_size(block.as_ptr());
        assert!(before >= big.size());
        std::ptr::write_bytes(block.as_ptr(), 0x6C, big.size());

        let shrunk = Fslabs.shrink(block, big, small).unwrap();
        let after = fslabsallocator::usable_size(shrunk.cast::<u8>().as_ptr());
        assert!(
            after < before,
            "expected usable size to shrink: {} vs {}",
            after,
            before
        );
        assert_eq!(*shrunk.cast::<u8>().as_ptr(), 0x6C);
        Fslabs.deallocate(shrunk.cast(), small);
    }
}

#[test]
fn alternating_grow_shrink_keeps_metadata_consistent() {
    let small_max = fslabsallocator::core_engine::SMALL_MAX;
    let first_large = fslabsallocator::core_engine::good_size(small_max + 1, 1);

    let pairs = [
        (80usize, 160usize, 512usize),
        (small_max, first_large, 128),
        (first_large, first_large * 2, 64),
    ];

    unsafe {
        for &(lo_size, hi_size, cycles) in &pairs {
            let lo = Layout::from_size_align(lo_size, 8).unwrap();
            let hi = Layout::from_size_align(hi_size, 8).unwrap();
            let mut block = Fslabs.allocate(lo).unwrap();
            std::ptr::write_bytes(block.cast::<u8>().as_ptr(), 0x2D, lo_size);

            for step in 0..cycles {
                let (next_l, cur_l, want_size) = if step % 2 == 0 {
                    (hi, lo, hi_size)
                } else {
                    (lo, hi, lo_size)
                };
                block = if step % 2 == 0 {
                    Fslabs.grow(block.cast(), cur_l, next_l).unwrap()
                } else {
                    Fslabs.shrink(block.cast(), cur_l, next_l).unwrap()
                };
                let ptr = block.cast::<u8>().as_ptr();
                assert_eq!(
                    fslabsallocator::core_engine::compat::sallocx(ptr.cast(), 0),
                    fslabsallocator::core_engine::compat::nallocx(want_size, 0),
                );
                let prefix = std::slice::from_raw_parts(ptr, lo_size);
                assert!(prefix.iter().all(|&b| b == 0x2D));
            }
            Fslabs.deallocate(block.cast(), lo);
        }
    }
}

#[test]
fn repeated_cross_class_shrink_frees_with_new_layout() {
    unsafe {
        for &(wide_sz, narrow_sz, iters) in &[(2000usize, 1000usize, 1000usize), (1 << 20, 65_537, 128)]
        {
            let wide = Layout::from_size_align(wide_sz, 1).unwrap();
            let narrow = Layout::from_size_align(narrow_sz, 1).unwrap();
            for _ in 0..iters {
                let block = Fslabs.allocate(wide).unwrap().cast::<u8>();
                *block.as_ptr() = 0x73;
                let shrunk = Fslabs.shrink(block, wide, narrow).unwrap();
                assert_eq!(shrunk.len(), narrow_sz);
                assert_eq!(*shrunk.cast::<u8>().as_ptr(), 0x73);
                Fslabs.deallocate(shrunk.cast(), narrow);
            }
        }
    }
}
