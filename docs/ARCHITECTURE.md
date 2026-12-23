# fslabsallocator architecture

This document describes how `fslabsallocator-core` works. It is meant for
people maintaining the engine or judging whether it fits a workload. User
documentation is in the crate READMEs and rustdoc.

## Source map

| file | role |
|---|---|
| `fslabsallocator-core/src/lib.rs` | public entry points (`alloc`, `dealloc`, `realloc*`, `free`, `usable_size`, `good_size`, `stats`, `purge`); routes each request to small / large / huge |
| `size_class.rs` | the 53 size classes, span geometry, thread-cache capacities (all `const`-evaluated tables) |
| `small.rs` | thread caches, per-class central state, transfer caches, slab spans |
| `segment.rs` | 4 MiB segments, arenas, the shared segment pool, unit runs (spans and large blocks), huge mappings and their cache, purge |
| `os.rs` | `mmap`/`munmap`/`madvise`/`mremap`, with a system-allocator fallback for non-Unix targets |
| `lock.rs` | test-and-test-and-set spin lock that yields under contention |
| `fork.rs` | `pthread_atfork` handlers |
| `compat.rs` | jemalloc-style `malloc`/`mallocx`/`sdallocx`/`nallocx`/... as Rust functions |

## Request routing

Every request `(size, align)` falls into exactly one category. The category
depends only on the layout, so `dealloc` can find the right path from the
layout alone.

| category | condition | served from |
|---|---|---|
| small | a size class `c` exists with `CLASS_SIZE[c] >= max(size, align)` and `CLASS_SIZE[c] % align == 0` (so `size <= 256 KiB` and `align <= 64 KiB`) | a slab span of class `c`, via the thread cache |
| large | not small; `ceil(size / 64 KiB) <= 64 - max(1, align / 64 KiB)` and `align <= 2 MiB` | a run of 64 KiB units inside a segment |
| huge | anything else | a dedicated mapping |

### Size classes

`8, 16, 32, 48, 64, 80, 96, 112, 128`, then four classes per doubling:
`160, 192, 224, 256, 320, 384, ..., 196608, 229376, 262144`. Rounding a
request up wastes at most 25% of it (12.5% on average). `class_of` uses a
129-entry lookup table up to 1 KiB and a `leading_zeros` formula above that.

Every class of at least 16 bytes is a multiple of 16. So `malloc`-style
requests are 16-byte aligned from 16 bytes up. A class can serve any
alignment that divides its size, because objects sit at multiples of the
class size from a 64 KiB-aligned span start.

## Memory layout

```
segment (4 MiB, 4 MiB-aligned)
+-----------+-----------+-----------+-----------+-- ... --+-----------+
|  unit 0   |  unit 1   |  unit 2   |  unit 3   |         |  unit 63  |
|  header   | span (c=5)| large run (2 units)   |         |           |
+-----------+-----------+-----------+-----------+-- ... --+-----------+
   header: kind, free_mask (u64), dirty_mask (u64), list links,
           owner[64] (unit -> first unit of its span/run),
           spans[64] (span/run descriptors)
```

* **Pointer to metadata** is `ptr & !(4 MiB - 1)`, the segment header. Unit 0
  is the header, so no user pointer is ever 4 MiB-aligned, except huge blocks
  with alignment of at least 4 MiB (see below). `owner[(ptr >> 16) & 63]`
  gives the span. No radix tree, no hash table, no lock.
* **Huge blocks** use the same trick. Their mapping is 4 MiB-aligned, holds a
  `Huge` header in its first 64 KiB, and the block starts at `max(64 KiB,
  align)`. Blocks with `align >= 4 MiB` start on a segment boundary, and their
  header sits exactly 4 MiB below.
* The header is about 3.2 KiB of the 64 KiB unit 0. The rest of the unit is
  never touched, so it costs address space but no RSS.

## Small objects

### Spans

A span is 1–16 units long, chosen per class as the smallest length that holds
at least 8 objects with at most 1/8 tail waste, capped at 16 units (so the four largest classes hold 6, 5, 4 and 4 objects). It is described by `Span`: a
free list, `bump` (objects carved so far), `used`, `cap` and partial-list links.
New objects come from `bump` without touching their memory. Freed objects
form an intrusive list inside the span.

### Thread cache

Each thread has one `TCache` in a `#[thread_local]`-style slot with no
destructor. It holds, per class, a stack of pointers (`Bin { stack, count,
max }`) inside one heap block of `TCACHE_SLOTS` = 5,671 pointers (44 KiB).
Capacities run from 256 objects for tiny classes down to 4 for the largest,
roughly 128 KiB per class.

```
alloc_small(c):  if bin.count > 0 { return bin.stack[--bin.count] }   // ~8 instrs
dealloc_small:   if bin.count < bin.max { bin.stack[bin.count++] = p } // ~8 instrs
```

There are no atomics, no lock and no write to the object. Before
initialisation `max == 0`, so the very first operation takes the slow path,
which sets up the cache. A separate `EXIT` thread-local carries the
destructor that flushes the cache when the thread ends. Touching it is
deferred to that slow path, so the fast path never checks whether a
destructor has been registered.

Re-entrancy: while the cache is being set up (state `INITIALIZING`, for
example while std registers the destructor, which allocates on some
platforms), or after it is torn down (`DEAD`), operations go straight to the
central state.

### Central state, per class

Protected by a per-class `RawLock` (cache-line padded):

1. **Transfer cache**: an array of up to 512 pointers (two thread caches'
   worth). A refill pops a batch with one `memcpy`, and a flush pushes one.
   In steady state, batches cycle between threads without any per-object
   work. This is what makes producer/consumer patterns fast.
2. **Partial span list**: spans with free or never-carved objects. Used when
   the transfer cache is empty (refill) or full (flush).

Refill takes `max / 2` objects, and a full bin flushes its older half.

A span whose objects have all come back is returned to its segment. The
exception is the last partial span of a class, which is kept to avoid
creating and destroying a span over and over.

## Segments and arenas

Segments belong to one of up to 16 **arenas** (`min(16, 4 x CPUs)` are
used). Each thread is assigned an arena round-robin on first use. An arena
has its own lock and two segment lists:

* `head`: segments with at least one free unit, scanned first-fit by
  `alloc_run`;
* `full`: segments with no free unit, never scanned. A segment moves back to
  `head` as soon as a unit is freed.

A block is always freed to the arena of its segment (`Segment::arena`), so a
block freed by a different thread still works. System calls (`mmap`,
`munmap`) are never made while an arena lock is held.

## Large blocks

A run of `n` units (`n <= 63`), found with a bit trick on the segment's
`free_mask`. `run &= run >> s` repeated about log2(n) times leaves bit `i` set
exactly when units `i..i+n` are free.

* **In-place growth** claims the following units if they are free.
  **Shrinking** frees the tail units.
* **`dirty_mask`** records units that may hold data. `alloc_zeroed` skips the
  `memset` on clean units, which covers fresh segments and units purged on
  Linux.

## Huge blocks

* Mapped with `mmap`, over-mapped and trimmed to reach the alignment.
* Shrink: `munmap` of the tail.
* Grow: `mremap` in place (Linux), otherwise a page-moving `mremap` into a
  fresh 4 MiB-aligned reservation, with no copying. The generic path copies.
* Free: blocks of standard layout (alignment of at most 64 KiB) go into a
  **huge cache** of up to 16 blocks and 256 MiB. Blocks bigger than 128 MiB
  are unmapped directly.
* Allocation (not zeroed) takes the smallest cached block that fits. If that
  block is more than 25% too big, the excess is unmapped first. Zeroed
  requests always get a fresh mapping, which the kernel provides zeroed.

## Memory return

Three layers sit between `free` and the operating system:

1. Each arena keeps **one** fully free segment for immediate reuse.
2. Further fully free segments go to a **shared pool** that every arena draws
   from before calling `mmap`. The pool holds at most 16 segments plus a
   quarter of the segments in use, and anything beyond that is unmapped right
   away. Pooled segments and cached huge blocks unused for **`DECAY_MS` (1 s)**
   are unmapped the next time the pool or the cache is touched.
3. `purge()` (or `fslabsallocator_ctl::purge()`) drains the transfer caches,
   empties the pool and the huge cache, unmaps every fully free segment, and
   `madvise(MADV_DONTNEED)`s the free units of partly used segments.

There is no background thread. A program that goes idle right after freeing
memory keeps the pool (at most its cap) until its next allocator activity or
a `purge()`. Free units inside partly used segments stay resident until
`purge()`.

## Concurrency

| state | protection |
|---|---|
| thread cache | owned by its thread |
| per-class central state, span free lists, `used`/`bump` | the class lock |
| segment lists, `free_mask`, `dirty_mask`, run lengths, `owner[]` | the owning arena's lock |
| shared segment pool | the pool lock |
| huge cache | the huge-cache lock |
| span `class`, `start` | written under a lock before the memory is handed out, then immutable while any object is live |
| statistics | counters under the above locks, plus two relaxed atomics |

Lock order: class lock, then arena lock. Pool and huge-cache locks are leaf
locks (nothing else is taken while they are held). Empty spans are released
after the class lock is dropped, and no system call happens under an arena
lock.

`fork`: a `pthread_atfork` prepare handler takes every class lock, every
arena lock, the pool lock and the huge-cache lock, in that order. Both parent and child release them afterwards. In the child,
other threads' cached objects are leaked (as in every allocator).

## Statistics

`stats()` sums per-class counters (`objects handed out x class size`; objects
held in thread caches count as allocated, as in jemalloc), large-run units and
huge bytes. It takes every class lock briefly, so do not call it in a hot loop.
