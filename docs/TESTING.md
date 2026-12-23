# Testing fslabsallocator

## Quick start

```bash
cargo test --workspace                 # debug: internal debug assertions on
cargo test --workspace --release
cargo +nightly test -p fslabsallocator --features alloc_trait   # Allocator API suites
cargo bench -p fslabsallocator         # throughput vs. the system allocator
```

On a stable toolchain, the `alloc_trait` suites can run with
`RUSTC_BOOTSTRAP=1 cargo test -p fslabsallocator --features alloc_trait`.

## Test suites

| suite | what it checks |
|---|---|
| `fslabsallocator-core` unit tests | size-class table shape; `class_of` is exact for every size 1..=256 KiB; aligned class selection; the unit-run bit search |
| `tests/smoke.rs` | basic use; over-alignment (rust-lang/rust#45955); alignment sweep 1 B..16 MiB x sizes 1 B..9 MiB; `alloc_zeroed` after dirty reuse; realloc across every category boundary keeps bytes; 5M-element `Vec` growth |
| `tests/usable_size.rs` | `usable_size >= size` and equals `good_size` (`nallocx`) |
| `tests/compat_api.rs` | FinSentry Labs tests for `fslabsallocator_core::compat` (`malloc`/`free`, `calloc` overflow and zeroing, `posix_memalign`/`aligned_alloc` validation, `realloc`, `mallocx`/`rallocx`/`xallocx`/`sallocx`/`dallocx`/`sdallocx`/`nallocx`, flag encoding) |
| `tests/allocator_api.rs` | `Vec<_, Fslabs>`, layout matrix roundtrip, concurrent aligned/zeroed slots, zero-sized blocks and transitions, `allocate_zeroed`, in-place shrink then `grow_zeroed`, failed growth, alignment changes, large shrink capacity drop, repeated cross-class shrink and metadata consistency |
| `tests/stress.rs` | 8 threads x 40k random operations with half the frees on another thread and content checks; 200 short-lived threads; `fork()` x 20 while 4 threads allocate |
| `tests/purge.rs` | 64 MiB allocated and freed is returned by `purge()` |
| `tests/model.rs` | model-based fuzzer (below) |
| `fslabsallocator-ctl` doc test | statistics API |
| `fslabsallocator-global` | installs as the global allocator |

### Model-based fuzzer

`tests/model.rs` runs random allocate / free / realloc sequences. Sizes
cluster around every internal boundary (8 B, 1 KiB, 64 KiB, 256 KiB, 4 MiB,
...) and alignments go up to 4 MiB. Every live block is kept in an interval
map, and each operation checks:

* no two live blocks overlap;
* alignment, and `usable_size >= size`;
* `alloc_zeroed` returns zeroes;
* every byte of a block survives until it is freed or reallocated (a per-block
  pattern is written and re-read).

It runs single-threaded (2,000 live blocks), with high reuse (16 live
blocks), and in 8 parallel threads. Scale with environment variables:

```bash
FSLABS_FUZZ_ITERS=300000 FSLABS_FUZZ_SEED=7 cargo test --release -p fslabsallocator --test model
```

## Tools

| check | command |
|---|---|
| Valgrind memcheck | `valgrind --error-exitcode=9 target/release/deps/smoke-* --test-threads=1` (same for `compat`, `usable_size`, `purge`, `stress many_short_lived_threads`) |
| ThreadSanitizer | `rustup component add rust-src`, then `RUSTC_BOOTSTRAP=1 RUSTFLAGS=-Zsanitizer=thread cargo test -Zbuild-std --target x86_64-unknown-linux-gnu --release -p fslabsallocator --test stress --test model -- --skip fork` |
| musl | `cargo test --workspace --release --target x86_64-unknown-linux-musl` |
| cross-compile | `cargo clippy --workspace --all-targets --target <triple> -- -D clippy::all` for apple-darwin, windows-gnu/msvc, aarch64-linux, freebsd, i686-linux |
| MSRV | `cargo +1.79 test --workspace` |

The latest results are in `docs/REGRESSION_REPORT.md`.
