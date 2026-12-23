// Copyright (c) 2026 Anmol Maniyar <amaniyar000@gmail.com>, FinSentry Labs <info@finsentry.app> (https://finsentry.app)
// This Source Code Form is subject to the terms of the FinSentry Labs
// Public License, v. 1.0 (good-faith use only; no weapons development or
// prohibited uses). If a copy of this License was not distributed with
// this file, refer to the LICENSE file in the root of this repository.
// This Source Code Form is "Incompatible With Secondary Licenses", as
// defined by the FinSentry Labs Public License, v. 1.0.

//! Small objects: per-class central state plus per-thread caches.
//!
//! * Thread caches are stacks of pointers, one per class. Allocation pops and
//!   free pushes with no atomics, no locks and no write to the object itself,
//!   so freeing memory allocated by another thread does not drag its cache
//!   line across cores.
//! * Thread caches refill from and flush to the class's central state in
//!   batches, under a per-class lock. The central state first goes through a
//!   *transfer cache*, an array of pointers that moves whole batches with a
//!   `memcpy`; only when it is empty or full are objects carved from or
//!   returned to their slab spans.

use core::cell::{Cell, UnsafeCell};
use core::ptr;

use crate::lock::RawLock;
use crate::segment::{self, Free, Span};
use crate::size_class::{
    CLASS_CAP, CLASS_SIZE, CLASS_UNITS, NUM_CLASSES, TCACHE_MAX, TCACHE_SLOTS,
};

// ---------------------------------------------------------------------------
// Central (shared) state

const XFER_MAX: usize = 512;

struct CentralInner {
    /// Spans with free or never-carved objects.
    partial: *mut Span,
    /// Objects of this class handed out of the central state.
    out: usize,
    spans: usize,
    xfer_len: usize,
    xfer: [*mut u8; XFER_MAX],
}

#[repr(align(128))]
struct Central {
    lock: RawLock,
    inner: UnsafeCell<CentralInner>,
}

unsafe impl Sync for Central {}

#[allow(clippy::declare_interior_mutable_const)]
const CENTRAL_INIT: Central = Central {
    lock: RawLock::new(),
    inner: UnsafeCell::new(CentralInner {
        partial: ptr::null_mut(),
        out: 0,
        spans: 0,
        xfer_len: 0,
        xfer: [ptr::null_mut(); XFER_MAX],
    }),
};

static CENTRALS: [Central; NUM_CLASSES] = [CENTRAL_INIT; NUM_CLASSES];

/// Transfer-cache capacity: two thread caches' worth, at most `XFER_MAX`.
#[inline]
fn xfer_cap(c: usize) -> usize {
    let n = 2 * TCACHE_MAX[c] as usize;
    if n < XFER_MAX {
        n
    } else {
        XFER_MAX
    }
}

#[cfg(unix)]
pub(crate) fn lock_all() {
    for c in CENTRALS.iter() {
        c.lock.lock();
    }
}

#[cfg(unix)]
pub(crate) unsafe fn unlock_all() {
    for c in CENTRALS.iter().rev() {
        c.lock.unlock();
    }
}

#[inline]
unsafe fn partial_push(inner: &mut CentralInner, span: *mut Span) {
    (*span).prev = ptr::null_mut();
    (*span).next = inner.partial;
    if !inner.partial.is_null() {
        (*inner.partial).prev = span;
    }
    inner.partial = span;
    (*span).in_partial = true;
}

#[inline]
unsafe fn partial_remove(inner: &mut CentralInner, span: *mut Span) {
    let s = &mut *span;
    if s.prev.is_null() {
        inner.partial = s.next;
    } else {
        (*s.prev).next = s.next;
    }
    if !s.next.is_null() {
        (*s.next).prev = s.prev;
    }
    s.next = ptr::null_mut();
    s.prev = ptr::null_mut();
    s.in_partial = false;
}

unsafe fn new_span(c: usize) -> *mut Span {
    match segment::alloc_run(CLASS_UNITS[c] as usize, 1, c as u16) {
        Some((span, _)) => {
            let s = &mut *span;
            s.free = ptr::null_mut();
            s.bump = 0;
            s.used = 0;
            s.cap = CLASS_CAP[c];
            s.in_partial = false;
            span
        }
        None => ptr::null_mut(),
    }
}

/// Takes up to `want` objects of class `c` into `out`; returns how many.
#[cold]
unsafe fn central_take(c: usize, out: *mut *mut u8, want: u32) -> u32 {
    let central = &CENTRALS[c];
    central.lock.lock();
    let inner = &mut *central.inner.get();
    let want = want as usize;
    let mut n = 0usize;
    if inner.xfer_len != 0 {
        n = if want < inner.xfer_len {
            want
        } else {
            inner.xfer_len
        };
        inner.xfer_len -= n;
        ptr::copy_nonoverlapping(inner.xfer.as_ptr().add(inner.xfer_len), out, n);
    }
    let size = CLASS_SIZE[c];
    while n < want {
        let mut span = inner.partial;
        if span.is_null() {
            span = new_span(c);
            if span.is_null() {
                break;
            }
            inner.spans += 1;
            partial_push(inner, span);
        }
        let s = &mut *span;
        while n < want && !s.free.is_null() {
            let obj = s.free;
            s.free = (*obj).next;
            *out.add(n) = obj as *mut u8;
            n += 1;
            s.used += 1;
        }
        if n < want && s.bump < s.cap {
            // Never-used objects: handed out without touching their memory.
            let left = (s.cap - s.bump) as usize;
            let take = if want - n < left { want - n } else { left };
            let mut p = s.start.add(s.bump as usize * size);
            for i in 0..take {
                *out.add(n + i) = p;
                p = p.add(size);
            }
            s.bump += take as u32;
            s.used += take as u32;
            n += take;
        }
        if s.free.is_null() && s.bump == s.cap {
            partial_remove(inner, span);
        }
    }
    inner.out += n;
    central.lock.unlock();
    n as u32
}

/// Returns one object to its span; collects spans that became empty.
#[inline]
unsafe fn return_to_span(inner: &mut CentralInner, obj: *mut u8, released: &mut *mut Span) {
    let span = segment::span_of(obj);
    let s = &mut *span;
    let f = obj as *mut Free;
    (*f).next = s.free;
    s.free = f;
    s.used -= 1;
    if !s.in_partial {
        partial_push(inner, span);
    } else if s.used == 0 && (!s.prev.is_null() || !s.next.is_null()) {
        // Empty and not the only partial span: give its units back once the
        // class lock is dropped.
        partial_remove(inner, span);
        inner.spans -= 1;
        s.next = *released;
        *released = span;
    }
}

unsafe fn release_spans(mut released: *mut Span) {
    while !released.is_null() {
        let span = released;
        released = (*span).next;
        (*span).next = ptr::null_mut();
        (*span).free = ptr::null_mut();
        segment::free_run(span);
    }
}

/// Returns `n` objects of class `c` to the central state.
#[cold]
unsafe fn central_return(c: usize, objs: *const *mut u8, n: usize) {
    let central = &CENTRALS[c];
    central.lock.lock();
    let inner = &mut *central.inner.get();
    let room = xfer_cap(c) - inner.xfer_len;
    let k = if n < room { n } else { room };
    ptr::copy_nonoverlapping(
        objs.add(n - k),
        inner.xfer.as_mut_ptr().add(inner.xfer_len),
        k,
    );
    inner.xfer_len += k;
    let mut released: *mut Span = ptr::null_mut();
    for i in 0..n - k {
        return_to_span(inner, *objs.add(i), &mut released);
    }
    inner.out -= n;
    central.lock.unlock();
    release_spans(released);
}

/// Moves every transfer-cached object of class `c` back to its span.
fn drain_xfer(c: usize) {
    let central = &CENTRALS[c];
    central.lock.lock();
    let mut released: *mut Span = ptr::null_mut();
    unsafe {
        let inner = &mut *central.inner.get();
        while inner.xfer_len != 0 {
            inner.xfer_len -= 1;
            let obj = inner.xfer[inner.xfer_len];
            return_to_span(inner, obj, &mut released);
        }
        central.lock.unlock();
        release_spans(released);
    }
}

/// Returns transfer-cached objects to their spans so empty spans are freed.
pub fn drain_all() {
    for c in 0..NUM_CLASSES {
        drain_xfer(c);
    }
}

// ---------------------------------------------------------------------------
// Thread caches

#[derive(Clone, Copy)]
struct Bin {
    stack: *mut *mut u8,
    count: u32,
    /// Capacity; 0 while the cache is not live, which routes every operation
    /// to the slow path.
    max: u32,
}

const UNINIT: u8 = 0;
const INITIALIZING: u8 = 1;
const ALIVE: u8 = 2;
const DEAD: u8 = 3;

struct TCache {
    state: Cell<u8>,
    storage: Cell<*mut *mut u8>,
    bins: UnsafeCell<[Bin; NUM_CLASSES]>,
}

/// Flushes the thread cache when the thread exits.
struct ExitGuard;

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let _ = TC.try_with(|tc| unsafe {
            tc.state.set(DEAD);
            flush_bins(tc, true);
            let storage = tc.storage.replace(ptr::null_mut());
            if !storage.is_null() {
                crate::dealloc(storage as *mut u8, storage_bytes(), 8);
            }
        });
    }
}

std::thread_local! {
    // No destructor: access compiles to a plain thread-local load with no
    // lazy-registration check. `EXIT` carries the destructor instead and is
    // touched once per thread.
    static TC: TCache = const {
        TCache {
            state: Cell::new(UNINIT),
            storage: Cell::new(ptr::null_mut()),
            bins: UnsafeCell::new(
                [Bin { stack: ptr::null_mut(), count: 0, max: 0 }; NUM_CLASSES],
            ),
        }
    };
    static EXIT: ExitGuard = const { ExitGuard };
}

#[inline]
fn storage_bytes() -> usize {
    TCACHE_SLOTS * core::mem::size_of::<*mut u8>()
}

unsafe fn flush_bins(tc: &TCache, disable: bool) {
    let bins = &mut *tc.bins.get();
    for (c, bin) in bins.iter_mut().enumerate() {
        if bin.count != 0 {
            central_return(c, bin.stack, bin.count as usize);
            bin.count = 0;
        }
        if disable {
            bin.max = 0;
        }
    }
}

/// Sets the cache up; returns whether it is live.
#[cold]
#[inline(never)]
unsafe fn init(tc: &TCache) -> bool {
    match tc.state.get() {
        ALIVE => return true,
        UNINIT => {}
        _ => return false,
    }
    // Allocations made while registering the destructor or allocating the
    // storage bypass the cache.
    tc.state.set(INITIALIZING);
    if EXIT.try_with(|_| ()).is_err() {
        tc.state.set(DEAD);
        return false;
    }
    let storage = crate::alloc(storage_bytes(), 8) as *mut *mut u8;
    if storage.is_null() {
        tc.state.set(DEAD);
        return false;
    }
    tc.storage.set(storage);
    let bins = &mut *tc.bins.get();
    let mut off = 0;
    for (c, bin) in bins.iter_mut().enumerate() {
        bin.stack = storage.add(off);
        bin.count = 0;
        bin.max = TCACHE_MAX[c];
        off += TCACHE_MAX[c] as usize;
    }
    tc.state.set(ALIVE);
    true
}

/// Allocates an object of class `c` (uninitialised contents).
#[inline(always)]
pub unsafe fn alloc_small(c: usize) -> *mut u8 {
    TC.with(|tc| {
        let bin = (*tc.bins.get()).get_unchecked_mut(c);
        if bin.count != 0 {
            bin.count -= 1;
            *bin.stack.add(bin.count as usize)
        } else {
            alloc_slow(tc, c)
        }
    })
}

#[cold]
#[inline(never)]
unsafe fn alloc_slow(tc: &TCache, c: usize) -> *mut u8 {
    if !init(tc) {
        let mut p = ptr::null_mut();
        central_take(c, &mut p, 1);
        return p;
    }
    let bin = (*tc.bins.get()).get_unchecked_mut(c);
    let n = central_take(c, bin.stack, (bin.max / 2).max(1));
    if n == 0 {
        return ptr::null_mut();
    }
    bin.count = n - 1;
    *bin.stack.add(bin.count as usize)
}

/// Frees an object of class `c`.
#[inline(always)]
pub unsafe fn dealloc_small(p: *mut u8, c: usize) {
    TC.with(|tc| {
        let bin = (*tc.bins.get()).get_unchecked_mut(c);
        if bin.count < bin.max {
            *bin.stack.add(bin.count as usize) = p;
            bin.count += 1;
        } else {
            dealloc_slow(tc, p, c)
        }
    })
}

#[cold]
#[inline(never)]
unsafe fn dealloc_slow(tc: &TCache, p: *mut u8, c: usize) {
    if !init(tc) {
        central_return(c, &p, 1);
        return;
    }
    let bin = (*tc.bins.get()).get_unchecked_mut(c);
    if bin.count == bin.max {
        // Flush the older (colder) half; keep the recently freed objects.
        let half = (bin.max / 2).max(1) as usize;
        central_return(c, bin.stack, half);
        let keep = bin.count as usize - half;
        ptr::copy(bin.stack.add(half), bin.stack, keep);
        bin.count = keep as u32;
    }
    *bin.stack.add(bin.count as usize) = p;
    bin.count += 1;
}

/// Returns every object cached by the calling thread to the central state.
pub fn flush_thread_cache() {
    let _ = TC.try_with(|tc| unsafe {
        if tc.state.get() == ALIVE {
            flush_bins(tc, false);
        }
    });
}

/// Per-class central counters: (objects handed out, spans).
pub fn class_stats(c: usize) -> (usize, usize) {
    let central = &CENTRALS[c];
    central.lock.lock();
    let inner = unsafe { &*central.inner.get() };
    let r = (inner.out, inner.spans);
    unsafe { central.lock.unlock() };
    r
}
