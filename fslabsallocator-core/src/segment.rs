// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Segments, spans and huge mappings.
//!
//! Memory is obtained from the OS in 4 MiB *segments*, aligned to 4 MiB. A
//! segment is cut into 64 64 KiB *units*. Unit 0 holds the [`Segment`] header
//! (span descriptors and a unit→span map), so a user pointer never sits on a
//! segment boundary and its header is found with one mask: `ptr & !SEG_MASK`.
//!
//! * small objects live in *spans* (1..=16 units) owned by one size class;
//! * *large* blocks are runs of whole units inside a segment;
//! * *huge* blocks get their own mapping whose first unit holds a [`Huge`]
//!   header, found with the same mask. Huge blocks aligned to 4 MiB or more
//!   are the only pointers that land on a segment boundary; their header sits
//!   one segment below the pointer.

use core::cell::UnsafeCell;
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use crate::lock::RawLock;
use crate::os;
use crate::{SEG_MASK, SEG_SIZE, UNIT, UNITS_PER_SEG, UNIT_SHIFT};

pub const KIND_SEGMENT: u32 = 0x5345_474d;
pub const KIND_HUGE: u32 = 0x4855_4745;

/// `Span::class` of a large run.
pub const CLASS_LARGE: u16 = u16::MAX;

/// Every unit but the header is free.
pub const ALL_FREE: u64 = !1u64;

/// Fully free segments an arena keeps linked for immediate reuse. Further
/// empty segments go to the shared pool.
const KEEP_EMPTY_PER_ARENA: usize = 1;

/// Unused memory (pooled segments, cached huge blocks) is returned to the OS
/// once it has stayed unused this long, checked whenever the pool or cache is
/// touched. `purge()` returns it immediately.
pub const DECAY_MS: u64 = 1000;

/// Number of independent segment arenas. Threads are spread over the first
/// `min(MAX_ARENAS, 4 * CPUs)` of them so that large-block traffic from
/// different threads rarely contends on the same lock.
const MAX_ARENAS: usize = 16;

/// Freed huge mappings kept for reuse, by total size and count.
const HUGE_CACHE_BYTES: usize = 256 << 20;
const HUGE_CACHE_SLOTS: usize = 16;

/// An entry of a free list, stored inside the free object itself.
#[repr(C)]
pub struct Free {
    pub next: *mut Free,
}

/// Descriptor of a span (small objects of one class) or a large run.
#[repr(C)]
pub struct Span {
    /// Freed objects of this span (small spans only).
    pub free: *mut Free,
    /// Links in the class's partial-span list.
    pub next: *mut Span,
    pub prev: *mut Span,
    /// First byte of the span.
    pub start: *mut u8,
    /// Objects carved so far; objects past `bump` were never handed out.
    pub bump: u32,
    /// Objects currently outside the span (in thread caches or in use).
    pub used: u32,
    /// Objects the span holds.
    pub cap: u32,
    pub class: u16,
    pub nunits: u8,
    pub in_partial: bool,
}

#[repr(C)]
pub struct Segment {
    pub kind: u32,
    /// Bit `i` set: unit `i` is free.
    pub free_mask: u64,
    /// Bit `i` set: unit `i` may hold non-zero bytes.
    pub dirty_mask: u64,
    next: *mut Segment,
    prev: *mut Segment,
    /// Index of the arena owning the segment.
    arena: usize,
    /// When the segment entered the shared pool (milliseconds, `now_ms`).
    pooled_at: u64,
    /// The segment has no free unit and sits on its arena's `full` list,
    /// which allocation does not scan.
    in_full: bool,
    /// First unit of the span or run that owns each unit.
    pub owner: [u8; UNITS_PER_SEG],
    pub spans: [Span; UNITS_PER_SEG],
}

const _: () = assert!(core::mem::size_of::<Segment>() <= UNIT);
const _: () = assert!(UNITS_PER_SEG == 64);

#[repr(C)]
pub struct Huge {
    pub kind: u32,
    map_base: *mut u8,
    map_len: usize,
    map_align: usize,
    pub usable: usize,
}

struct State {
    /// Segments with at least one free unit (scanned by `alloc_run`).
    head: *mut Segment,
    /// Segments without free units.
    full: *mut Segment,
    empty: usize,
    segments: usize,
    active_units: usize,
    large_units: usize,
}

#[repr(align(128))]
struct Arena {
    lock: RawLock,
    state: UnsafeCell<State>,
}

unsafe impl Sync for Arena {}

#[allow(clippy::declare_interior_mutable_const)]
const ARENA_INIT: Arena = Arena {
    lock: RawLock::new(),
    state: UnsafeCell::new(State {
        head: ptr::null_mut(),
        full: ptr::null_mut(),
        empty: 0,
        segments: 0,
        active_units: 0,
        large_units: 0,
    }),
};

static ARENAS: [Arena; MAX_ARENAS] = [ARENA_INIT; MAX_ARENAS];

pub static MAPPED: AtomicUsize = AtomicUsize::new(0);
/// Segments owned by arenas (not pooled).
static ARENA_SEGMENTS: AtomicUsize = AtomicUsize::new(0);
pub static HUGE_ACTIVE: AtomicUsize = AtomicUsize::new(0);

static NEXT_ARENA: AtomicUsize = AtomicUsize::new(0);
static ARENA_COUNT: AtomicUsize = AtomicUsize::new(0);

std::thread_local! {
    static THREAD_ARENA: core::cell::Cell<usize> = const { core::cell::Cell::new(usize::MAX) };
}

#[cold]
fn arena_count() -> usize {
    let n = ARENA_COUNT.load(Relaxed);
    if n != 0 {
        return n;
    }
    // `available_parallelism` may allocate, so ask the OS directly.
    #[cfg(unix)]
    let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    #[cfg(not(unix))]
    let cpus: i64 = 4;
    let cpus = if cpus < 1 { 1 } else { cpus as usize };
    let n = (4 * cpus).min(MAX_ARENAS);
    ARENA_COUNT.store(n, Relaxed);
    n
}

/// The calling thread's arena, assigned round-robin on first use.
#[inline]
fn thread_arena() -> usize {
    THREAD_ARENA
        .try_with(|a| {
            let i = a.get();
            if i != usize::MAX {
                return i;
            }
            let i = NEXT_ARENA.fetch_add(1, Relaxed) % arena_count();
            a.set(i);
            i
        })
        .unwrap_or(0)
}

/// Monotonic milliseconds. Only used on slow paths.
fn now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

struct Pool {
    lock: RawLock,
    inner: UnsafeCell<PoolInner>,
}

/// Fully free segments shared by all arenas, newest first.
struct PoolInner {
    head: *mut Segment,
    tail: *mut Segment,
    count: usize,
}

unsafe impl Sync for Pool {}

static POOL: Pool = Pool {
    lock: RawLock::new(),
    inner: UnsafeCell::new(PoolInner {
        head: ptr::null_mut(),
        tail: ptr::null_mut(),
        count: 0,
    }),
};

/// Unlinks pool segments older than `DECAY_MS` (all of them with `all`) into
/// a list (through `next`) for the caller to unmap after unlocking.
unsafe fn pool_expire(p: &mut PoolInner, now: u64, all: bool) -> *mut Segment {
    let mut out: *mut Segment = ptr::null_mut();
    while !p.tail.is_null() && (all || (*p.tail).pooled_at + DECAY_MS <= now) {
        let seg = p.tail;
        p.tail = (*seg).prev;
        if p.tail.is_null() {
            p.head = ptr::null_mut();
        } else {
            (*p.tail).next = ptr::null_mut();
        }
        p.count -= 1;
        (*seg).next = out;
        out = seg;
    }
    out
}

unsafe fn unmap_list(mut list: *mut Segment) -> usize {
    let mut n = 0;
    while !list.is_null() {
        let seg = list;
        list = (*seg).next;
        unmap_segment(seg);
        n += SEG_SIZE;
    }
    n
}

unsafe fn pool_push(seg: *mut Segment) {
    let now = now_ms();
    POOL.lock.lock();
    let p = &mut *POOL.inner.get();
    (*seg).pooled_at = now;
    (*seg).prev = ptr::null_mut();
    (*seg).next = p.head;
    if p.head.is_null() {
        p.tail = seg;
    } else {
        (*p.head).prev = seg;
    }
    p.head = seg;
    p.count += 1;
    let mut expired = pool_expire(p, now, false);
    // Bound the pool by size too: 16 segments (64 MiB) plus a quarter of the
    // segments in use, so a large free burst is returned right away.
    let cap = 16 + ARENA_SEGMENTS.load(Relaxed) / 4;
    while p.count > cap {
        let old = p.tail;
        p.tail = (*old).prev;
        (*p.tail).next = ptr::null_mut();
        p.count -= 1;
        (*old).next = expired;
        expired = old;
    }
    POOL.lock.unlock();
    unmap_list(expired);
}

/// Takes the most recently pooled segment for `arena`, if any.
unsafe fn pool_pop(arena: usize) -> *mut Segment {
    let now = now_ms();
    POOL.lock.lock();
    let p = &mut *POOL.inner.get();
    let seg = p.head;
    if !seg.is_null() {
        p.head = (*seg).next;
        if p.head.is_null() {
            p.tail = ptr::null_mut();
        } else {
            (*p.head).prev = ptr::null_mut();
        }
        p.count -= 1;
    }
    let expired = pool_expire(p, now, false);
    POOL.lock.unlock();
    unmap_list(expired);
    if !seg.is_null() {
        (*seg).arena = arena;
    }
    seg
}

fn pool_clear() -> usize {
    unsafe {
        POOL.lock.lock();
        let expired = pool_expire(&mut *POOL.inner.get(), 0, true);
        POOL.lock.unlock();
        unmap_list(expired)
    }
}

fn pool_count() -> usize {
    POOL.lock.lock();
    let n = unsafe { (*POOL.inner.get()).count };
    unsafe { POOL.lock.unlock() };
    n
}

#[cfg(unix)]
pub(crate) fn lock_all() {
    for a in ARENAS.iter() {
        a.lock.lock();
    }
    POOL.lock.lock();
    HUGE_CACHE.lock.lock();
}

#[cfg(unix)]
pub(crate) unsafe fn unlock_all() {
    HUGE_CACHE.lock.unlock();
    POOL.lock.unlock();
    for a in ARENAS.iter().rev() {
        a.lock.unlock();
    }
}

struct Guard(&'static Arena);
impl Guard {
    #[inline]
    fn new(arena: usize) -> (Guard, &'static mut State) {
        let a = &ARENAS[arena];
        a.lock.lock();
        // SAFETY: the lock grants exclusive access to the state.
        (Guard(a), unsafe { &mut *a.state.get() })
    }
}
impl Drop for Guard {
    #[inline]
    fn drop(&mut self) {
        unsafe { self.0.lock.unlock() }
    }
}

#[inline(always)]
const fn run_bits(start: usize, n: usize) -> u64 {
    // n <= 63 and start + n <= 64.
    (((1u128 << n) - 1) as u64) << start
}

/// Lowest unit `u` (a multiple of `a`) such that units `u..u + n` are free.
#[inline]
fn find_run(free: u64, n: usize, a: usize) -> Option<usize> {
    let mut run = free & ALL_FREE;
    let mut k = 1;
    while k < n && run != 0 {
        let s = if k < n - k { k } else { n - k };
        run &= run >> s;
        k += s;
    }
    if a > 1 {
        let mut m = 0u64;
        let mut i = 0;
        while i < 64 {
            m |= 1 << i;
            i += a;
        }
        run &= m;
    }
    if run == 0 {
        None
    } else {
        Some(run.trailing_zeros() as usize)
    }
}

/// The segment containing a (non-huge) pointer.
#[inline(always)]
pub fn segment_of(p: *const u8) -> *mut Segment {
    ((p as usize) & !SEG_MASK) as *mut Segment
}

/// The span owning a pointer inside a segment.
///
/// # Safety
/// `p` must point into a live small object or large run.
#[inline(always)]
pub unsafe fn span_of(p: *const u8) -> *mut Span {
    let seg = segment_of(p);
    let unit = ((p as usize) & SEG_MASK) >> UNIT_SHIFT;
    let owner = *(*seg).owner.get_unchecked(unit) as usize;
    (*seg).spans.as_mut_ptr().add(owner)
}

/// Header kind of a live pointer: [`KIND_SEGMENT`] or [`KIND_HUGE`].
#[inline(always)]
pub unsafe fn kind_of(p: *const u8) -> u32 {
    if (p as usize) & SEG_MASK == 0 {
        KIND_HUGE
    } else {
        (*segment_of(p)).kind
    }
}

/// Maps a fresh segment for `arena`. Called without the arena lock held.
unsafe fn map_segment(arena: usize) -> *mut Segment {
    crate::fork::ensure_registered();
    let seg = os::map_aligned(SEG_SIZE, SEG_SIZE) as *mut Segment;
    if seg.is_null() {
        return seg;
    }
    MAPPED.fetch_add(SEG_SIZE, Relaxed);
    // Fresh mappings are zeroed: every span descriptor starts out empty.
    (*seg).kind = KIND_SEGMENT;
    (*seg).free_mask = ALL_FREE;
    (*seg).dirty_mask = 0;
    (*seg).arena = arena;
    seg
}

unsafe fn list_push(head: &mut *mut Segment, seg: *mut Segment) {
    (*seg).prev = ptr::null_mut();
    (*seg).next = *head;
    if !head.is_null() {
        (**head).prev = seg;
    }
    *head = seg;
}

unsafe fn list_remove(head: &mut *mut Segment, seg: *mut Segment) {
    let s = &mut *seg;
    if s.prev.is_null() {
        *head = s.next;
    } else {
        (*s.prev).next = s.next;
    }
    if !s.next.is_null() {
        (*s.next).prev = s.prev;
    }
}

/// Adds a fully free segment to an arena.
unsafe fn link_segment(st: &mut State, seg: *mut Segment) {
    (*seg).in_full = false;
    list_push(&mut st.head, seg);
    st.segments += 1;
    st.empty += 1;
    ARENA_SEGMENTS.fetch_add(1, Relaxed);
}

/// Removes a fully free segment from its arena.
unsafe fn unlink_segment(st: &mut State, seg: *mut Segment) {
    debug_assert!(!(*seg).in_full);
    list_remove(&mut st.head, seg);
    st.segments -= 1;
    ARENA_SEGMENTS.fetch_sub(1, Relaxed);
}

/// Moves a segment that regained free units back to the scanned list.
#[inline]
unsafe fn unfull(st: &mut State, seg: *mut Segment) {
    if (*seg).in_full {
        list_remove(&mut st.full, seg);
        list_push(&mut st.head, seg);
        (*seg).in_full = false;
    }
}

unsafe fn unmap_segment(seg: *mut Segment) {
    os::unmap(seg as *mut u8, SEG_SIZE, SEG_SIZE);
    MAPPED.fetch_sub(SEG_SIZE, Relaxed);
}

unsafe fn claim(st: &mut State, seg: *mut Segment, u: usize, n: usize) -> bool {
    let s = &mut *seg;
    if s.free_mask == ALL_FREE {
        st.empty -= 1;
    }
    let bits = run_bits(u, n);
    debug_assert_eq!(s.free_mask & bits, bits);
    s.free_mask &= !bits;
    let clean = s.dirty_mask & bits == 0;
    s.dirty_mask |= bits;
    for i in u..u + n {
        s.owner[i] = u as u8;
    }
    st.active_units += n;
    if s.free_mask == 0 {
        list_remove(&mut st.head, seg);
        list_push(&mut st.full, seg);
        s.in_full = true;
    }
    clean
}

/// Allocates `n` contiguous units starting at a multiple of `a` units, and
/// returns the descriptor of the run with `start`, `nunits` and `class` set.
/// The bool is true when the run is known to be zeroed.
pub unsafe fn alloc_run(n: usize, a: usize, class: u16) -> Option<(*mut Span, bool)> {
    debug_assert!((1..UNITS_PER_SEG).contains(&n));
    let arena = thread_arena();
    let mut fresh: *mut Segment = ptr::null_mut();
    loop {
        let (_g, st) = Guard::new(arena);
        let mut seg = st.head;
        let mut found = None;
        while !seg.is_null() {
            if let Some(u) = find_run((*seg).free_mask, n, a) {
                found = Some((seg, u));
                break;
            }
            seg = (*seg).next;
        }
        let (seg, u) = match found {
            Some(f) => f,
            None if !fresh.is_null() => {
                link_segment(st, fresh);
                let seg = fresh;
                fresh = ptr::null_mut();
                (seg, find_run(ALL_FREE, n, a)?)
            }
            None => {
                // Map outside the lock, then search again: another thread
                // may have freed space meanwhile.
                drop(_g);
                fresh = pool_pop(arena);
                if fresh.is_null() {
                    fresh = map_segment(arena);
                }
                if fresh.is_null() {
                    return None;
                }
                continue;
            }
        };
        let clean = claim(st, seg, u, n);
        if class == CLASS_LARGE {
            st.large_units += n;
        }
        let span = (*seg).spans.as_mut_ptr().add(u);
        (*span).start = (seg as *mut u8).add(u << UNIT_SHIFT);
        (*span).nunits = n as u8;
        (*span).class = class;
        drop(_g);
        if !fresh.is_null() {
            // Not needed after all.
            pool_push(fresh);
        }
        return Some((span, clean));
    }
}

/// Returns a span or large run to its segment.
pub unsafe fn free_run(span: *mut Span) {
    let seg = segment_of((*span).start);
    let u = ((*span).start as usize & SEG_MASK) >> UNIT_SHIFT;
    let n = (*span).nunits as usize;
    let to_pool = {
        let (_g, st) = Guard::new((*seg).arena);
        if (*span).class == CLASS_LARGE {
            st.large_units -= n;
        }
        (*span).nunits = 0;
        unfull(st, seg);
        let s = &mut *seg;
        s.free_mask |= run_bits(u, n);
        st.active_units -= n;
        if s.free_mask == ALL_FREE {
            if st.empty >= KEEP_EMPTY_PER_ARENA {
                unlink_segment(st, seg);
                true
            } else {
                st.empty += 1;
                false
            }
        } else {
            false
        }
    };
    if to_pool {
        pool_push(seg);
    }
}

/// Grows a large run in place to `new_n` units if the following units are free.
/// Returns whether the added units are known to be zeroed.
pub unsafe fn grow_run(span: *mut Span, new_n: usize) -> Option<bool> {
    let seg = segment_of((*span).start);
    let u = ((*span).start as usize & SEG_MASK) >> UNIT_SHIFT;
    let old_n = (*span).nunits as usize;
    if u + new_n > UNITS_PER_SEG {
        return None;
    }
    let (_g, st) = Guard::new((*seg).arena);
    let bits = run_bits(u + old_n, new_n - old_n);
    if (*seg).free_mask & bits != bits {
        return None;
    }
    let clean = claim(st, seg, u + old_n, new_n - old_n);
    for i in u + old_n..u + new_n {
        (*seg).owner[i] = u as u8;
    }
    st.large_units += new_n - old_n;
    (*span).nunits = new_n as u8;
    Some(clean)
}

/// Shrinks a large run in place to `new_n >= 1` units.
pub unsafe fn shrink_run(span: *mut Span, new_n: usize) {
    let seg = segment_of((*span).start);
    let u = ((*span).start as usize & SEG_MASK) >> UNIT_SHIFT;
    let old_n = (*span).nunits as usize;
    let (_g, st) = Guard::new((*seg).arena);
    unfull(st, seg);
    (*seg).free_mask |= run_bits(u + new_n, old_n - new_n);
    st.active_units -= old_n - new_n;
    st.large_units -= old_n - new_n;
    (*span).nunits = new_n as u8;
}

/// Returns free memory to the OS: unmaps cached empty segments and purges the
/// free units of the others. Returns the number of bytes released.
pub fn purge() -> usize {
    let mut released = huge_cache_clear() + pool_clear();
    for arena in 0..MAX_ARENAS {
        released += purge_arena(arena);
    }
    released
}

fn purge_arena(arena: usize) -> usize {
    let mut released = 0;
    let mut to_unmap: *mut Segment = ptr::null_mut();
    {
        let (_g, st) = Guard::new(arena);
        unsafe {
            let mut seg = st.head;
            while !seg.is_null() {
                let next = (*seg).next;
                let s = &mut *seg;
                if s.free_mask == ALL_FREE {
                    unlink_segment(st, seg);
                    st.empty -= 1;
                    s.next = to_unmap;
                    to_unmap = seg;
                    released += SEG_SIZE;
                } else {
                    let mut dirty_free = s.free_mask & s.dirty_mask;
                    while dirty_free != 0 {
                        let u = dirty_free.trailing_zeros() as usize;
                        let n = (!(dirty_free >> u)).trailing_zeros() as usize;
                        let start = (seg as *mut u8).add(u << UNIT_SHIFT);
                        if os::purge(start, n << UNIT_SHIFT) {
                            s.dirty_mask &= !run_bits(u, n);
                        }
                        released += n << UNIT_SHIFT;
                        dirty_free &= !run_bits(u, n);
                    }
                }
                seg = next;
            }
        }
    }
    unsafe {
        while !to_unmap.is_null() {
            let seg = to_unmap;
            to_unmap = (*seg).next;
            unmap_segment(seg);
        }
    }
    released
}

/// Snapshot of segment-level counters, in bytes.
pub struct SegStats {
    pub segments: usize,
    pub active: usize,
    pub large: usize,
}

pub fn seg_stats() -> SegStats {
    let mut out = SegStats {
        segments: 0,
        active: 0,
        large: 0,
    };
    out.segments = pool_count();
    for arena in 0..MAX_ARENAS {
        let (_g, st) = Guard::new(arena);
        out.segments += st.segments;
        out.active += st.active_units << UNIT_SHIFT;
        out.large += st.large_units << UNIT_SHIFT;
    }
    out
}

// ---------------------------------------------------------------------------
// Huge blocks

#[inline(always)]
pub unsafe fn huge_of(p: *const u8) -> *mut Huge {
    if (p as usize) & SEG_MASK == 0 {
        (p as usize - SEG_SIZE) as *mut Huge
    } else {
        segment_of(p) as *mut Huge
    }
}

#[inline]
fn round_unit(size: usize) -> Option<usize> {
    Some(size.checked_add(UNIT - 1)? & !(UNIT - 1))
}

struct HugeCache {
    lock: RawLock,
    inner: UnsafeCell<HugeCacheInner>,
}

struct HugeCacheInner {
    /// Freed huge blocks (user pointers) and when they were freed, oldest first.
    blocks: [(*mut u8, u64); HUGE_CACHE_SLOTS],
    len: usize,
    bytes: usize,
}

unsafe impl Sync for HugeCache {}

static HUGE_CACHE: HugeCache = HugeCache {
    lock: RawLock::new(),
    inner: UnsafeCell::new(HugeCacheInner {
        blocks: [(ptr::null_mut(), 0); HUGE_CACHE_SLOTS],
        len: 0,
        bytes: 0,
    }),
};

/// Whether a huge block has the standard layout (64 KiB header, 4 MiB
/// aligned mapping) that makes it reusable for any request of `align <= 64 KiB`.
#[inline]
unsafe fn huge_reusable(p: *mut u8) -> bool {
    let h = &*huge_of(p);
    os::CAN_TRIM && h.map_align == SEG_SIZE && p as usize - h.map_base as usize == UNIT
}

impl HugeCacheInner {
    unsafe fn remove(&mut self, i: usize) -> *mut u8 {
        let p = self.blocks[i].0;
        self.blocks.copy_within(i + 1..self.len, i);
        self.len -= 1;
        self.bytes -= (*huge_of(p)).usable;
        p
    }

    /// Removes blocks cached for longer than `DECAY_MS` into `out`.
    unsafe fn expire(
        &mut self,
        now: u64,
        out: &mut [*mut u8; HUGE_CACHE_SLOTS + 1],
        n: &mut usize,
    ) {
        while self.len != 0 && self.blocks[0].1 + DECAY_MS <= now {
            out[*n] = self.remove(0);
            *n += 1;
        }
    }
}

unsafe fn huge_unmap(p: *mut u8) {
    let h = &*huge_of(p);
    MAPPED.fetch_sub(h.map_len, Relaxed);
    os::unmap(h.map_base, h.map_len, h.map_align);
}

unsafe fn unmap_blocks(blocks: &[*mut u8]) {
    for &q in blocks {
        if q.is_null() {
            break;
        }
        huge_unmap(q);
    }
}

/// Takes the smallest cached block with at least `usable` bytes, trimming
/// it when it is more than 25% too big.
unsafe fn huge_cache_take(usable: usize) -> *mut u8 {
    let now = now_ms();
    let mut expired = [ptr::null_mut(); HUGE_CACHE_SLOTS + 1];
    let mut n = 0;
    HUGE_CACHE.lock.lock();
    let c = &mut *HUGE_CACHE.inner.get();
    c.expire(now, &mut expired, &mut n);
    let mut best = usize::MAX;
    let mut best_size = usize::MAX;
    for i in 0..c.len {
        let have = (*huge_of(c.blocks[i].0)).usable;
        if have >= usable && have < best_size {
            best = i;
            best_size = have;
        }
    }
    let p = if best == usize::MAX {
        ptr::null_mut()
    } else {
        c.remove(best)
    };
    HUGE_CACHE.lock.unlock();
    unmap_blocks(&expired);
    if !p.is_null() && best_size - usable > usable / 4 {
        // Give the excess back to the OS (one munmap, no page faults).
        let h = huge_of(p);
        os::unmap(p.add(usable), best_size - usable, 0);
        (*h).map_len -= best_size - usable;
        (*h).usable = usable;
        MAPPED.fetch_sub(best_size - usable, Relaxed);
    }
    p
}

/// Caches a freed block, evicting old ones to make room.
unsafe fn huge_cache_put(p: *mut u8) {
    let usable = (*huge_of(p)).usable;
    if usable > HUGE_CACHE_BYTES / 2 {
        return huge_unmap(p);
    }
    let now = now_ms();
    let mut evicted = [ptr::null_mut(); HUGE_CACHE_SLOTS + 1];
    let mut n = 0;
    HUGE_CACHE.lock.lock();
    let c = &mut *HUGE_CACHE.inner.get();
    c.expire(now, &mut evicted, &mut n);
    while c.len == HUGE_CACHE_SLOTS || c.bytes + usable > HUGE_CACHE_BYTES {
        evicted[n] = c.remove(0);
        n += 1;
    }
    c.blocks[c.len] = (p, now);
    c.len += 1;
    c.bytes += usable;
    HUGE_CACHE.lock.unlock();
    unmap_blocks(&evicted);
}

/// Unmaps every cached huge block; returns the bytes released.
fn huge_cache_clear() -> usize {
    let mut released = 0;
    loop {
        HUGE_CACHE.lock.lock();
        let c = unsafe { &mut *HUGE_CACHE.inner.get() };
        let p = if c.len == 0 {
            ptr::null_mut()
        } else {
            unsafe { c.remove(c.len - 1) }
        };
        unsafe { HUGE_CACHE.lock.unlock() };
        if p.is_null() {
            return released;
        }
        unsafe {
            released += (*huge_of(p)).map_len;
            huge_unmap(p);
        }
    }
}

/// Allocates a huge block. With `zero` the block is zeroed (always a fresh
/// mapping); otherwise a cached block may be reused.
pub unsafe fn huge_alloc(size: usize, align: usize, zero: bool) -> *mut u8 {
    crate::fork::ensure_registered();
    let usable = match round_unit(size) {
        Some(u) => u,
        None => return ptr::null_mut(),
    };
    if !zero && align <= UNIT {
        let p = huge_cache_take(usable);
        if !p.is_null() {
            HUGE_ACTIVE.fetch_add((*huge_of(p)).usable, Relaxed);
            return p;
        }
    }
    let (off, map_align) = if align < SEG_SIZE {
        (if align > UNIT { align } else { UNIT }, SEG_SIZE)
    } else {
        (align, align)
    };
    let len = match off.checked_add(usable) {
        Some(l) if l <= isize::MAX as usize => l,
        _ => return ptr::null_mut(),
    };
    let base = os::map_aligned(len, map_align);
    if base.is_null() {
        return base;
    }
    let p = base.add(off);
    let h = huge_of(p);
    let (mut map_base, mut map_len) = (base, len);
    if os::CAN_TRIM && (h as *mut u8) != base {
        // Overaligned: drop the unused head below the header.
        let head = h as usize - base as usize;
        os::unmap(base, head, 0);
        map_base = h as *mut u8;
        map_len -= head;
    }
    MAPPED.fetch_add(map_len, Relaxed);
    HUGE_ACTIVE.fetch_add(usable, Relaxed);
    ptr::write(
        h,
        Huge {
            kind: KIND_HUGE,
            map_base,
            map_len,
            map_align,
            usable,
        },
    );
    p
}

pub unsafe fn huge_free(p: *mut u8) {
    HUGE_ACTIVE.fetch_sub((*huge_of(p)).usable, Relaxed);
    if !huge_reusable(p) {
        return huge_unmap(p);
    }
    huge_cache_put(p);
}

/// Resizes a huge block without copying its bytes. Returns the (possibly
/// moved) block, or null if that is not possible. Bytes past the old usable
/// size read as zero after a successful grow.
pub unsafe fn huge_resize(p: *mut u8, new_size: usize, may_move: bool) -> *mut u8 {
    let h = huge_of(p);
    let usable = (*h).usable;
    let new_usable = match round_unit(new_size) {
        Some(u) => u,
        None => return ptr::null_mut(),
    };
    if new_usable == usable {
        return p;
    }
    if !os::CAN_TRIM {
        return if new_usable < usable {
            p
        } else {
            ptr::null_mut()
        };
    }
    if new_usable < usable {
        os::unmap(p.add(new_usable), usable - new_usable, 0);
        (*h).map_len -= usable - new_usable;
        (*h).usable = new_usable;
        MAPPED.fetch_sub(usable - new_usable, Relaxed);
        HUGE_ACTIVE.fetch_sub(usable - new_usable, Relaxed);
        return p;
    }
    let extra = new_usable - usable;
    let (map_base, map_len) = ((*h).map_base, (*h).map_len);
    if os::grow_in_place(map_base, map_len, map_len + extra) {
        (*h).map_len += extra;
        (*h).usable = new_usable;
        MAPPED.fetch_add(extra, Relaxed);
        HUGE_ACTIVE.fetch_add(extra, Relaxed);
        return p;
    }
    let off = p as usize - map_base as usize;
    if !may_move || (*h).map_align != SEG_SIZE || off >= SEG_SIZE {
        return ptr::null_mut();
    }
    // Reserve an aligned destination and move the pages there (no copy).
    let dst = os::map_aligned(off + new_usable, SEG_SIZE);
    if dst.is_null() {
        return dst;
    }
    if !os::move_pages(map_base, map_len, dst) {
        os::unmap(dst, off + new_usable, 0);
        return ptr::null_mut();
    }
    let h = dst as *mut Huge;
    (*h).map_base = dst;
    (*h).map_len = off + new_usable;
    (*h).usable = new_usable;
    MAPPED.fetch_add(extra, Relaxed);
    HUGE_ACTIVE.fetch_add(extra, Relaxed);
    dst.add(off)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs() {
        assert_eq!(find_run(ALL_FREE, 1, 1), Some(1));
        assert_eq!(find_run(ALL_FREE, 63, 1), Some(1));
        assert_eq!(find_run(ALL_FREE, 2, 2), Some(2));
        assert_eq!(find_run(ALL_FREE, 32, 32), Some(32));
        assert_eq!(find_run(ALL_FREE, 33, 32), None);
        let m = ALL_FREE & !run_bits(3, 2);
        assert_eq!(find_run(m, 3, 1), Some(5));
        assert_eq!(find_run(m, 2, 1), Some(1));
        assert_eq!(find_run(0, 1, 1), None);
    }
}
