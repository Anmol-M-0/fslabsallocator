# fslabsallocator

**We are building `fslabsallocator` for AI.**

A fast, pure-Rust memory allocator designed for modern AI infrastructure —
inference engines, serving pipelines, tokenizers, vector/RAG backends, and
agentic runtimes — **written entirely in Rust**.

fslabsallocator is the successor of [`tikv-jemallocator`]. Instead of building
and linking the jemalloc C library, it is backed by `fslabsallocator-core`, an
allocator engine written in Rust with the same overall design as jemalloc.
There is no C compiler, `build.rs`, git submodule or `unsafe extern` symbol
involved.

```toml
[dependencies]
fslabsallocator = "0.1"
```

```rust
use fslabsallocator::Fslabs;

#[global_allocator]
static GLOBAL: Fslabs = Fslabs;
```

Or add `fslabsallocator-global` as a dependency and `use fslabsallocator_global as _;`.

## Why we're building this for AI

Modern AI workloads stress host memory differently than typical CRUD apps:
bursty traffic, huge transient buffers, heavy cross-thread handoffs, and tight
latency budgets. `fslabsallocator` is our foundation for tackling those
demands in pure Rust:

* **Large buffers & zero-copy growth.** Growing context buffers, staging
  arrays, and embedding batches benefit from cached huge mappings and
  `mremap`-backed growth (see [Performance](#performance): `11 ms` vs
  `1196–1569 ms` on jemalloc for 64 MiB growth; `3.8 ms` vs `83 ms` for
  8–32 MiB alloc/free churn).
* **Cross-thread pipelines.** Tokenizers, request batchers, and async serving
  workers routinely allocate on one thread and free on another. Per-thread
  pointer stacks avoid writing to freed blocks (no cache-line ping-pong), and
  batched transfer caches keep producer→consumer handoffs fast.
* **Fast reclamation under spikes.** When a burst ends, unused memory goes back
  to the OS instead of staying stranded (`164 MiB` RSS after freeing 1 GiB vs
  `630 MiB` on jemalloc and `1086 MiB` on glibc), with explicit `purge()` and
  `snapshot()` hooks for capacity control.
* **Zero C toolchain.** No C compiler, `build.rs`, git submodule, or
  `unsafe extern` symbols — drop it straight into Rust AI stacks and
  cross-compile cleanly.

Today this is a fast, general-purpose host-memory allocator engine (not a
GPU/CUDA device allocator). We are actively building it toward AI-first
workloads, telemetry, and serving reliability — check [`docs/LIMITS.md`](docs/LIMITS.md)
for measured limits and open trade-offs.

## Crates

| crate | replaces | contents |
|---|---|---|
| `fslabsallocator-core` | `tikv-jemalloc-sys` + the jemalloc C library | the allocator engine, plus `compat` (`malloc`, `mallocx`, `sdallocx`, `nallocx`, ... as Rust functions) |
| `fslabsallocator` | `tikv-jemallocator` | `Fslabs`: `GlobalAlloc`, `Allocator` (feature `alloc_trait`, nightly), `usable_size` |
| `fslabsallocator-ctl` | `tikv-jemalloc-ctl` | statistics, size-class info, purge, thread-cache flush |
| `fslabsallocator-global` | `tikv-jemallocator-global` | sets `Fslabs` as the global allocator |

## Design

The full description is in [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md).

* **Size classes.** Requests up to 256 KiB are rounded to one of 53 classes
  laid out like jemalloc's (8, 16, 32, 48 ... 128, then four per doubling).
  Rounding wastes at most 25% of a request.
* **Slab spans.** Each class is served from spans of 64 KiB–1 MiB carved from
  4 MiB-aligned segments. Never-used objects are handed out without touching
  their memory.
* **Thread caches.** Each thread caches free objects in a stack of pointers
  per class. Allocating and freeing a small block takes about 19 instructions:
  no atomics, no locks, no stack frame, and no write to the block, so freeing
  memory on another thread does not drag its cache line across cores.
* **Transfer caches.** Thread caches refill and flush in batches through a
  per-class array moved with one `memcpy`, which keeps producer/consumer
  patterns fast.
* **Arenas.** Segments are split over up to 16 arenas, each with its own lock,
  and threads are spread across them. No system call happens while a lock is
  held.
* **Large blocks** (up to almost 4 MiB) are runs of 64 KiB units inside a
  segment. They grow and shrink in place, and `alloc_zeroed` skips the
  `memset` on never-used units.
* **Huge blocks** get their own mapping. They shrink with `munmap`, grow with
  `mremap` (moving pages without copying on Linux), and freed ones are cached
  for reuse.
* **Metadata lookup** is a mask plus two loads, and `dealloc` of a small block
  needs no lookup at all.
* **Memory return.** Free segments go to a bounded shared pool, returned to
  the OS after about 1 s of disuse. `purge()` returns everything unused
  immediately.
* **Fork safety.** `pthread_atfork` handlers take and release every lock.
* **Portability.** Uses `mmap` on Unix and falls back to the system allocator
  for its backing memory elsewhere (for example on Windows).

## Performance

Measured on a 4-core x86_64 Linux container against `tikv-jemallocator` 0.6
and glibc, each as the real global allocator in its own process (medians;
lower is better). Full tables, memory measurements and caveats are in
[`docs/LIMITS.md`](docs/LIMITS.md). Reproduce with `tools/limits/run.sh`
and `tools/direct-bench`.

| workload | fslabsallocator | jemalloc | glibc |
|---|---:|---:|---:|
| random small churn, 1 thread | **106 ms** | 128 ms | 296 ms |
| random small churn, 64 threads | **36 ms** | 43 ms | 103 ms |
| one size class, frees on other threads, 4 threads | **18 ms** | 82 ms | 668 ms |
| 64 KiB–3 MiB blocks, 4 threads | **14 ms** | 31 ms | 77 ms |
| 8–32 MiB blocks alloc/free x20k | **3.8 ms** | 83 ms | 9.2 ms |
| realloc growth to 64 MiB x20 | **11 ms** | 1196–1569 ms | 40–49 ms |
| producer -> consumer x4M | **47–54 ms** | 62–67 ms | 1102–1127 ms |
| peak RSS, 215 MiB of mixed live objects | 249 MiB | 273 MiB | **227 MiB** |
| RSS right after freeing 1 GiB of small objects | **164 MiB** | 630 MiB | 1086 MiB |

## Production use

* Add `fslabsallocator::Fslabs` as the global allocator (or depend on
  `fslabsallocator-global`). No build-time configuration exists or is needed.
* Long-running services whose heap shrinks a lot should call
  `fslabsallocator::purge()` periodically (for example every 5–10 s from a
  housekeeping task) to return free memory held inside partly used segments.
* Export `fslabsallocator_ctl::snapshot()` (allocated / active / mapped) to
  your metrics. It takes the allocator's locks briefly, so sample it, don't
  call it per request.
* Read [`docs/LIMITS.md`](docs/LIMITS.md) before replacing jemalloc. The
  most likely blockers are reliance on `mallctl` keys or heap profiling, and C
  code that expected jemalloc to replace `malloc`.
* Roll out gradually and compare RSS and tail latency with your current
  allocator. This is new code without a production history.

## Differences from tikv-jemallocator

* The type is `Fslabs`. A deprecated `Jemalloc` alias eases migration (see
  [`docs/MIGRATING.md`](docs/MIGRATING.md)).
* `fslabsallocator-ctl` is a plain Rust API. There is no string-keyed
  `mallctl`, no heap profiling, no `malloc_conf` and no background threads.
* The engine does not export C `malloc`/`free` symbols, so it cannot replace
  the allocator of C code linked into the program.

## Documentation

| document | contents |
|---|---|
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | how the engine works: classes, spans, caches, arenas, memory return, locking |
| [`docs/AI_MEMORY_REQUIREMENTS.md`](docs/AI_MEMORY_REQUIREMENTS.md) | full CPU, Host↔GPU boundary, and GPU/VRAM requirements, gaps, and roadmap for AI |
| [`docs/LIMITS.md`](docs/LIMITS.md) | measured comparison with tikv-jemallocator, and every known limit |
| [`docs/REGRESSION_REPORT.md`](docs/REGRESSION_REPORT.md) | the regression campaign and its results |
| [`docs/TESTING.md`](docs/TESTING.md) | how to run every test suite and tool |
| [`docs/MIGRATING.md`](docs/MIGRATING.md) | moving from tikv-jemallocator, with an API mapping |

## License

Copyright (c) 2026 Anmol Maniyar, FinSentry Labs <info@finsentry.app> ([finsentry.app](https://finsentry.app)).

Dual-licensed, at your option, under either:

* [Apache License, Version 2.0](LICENSE-APACHE) (default SPDX metadata in `Cargo.toml`)
* [FinSentry Labs Public License, Version 1.0](LICENSE-FINSENTRY) (custom license derived from `MPL-2.0` with binding good-faith / no-weapons restrictions and [PATENTS](PATENTS))

See [NOTICE](NOTICE) for attribution and FinSentry Labs' good-faith /
no-weapons / fair-use / no-litigation notice (informational only under
Apache-2.0 Section 4(d); does not modify Apache-2.0), and
[tldr-license.md](tldr-license.md) for a plain-English summary.

[`tikv-jemallocator`]: https://github.com/tikv/jemallocator
