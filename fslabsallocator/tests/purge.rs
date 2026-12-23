//! Runs alone in its own process so other tests cannot hold memory meanwhile.

use fslabsallocator::Fslabs;

#[global_allocator]
static A: Fslabs = Fslabs;

#[test]
fn memory_is_returned() {
    fslabsallocator::flush_thread_cache();
    let before = fslabsallocator_ctl::stats::allocated::read();
    {
        let big: Vec<Vec<u8>> = (0..64).map(|i| vec![i as u8; 1 << 20]).collect();
        assert!(fslabsallocator_ctl::stats::allocated::read() >= before + (64 << 20));
        drop(big);
    }
    fslabsallocator_ctl::purge();
    let s = fslabsallocator_ctl::snapshot();
    assert!(s.mapped < (64 << 20), "{:?}", s);
}
