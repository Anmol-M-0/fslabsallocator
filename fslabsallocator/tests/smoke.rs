use fslabsallocator::Fslabs;
use std::alloc::{GlobalAlloc, Layout};

#[global_allocator]
static A: Fslabs = Fslabs;

#[test]
fn smoke() {
    let a: Vec<i32> = (0..3).collect();
    assert_eq!(a, [0, 1, 2]);
}

#[test]
fn global_alloc_roundtrip() {
    let layout = Layout::from_size_align(100, 8).unwrap();
    unsafe {
        let ptr = Fslabs.alloc(layout);
        assert!(!ptr.is_null());
        Fslabs.dealloc(ptr, layout);
    }
}

/// https://github.com/rust-lang/rust/issues/45955
#[test]
fn overaligned() {
    let align = 16;
    let initial = Layout::from_size_align(8, align).unwrap();
    let resized = Layout::from_size_align(24, align).unwrap();
    unsafe {
        let pointers: Vec<_> = (0..100)
            .map(|_| {
                let ptr = Fslabs.alloc(initial);
                assert!(!ptr.is_null());
                ptr
            })
            .collect();
        let resized: Vec<_> = pointers
            .iter()
            .map(|&ptr| {
                assert_eq!(ptr as usize % align, 0);
                let ptr = Fslabs.realloc(ptr, initial, resized.size());
                assert!(!ptr.is_null());
                ptr
            })
            .collect();
        for &ptr in &resized {
            assert_eq!(ptr as usize % align, 0);
            Fslabs.dealloc(ptr, Layout::from_size_align(24, align).unwrap());
        }
    }
}

#[test]
fn alignment_sweep() {
    for lg_align in 0..=24 {
        let align = 1usize << lg_align;
        for &size in &[
            1usize,
            8,
            15,
            16,
            100,
            4096,
            70_000,
            300_000,
            3 << 20,
            9 << 20,
        ] {
            let layout = Layout::from_size_align(size, align).unwrap();
            unsafe {
                let p = Fslabs.alloc_zeroed(layout);
                assert!(!p.is_null(), "size {} align {}", size, align);
                assert_eq!(p as usize % align, 0, "size {} align {}", size, align);
                assert!(fslabsallocator::usable_size(p) >= size);
                let s = std::slice::from_raw_parts_mut(p, size);
                assert!(s.iter().all(|&b| b == 0), "size {} align {}", size, align);
                s.fill(0xAB);
                Fslabs.dealloc(p, layout);
            }
        }
    }
}

#[test]
fn zeroed_after_reuse() {
    // Dirty a range of sizes, free them, then check alloc_zeroed really zeroes.
    for &size in &[24usize, 1000, 50_000, 200_000, 1 << 20, 5 << 20] {
        let layout = Layout::from_size_align(size, 8).unwrap();
        unsafe {
            for _ in 0..3 {
                let p = Fslabs.alloc(layout);
                std::ptr::write_bytes(p, 0xFF, size);
                Fslabs.dealloc(p, layout);
                let z = Fslabs.alloc_zeroed(layout);
                assert!(std::slice::from_raw_parts(z, size).iter().all(|&b| b == 0));
                Fslabs.dealloc(z, layout);
            }
        }
    }
}

#[test]
fn realloc_across_categories_preserves_bytes() {
    let sizes = [
        1usize,
        7,
        8,
        17,
        128,
        129,
        1000,
        4096,
        65_536,
        65_537,
        262_144,
        262_145,
        1 << 20,
        (3 << 20) + 5,
        5 << 20,
        17 << 20,
        100,
        3,
    ];
    for &align in &[1usize, 16, 64, 4096, 1 << 17] {
        unsafe {
            let mut layout = Layout::from_size_align(sizes[0], align).unwrap();
            let mut p = Fslabs.alloc(layout);
            *p = 0x5A;
            for &new in &sizes[1..] {
                let q = Fslabs.realloc(p, layout, new);
                assert!(!q.is_null());
                assert_eq!(q as usize % align, 0);
                let keep = layout.size().min(new);
                for i in 0..keep {
                    assert_eq!(
                        *q.add(i),
                        (i as u8) ^ 0x5A,
                        "align {} {} -> {} at {}",
                        align,
                        layout.size(),
                        new,
                        i
                    );
                }
                for i in 0..new {
                    *q.add(i) = (i as u8) ^ 0x5A;
                }
                p = q;
                layout = Layout::from_size_align(new, align).unwrap();
            }
            Fslabs.dealloc(p, layout);
        }
    }
}

#[test]
fn vec_growth() {
    let mut v = Vec::new();
    for i in 0..5_000_000u32 {
        v.push(i);
    }
    assert_eq!(v[4_999_999], 4_999_999);
    v.truncate(10);
    v.shrink_to_fit();
    assert_eq!(v, (0..10).collect::<Vec<_>>());
}
