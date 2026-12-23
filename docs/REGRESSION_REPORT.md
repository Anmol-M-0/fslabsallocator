# Regression report: fslabsallocator 0.1.0

Environment: x86_64 Linux container, 4 vCPUs, 15 GiB RAM, rustc 1.97.0
(stable) and 1.79.0 (MSRV). Reference: `tikv-jemallocator` 0.6
(jemalloc 5.3.0). Commands are in `docs/TESTING.md`, and raw logs in
`docs/results/`.

## Result: all checks pass

| # | check | scope | result |
|---|---|---|---|
| 1 | `cargo test --workspace` (debug, internal assertions on) | 11 suites, 28 tests (including 3 doc tests) | pass |
| 2 | `cargo test --workspace --release` | same | pass |
| 3 | `cargo +1.79 test --workspace --release` (MSRV) | same | pass |
| 4 | upstream `tikv-jemallocator/tests/allocator_api.rs`, ported unchanged apart from names | 18 tests | pass (2 failed at first; fixed, see below) |
| 5 | upstream `tests/ffi.rs` + `tests/smoke_ffi.rs` (`mallctl` tests excluded: no counterpart) | 2 tests + 2 new C-semantics tests | pass |
| 6 | own `Allocator` API tests (`alloc_trait`) | 4 tests | pass |
| 7 | model-based fuzzer, default size, debug + release | 3 x 20k–40k ops, 8 threads | pass |
| 8 | model-based fuzzer, long campaign | seeds 11, 22, 33, 44, 55, 66, each 300k single-thread + 600k high-reuse + 8 threads x 300k (about 19.8M checked operations). Seeds 44, 55 and 66 (9.9M operations) ran on the final code; seeds 11–33 ran before the arena/pool rewrite | pass, no overlap, corruption, misalignment or non-zeroed memory |
| 9 | Valgrind memcheck | smoke, compat, usable_size, purge, stress (thread churn) | 0 errors |
| 10 | ThreadSanitizer (`-Zsanitizer=thread`, instrumented std) | final code: stress (8-thread cross-thread churn, 200 short-lived threads), compat, smoke, purge. Model tests (3) ran under TSAN before the arena/pool rewrite | 0 reports |
| 11 | musl (`x86_64-unknown-linux-musl`) | full workspace, release | pass |
| 12 | `fork()` while 4 threads allocate, 20 forks, child allocates | stress test | pass |
| 13 | address-space exhaustion (`RLIMIT_AS` 4 GiB) | `tools/limits oom` | null returned cleanly; small allocations keep working |
| 14 | cross-target `cargo clippy --all-targets -D clippy::all` | macOS x86_64/arm64, Windows MSVC/GNU, aarch64 Linux, FreeBSD, i686 Linux, x86_64 Linux | clean |
| 15 | `cargo fmt --check`, `cargo doc` | workspace | clean |
| 16 | `cargo package --workspace` (builds each crate from its packaged sources) | 4 crates | pass |

## Defects found and fixed

| defect | found by | status |
|---|---|---|
| `Allocator` resize that only changes alignment always moved the block (upstream expects it in place when possible) | check 4 | fixed (`realloc_aligned`) |
| `compat::free_aligned_sized` missing | check 5 | added |
| fast-path stack frame and GOT load (35% slower than jemalloc via `Vec`) | profiling during benchmarks | fixed; now 17% faster than jemalloc |
| large blocks 9x slower than jemalloc under threads (global lock + `mmap`/`munmap` thrash) | limits benchmark + `strace` | fixed (arenas, segment pool, no system calls under lock) |
| huge blocks: map/unmap on every allocation | limits benchmark | fixed (huge cache) |
| no memory returned after a large free until `purge()` | limits benchmark | fixed (bounded pool) |
| allocation cost grew with heap size | limits benchmark | fixed (full-segment list) |
| Windows build warnings | cross-target clippy | fixed |
| dev-dependency cycle blocked `cargo package` | check 16 | fixed |

## Not covered

* Running the tests on macOS, Windows, aarch64, FreeBSD or 32-bit (only
  compile- and lint-checked here; the CI workflow covers macOS, Windows and
  Linux arm64 once it runs).
* Miri (it cannot model `mmap`-backed allocators).
* Long-duration soak tests (hours or days) and real application workloads.
* AddressSanitizer (it cannot see inside a custom allocator's mappings).

Performance and memory comparisons are in `docs/LIMITS.md`.
