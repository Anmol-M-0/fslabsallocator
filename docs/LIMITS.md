# Limits of fslabsallocator compared with tikv-jemallocator

This report is based on the regression and stress campaign in
`docs/REGRESSION_REPORT.md` and the benchmark harnesses in `tools/`.
Everything was measured on one 4-core x86_64 Linux (glibc) container with
15 GiB of RAM, against `tikv-jemallocator` 0.6 (jemalloc 5.3) and glibc
`malloc`. Each allocator ran in its own process as the real
`#[global_allocator]`. Times are medians of 5 runs (3 for the slower ones).
Raw output is in `docs/results/`. Treat the numbers as relative: other
hardware, kernels and workloads will differ.

## 1. Summary

| area | fslabsallocator vs jemalloc |
|---|---|
| small-object speed, 1–64 threads | **faster** (1.1–1.3x on churn, 2–4x on LIFO and cross-thread frees) |
| same-class cross-thread contention | **3–4x faster** |
| large blocks (64 KiB–3 MiB), 1–16 threads | **1.5–4x faster** |
| huge blocks (8–32 MiB) alloc/free loop | **about 20x faster** (cache plus trimming) |
| `realloc` growth of one buffer to 64 MiB | **about 100x faster** (in-place unit growth and `mremap`) |
| peak RSS, mixed live set | **about 9% lower** |
| memory given back right after a large free | **better** (164 vs 630 MiB) |
| fragmentation after random frees | same (both slab designs) |
| control and introspection API | **much smaller** (no `mallctl`, profiling, `malloc_conf`) |
| platform coverage that was actually run | **narrower** (Linux x86_64 only; other targets compile-checked) |
| maturity | **new code**, no production history |

## 2. Measured results

### Throughput (lower is better)

| workload (`tools/limits`) | threads | fslabs | jemalloc | glibc |
|---|---:|---:|---:|---:|
| random small churn, 16M ops total | 1 | **106 ms** | 128 ms | 296 ms |
| | 4 | **31 ms** | 34 ms | 88 ms |
| | 16 | **30 ms** | 36 ms | 90 ms |
| | 64 | **36 ms** | 43 ms | 103 ms |
| one size class, batches freed by other threads, 8M ops | 1 | **27 ms** | 117 ms | 281 ms |
| | 4 | **18 ms** | 82 ms | 668 ms |
| | 16 | **19 ms** | 62 ms | 536 ms |
| 64 KiB–3 MiB blocks, 200k ops total | 1 | **22 ms** | 87 ms | 138 ms |
| | 4 | **14 ms** | 31 ms | 77 ms |
| | 16 | **31 ms** | 46 ms | 96 ms |
| 8–32 MiB alloc + touch + free, x20k | 1 | **3.8 ms** | 83 ms | 9.2 ms |
| 4 KiB at 2 MiB alignment, x20k | 1 | **0.5 ms** | 3.0 ms | 111 ms |
| spawn + join 5000 threads that allocate | – | **232 ms** | 357 ms | 267 ms |

| workload (`tools/direct-bench`, `GlobalAlloc` called directly) | fslabs | jemalloc | glibc |
|---|---:|---:|---:|
| alloc+free 64 B LIFO x10M | **12–15 ms** | 27–34 ms | 59–62 ms |
| random small churn x10M | **54–62 ms** | 75–91 ms | 147–182 ms |
| mixed sizes up to 1 MB x2M | **28–35 ms** | 113–117 ms | 134–142 ms |
| realloc growth to 64 MiB x20 | **11 ms** | 1196–1569 ms | 40–49 ms |
| 4 threads small churn x2M each | **13–14 ms** | 19–20 ms | 39–41 ms |
| producer → consumer x4M | **47–54 ms** | 62–67 ms | 1102–1127 ms |

### Memory

| measurement | fslabs | jemalloc | glibc |
|---|---:|---:|---:|
| peak RSS for 215 MiB of mixed live objects | 249 MiB | 273 MiB | 227 MiB |
| allocate 1 GiB of small objects: peak | 1177 MiB | 1197 MiB | 1150 MiB |
| ... right after freeing all of it | **164 MiB** | 630 MiB | 1086 MiB |
| ... 12 s later, idle | 164 MiB | 630 MiB | 1086 MiB |
| ... after an explicit purge | **1 MiB** | 21 MiB | 1086 MiB (no purge) |
| 1 GiB of small objects, 90% freed at random: RSS / live | 12.2x | 11.9x | 12.5x |
| ... then 256 MiB of a different size class | +266 MiB | +281 MiB | **+5 MiB** |
| RSS per idle thread (1000 threads, 53 small blocks each) | 842 KiB | 889 KiB | 790 KiB |
| allocatable under a 4 GiB address-space limit (64 MiB blocks) | **4032 MiB** | 3392 MiB | 4032 MiB |

## 3. Limits and differences

### 3.1 Features jemalloc has and fslabsallocator does not

* **No `mallctl` namespace.** String-keyed reads and writes (`stats.*`,
  `opt.*`, `arena.<i>.*`, `thread.*`, `prof.*`) do not exist. The
  `fslabsallocator-ctl` crate offers a fixed set of functions instead (stats,
  size classes, purge, thread-cache flush). Code that reads arbitrary keys must
  be rewritten. See `docs/MIGRATING.md`.
* **No heap profiling** (`prof.*`, `MALLOC_CONF=prof:true`, `jeprof` dumps).
  Use an external profiler (heaptrack, bytehound, perf) instead.
* **No `malloc_conf` / `MALLOC_CONF` tuning.** Size classes, cache sizes,
  arena count (16), decay time (1 s) and cache bounds are compile-time
  constants.
* **No background threads.** jemalloc can purge from a background thread.
  fslabsallocator only returns memory during allocator calls or on
  `purge()` (see 3.3).
* **No `malloc_stats_print`.** `fslabsallocator_ctl::snapshot()` gives the
  totals but no per-bin or per-arena report.
* **Cannot replace C `malloc`.** tikv-jemallocator's
  `unprefixed_malloc_on_supported_platforms` routed C and C++ allocations to
  jemalloc. fslabsallocator only serves Rust allocations. C libraries linked
  into the program keep using the system allocator, so their memory is not in
  fslabsallocator's statistics.
* **No explicit arenas or extent hooks** (`MALLOCX_ARENA`, `arena.<i>.extent_hooks`,
  `MALLOCX_TCACHE`). The `compat` module accepts and ignores those flag bits.

### 3.2 Platform coverage

* **Run and tested:** x86_64 Linux with glibc and with musl.
* **Compile- and clippy-checked only:** macOS (x86_64, arm64), Windows
  (MSVC, GNU), aarch64 Linux, FreeBSD, i686 Linux. The CI workflow runs the
  tests on Linux arm64, macOS and Windows, but those jobs have not run yet.
* **Windows and other non-Unix targets** get their memory from the system
  allocator, with a 4 MiB alignment per segment. That costs more address
  space and commit charge than `mmap`. Trimming, purging and `mremap` are not
  available there (huge blocks are never shrunk in place, `purge()` cannot
  release partly used segments, and huge blocks are not cached). jemalloc has
  native `VirtualAlloc` support.
* **32-bit targets** compile, but the tests have not run on one. 4 MiB
  segments plus up to 256 MiB of cached huge blocks consume address space
  quickly on 32-bit systems.

### 3.3 Memory return

* **No time-based decay while idle.** Pooled segments and cached huge blocks
  are released once unused for 1 s, but that is only checked when the
  allocator next touches the pool or cache. A process that frees memory and
  then goes idle keeps up to the pool cap (64 MiB plus a quarter of the in-use
  segments) plus up to 256 MiB of huge cache until its next large allocation
  or a `purge()`. jemalloc without background threads behaves the same, and
  held more in this test (630 vs 164 MiB).
* **Free units in partly used segments are only purged on `purge()`.**
  Long-running services with a sawtooth heap should call
  `fslabsallocator::purge()` periodically (for example every few seconds from
  a housekeeping task). It is cheap when there is nothing to release.
* **Cross-class reuse is limited.** A span only goes back to its segment
  when all its objects are free. After freeing 90% of a large small-object
  heap at random, almost every span still holds a survivor, so a different
  size class needs new memory (+266 MiB in the test). jemalloc behaves the
  same (+281 MiB). glibc, which merges free chunks, reused nearly all of it.

### 3.4 Size and alignment

* Requests above `isize::MAX` or that cannot be mapped return null, as
  `GlobalAlloc` requires. Nothing aborts inside the allocator.
* Alignments up to 64 KiB use slabs, up to 2 MiB use segment runs, and
  beyond that dedicated mappings. Alignments of 4 MiB or more over-reserve
  `align` bytes of address space (not RSS) per block.
* `usable_size` can be up to 25% above the request for small blocks, up to
  64 KiB above it for large blocks, and up to 25% above it for a reused
  cached huge block.

### 3.5 Concurrency and scale

* **Arenas are fixed at `min(16, 4 x CPUs)`** and assigned round-robin per
  thread, with no load balancing. More than 16 CPUs hammering large
  allocations will share arenas.
* **Locks are spin-then-yield**, not futex-based. Under heavy
  oversubscription (64 threads on 4 cores) the measured cost stayed low, but a
  thread preempted while holding a class lock makes others spin and yield
  rather than sleep.
* **Large-run search is first-fit over an arena's non-full segments.** With
  many partly free segments (a fragmented multi-GiB large-block heap), each
  new span or large run scans more segments. With a 4 GiB heap the cost
  matched jemalloc (230 vs 272 ms for 200k new objects). Very large or
  fragmented heaps can do worse.
* **`stats()` takes every class and arena lock** (53 + 16). Call it from
  monitoring, not per request.
* **Thread caches hold up to 44 KiB of pointers per thread** and up to about
  128 KiB of objects per size class. A thread's cache is flushed when it
  exits. Allocations made after that (from other thread-local destructors)
  still work, but bypass the cache.

### 3.6 Robustness and security

* **No hardening.** There are no guard pages, no free-list pointer
  encryption, and no double-free or invalid-free detection. A double free can
  hand the same block out twice, and freeing a foreign pointer is undefined
  behaviour. jemalloc's release builds also detect little, but it has a
  debug configuration with assertions and junk filling that fslabsallocator
  lacks.
* **Not async-signal-safe** (neither is jemalloc). Do not allocate in signal
  handlers.
* **`fork()`** is supported: all locks are taken around `fork`, and the
  child can allocate. The other threads' cached objects are leaked in the
  child, as with jemalloc.
* **Maturity.** jemalloc has over a decade of production use. fslabsallocator
  is new. It passed about 20 million fuzzed operations (9.9 million on the final code), the upstream
  `Allocator` test suite, Valgrind and ThreadSanitizer (see the regression
  report), but it has no production track record. Roll it out gradually and
  watch RSS and latency.

## 4. Issues found and fixed during this campaign

| issue | how it was found | fix | effect |
|---|---|---|---|
| `Allocator::grow`/`shrink` with only an alignment change always moved the block | 2 failures in the ported upstream `allocator_api` suite | `realloc_aligned` keeps the block when the address and size class allow | 18/18 upstream tests pass |
| `free_aligned_sized` missing from `compat` | porting upstream `ffi.rs` | added | upstream FFI test passes |
| small-allocation fast path had a stack frame and a GOT-indirect table load | callgrind plus disassembly after the global-allocator benchmark showed a 35% gap to jemalloc | frameless fast path with tail calls; table read rip-relative | single-thread churn 162 → 106 ms (now faster than jemalloc) |
| large blocks 9x slower than jemalloc with 4–16 threads | `tools/limits large` | 16 arenas; no system calls under locks; shared segment pool with 1 s decay | 265 → 14 ms (4 threads) |
| every huge free/alloc cost `munmap` + `mmap` + page faults | `tools/limits huge`; `strace -c` showed 8,200 map/unmap pairs | huge-block cache (16 blocks / 256 MiB) with trimming and 1 s decay | 213 → 3.8 ms |
| 1 GiB freed was kept entirely until `purge()` | `tools/limits retain` | pool capped at 64 MiB + 25% of in-use segments | RSS after free 1177 → 164 MiB |
| allocation slowed with heap size (scan of full segments) | `tools/limits bigheap` | full segments moved to a separate, unscanned list | 731 → 230 ms |
| Windows build warnings (Unix-only fork helpers) | cross-target clippy | `cfg(unix)` | clean on all targets |
| crates could not be packaged (dev-dependency cycle) | `cargo package --workspace` | path-only dev-dependencies | all 4 crates package and verify |
