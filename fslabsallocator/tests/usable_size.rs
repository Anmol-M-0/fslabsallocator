use fslabsallocator::Fslabs;

#[global_allocator]
static A: Fslabs = Fslabs;

#[test]
fn smoke() {
    let a = Box::new(3_u32);
    assert!(unsafe { fslabsallocator::usable_size(&*a) } >= 4);
}

#[test]
fn matches_good_size() {
    for size in (1..300_000).step_by(997).chain([1 << 20, 6 << 20]) {
        let v: Vec<u8> = Vec::with_capacity(size);
        let usable = unsafe { fslabsallocator::usable_size(v.as_ptr()) };
        assert!(usable >= size);
        assert_eq!(
            usable,
            fslabsallocator_ctl::good_size(size, 1),
            "size {}",
            size
        );
    }
}
