# fslabsjemallocator — Parity & Feature Specification

Concise specification of what needs to be added to `fslabsallocator` (to become a full `tikv-jemallocator` / jemalloc 5.3 drop-in replacement). Standard jemalloc conventions apply unless noted.

---

## 1. Unprefixed C Symbol Exports (`unprefixed_malloc_on_supported_platforms`)

Feature flag: `unprefixed_malloc_on_supported_platforms` (in `fslabsallocator`, `fslabsallocator-core`).

Export `#[no_mangle] pub unsafe extern "C" fn` wrappers backed by `fslabsallocator_core::compat`:

- Standard C allocator symbols:
  - `malloc`, `calloc`, `realloc`, `free`
  - `posix_memalign`, `aligned_alloc`, `memalign`, `valloc`, `pvalloc`
  - `malloc_usable_size`
  - `free_sized`, `free_aligned_sized` (C23)
- Prefixed jemalloc symbols (optional `prefixed` / `je_` namespace):
  - `je_malloc`, `je_calloc`, `je_realloc`, `je_free`
  - `je_mallocx`, `je_rallocx`, `je_xallocx`, `je_sallocx`, `je_dallocx`, `je_sdallocx`, `je_nallocx`
  - `je_posix_memalign`, `je_aligned_alloc`, `je_malloc_usable_size`
  - `je_mallctl`, `je_mallctlnametomib`, `je_mallctlbymib`
  - `je_malloc_stats_print`, `je_malloc_message`
- Linux/glibc interposition requirements:
  - Re-entrancy safety during dynamic loader / TLS init (`__libc_malloc` fallback or bootstrap bump allocator)
  - `realloc` / `free` safety when called by C/C++ deps (`RocksDB`, `aws_lc_rs`, `sqlite`, `foundationdb-c`)
  - `MALLOCX_ALIGN`, `MALLOCX_LG_ALIGN`, `MALLOCX_ZERO`, `MALLOCX_TCACHE`, `MALLOCX_TCACHE_NONE`, `MALLOCX_ARENA`

---

## 2. `mallctl` & Introspection API (`fslabsallocator-ctl`)

Replace plain-only Rust API with jemalloc-compatible string/MIB interface alongside existing typed helpers:

- Core C/Rust functions:
  - `mallctl(name, oldp, oldlenp, newp, newlen)`
  - `mallctlnametomib(name, mibp, miblenp)`
  - `mallctlbymib(mib, miblen, oldp, oldlenp, newp, newlen)`
  - `malloc_stats_print(write_cb, cbopaque, opts)`
- Standard keys:
  - `version`
  - `epoch` (RW; refresh cached stats snapshot or remain live)
  - `stats.allocated`, `stats.active`, `stats.metadata`, `stats.resident`, `stats.mapped`, `stats.retained`
  - `stats.arenas.<i>.*` (allocated, active, resident, mapped, dirty, muzzy, retained)
  - `arenas.nbins`, `arenas.bin.<i>.size`, `arenas.narenas`, `arenas.quantum`, `arenas.page`
  - `arena.<i>.purge`, `arena.<i>.decay`, `arena.<i>.reset`, `arena.<i>.destroy`
  - `thread.tcache.flush`, `thread.tcache.enabled`, `thread.arena`
  - `opt.*` (read-only mirror of active config)
- `Result`-returning typed wrappers matching `tikv-jemalloc-ctl` (`stats::*::read()`, `epoch::advance()`, `max_background_threads`, `background_thread`).

---

## 3. Background Threads & Automatic Decay

- `background_thread` feature flag & runtime toggle (`background_thread` / `max_background_threads` mallctl)
- Automatic timed purge / decay without caller having to poll `fslabsallocator::purge()`:
  - `dirty_decay_ms` (default jemalloc convention: `10000`)
  - `muzzy_decay_ms` (default jemalloc convention: `10000`)
  - Per-arena decay timers for both full and partly-used segments
- Graceful shutdown hook & `fork()` handling (pause/reinit background threads across `pthread_atfork`)

---

## 4. Runtime Configuration (`malloc_conf` / `MALLOC_CONF`)

- Parse `MALLOC_CONF` env var at init
- Export weak/overridable symbol `malloc_conf: *const c_char`
- Standard options to support:
  - `narenas`
  - `tcache`, `tcache_max`, `lg_tcache_max`
  - `background_thread`, `max_background_threads`
  - `dirty_decay_ms`, `muzzy_decay_ms`
  - `percpu_arena`
  - `oversize_threshold`
  - `metadata_thp`
  - `abort`, `abort_conf`
  - `junk`, `zero` (debug builds)
  - `prof`, `lg_prof_sample`, `prof_prefix`, `prof_active`, `prof_leak` (when `profiling` feature enabled)

---

## 5. Heap Profiling (`profiling` feature)

- Feature flag: `profiling` (matching `tikv-jemallocator`)
- Sampling allocator hook (`lg_prof_sample`)
- Stack unwinding / backtrace capture (e.g., `libunwind` / `frame-pointer` / `backtrace`)
- `prof.*` mallctl keys:
  - `prof.active`, `prof.dump`, `prof.reset`, `prof.prefix`, `prof.gdump`, `prof.interval`, `prof.thread_active_init`, `prof.thread_active`, `prof.thread_name`
- `jeprof`-compatible heap profile dump format

---

## 6. Arenas & Extent Hooks

- Configurable arena count (remove fixed `min(16, 4 * CPUs)` hard cap)
- Dynamic arena creation / destruction (`arenas.create`, `arena.<i>.destroy`)
- Thread-to-arena load balancing & `thread.arena` pinning
- Standard `extent_hooks_t` equivalent for custom backing allocators (`alloc`, `dalloc`, `destroy`, `commit`, `decommit`, `purge_lazy`, `purge_forced`, `split`, `merge`)
- Arena-level lock contention reduction for >16 CPU systems

---

## 7. Concurrency, Scaling & Memory Management

- Replace spin-then-yield locks with futex / OS-backed mutexes (`parking_lot`-style or raw `futex` on Linux) to avoid CPU burn under oversubscription
- Improve large-run search beyond linear first-fit (e.g., segregated free lists / size-indexed pairing heap / RB-tree per arena for fragmented multi-GiB heaps)
- Reduce `stats()` locking overhead (avoid taking all 53 class + 16 arena locks globally; support epoch-cached snapshots or atomic counters)
- Transparent Huge Pages (`THP`) / `madvise(MADV_HUGEPAGE)` / `madvise(MADV_FREE)` (muzzy) vs `MADV_DONTNEED` (dirty)

---

## 8. Debug & Hardening Features

- `debug` feature flag (jemalloc debug mode parity):
  - Internal assertions (`assert!` on invariants)
  - Junk filling (`0xa5` on alloc, `0x5a` on free)
  - Zero-on-alloc option (`zero:true`)
  - Double-free / invalid-free detection
  - Quarantine / redzone / guard-page option (optional, feature-gated)

---

## 9. Crate Compatibility & Feature Flags

Maintain Cargo feature parity with `tikv-jemallocator` / `tikv-jemalloc-ctl`:

- `fslabsallocator`:
  - `default = []`
  - `unprefixed_malloc_on_supported_platforms`
  - `background_threads` / `background_threads_runtime_support`
  - `profiling`
  - `stats`
  - `debug`
  - `alloc_trait` (nightly `core::alloc::Allocator`)
  - `disable_initial_exec_tls`
- `fslabsallocator-ctl`:
  - `stats`, `profiling`, `use_std`
- `fslabsallocator-core` (`-sys` compat):
  - Re-export `compat` under jemalloc-sys function names + `MALLOCX_*` constants
- Re-export `pub type Jemalloc = Fslabs;` (currently deprecated alias; keep for drop-in migration)

---

## 10. Platform Coverage & Verification

- End-to-end runtime test coverage (currently only Linux x86_64 glibc/musl tested):
  - Linux `aarch64` (glibc & musl)
  - macOS (`x86_64`, `aarch64`)
  - Windows (`msvc` / `gnu` if supported)
  - BSD targets (`freebsd`, `openbsd`) — note `openbsd` / `freebsd` cfgs used in `rauthy` and `mailserver.finsentry.app`
- Benchmark & regression matrix against `tikv-jemallocator` 0.6/0.8 with real C/C++ deps (specifically `RocksDB` + `aws_lc_rs` under mixed Rust/C allocation)
- Memory sanitizers & fuzzing: Valgrind, ThreadSanitizer, AddressSanitizer (on C-symbol mode), `cargo test --workspace --release`
- `fork()` safety tests with background threads + unprefixed `malloc` active

---

## 11. Build / Packaging Notes

- Keep **pure Rust, zero C compiler, zero `build.rs` / autotools (`configure` + `make`)** — primary compilation speed advantage over `tikv-jemalloc-sys`
- Preserve fast incremental Cargo caching & no `-O0` `_FORTIFY_SOURCE` issues (fixes workarounds like `rauthy/flake.nix`)
- Keep MSRV pinned (`rust-version = "1.79"`) or document bumps
- No `JEMALLOC_SYS_*` env vars required

