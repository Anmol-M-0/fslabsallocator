# Migrating from tikv-jemallocator

## Cargo.toml

```diff
-tikv-jemallocator = "0.6"
-tikv-jemalloc-ctl = { version = "0.6", features = ["stats"] }
+fslabsallocator = "0.1"
+fslabsallocator-ctl = "0.1"
```

Remove any `tikv-jemalloc-sys` dependency and the jemalloc build environment
(`JEMALLOC_SYS_*` variables, C toolchain in CI images, `make`).

## Global allocator

```diff
-#[global_allocator]
-static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
+#[global_allocator]
+static GLOBAL: fslabsallocator::Fslabs = fslabsallocator::Fslabs;
```

`fslabsallocator::Jemalloc` exists as a deprecated alias, so a dependency
swap alone compiles.

## API mapping

| tikv-jemallocator / -ctl / -sys | fslabsallocator |
|---|---|
| `Jemalloc` (`GlobalAlloc`, `Allocator`) | `Fslabs` (same traits; `Allocator` with feature `alloc_trait`, nightly) |
| `usable_size(ptr)` | `usable_size(ptr)` |
| `tikv_jemalloc_sys::{malloc, calloc, realloc, free, mallocx, rallocx, xallocx, sallocx, dallocx, sdallocx, nallocx, malloc_usable_size, posix_memalign, aligned_alloc, free_sized, free_aligned_sized, MALLOCX_ALIGN, MALLOCX_LG_ALIGN, MALLOCX_ZERO}` | same names in `fslabsallocator_core::compat` (Rust functions, not exported C symbols) |
| `epoch::advance()` | `fslabsallocator_ctl::epoch::advance()` (no-op; stats are always live) |
| `stats::allocated/active/mapped/resident::read()` | `fslabsallocator_ctl::stats::*::read()` (returns `usize`, not `Result`) |
| `arenas::nbins`, `arenas.bin.<i>.size` | `fslabsallocator_ctl::arenas::{nbins, bin_size}` |
| `thread.tcache.flush` | `fslabsallocator_ctl::thread::flush()` |
| `arena.<i>.purge` | `fslabsallocator_ctl::purge()` |
| `mallctl` / `mallctlnametomib` / `mallctlbymib`, string keys | no equivalent: use the functions above |
| `malloc_stats_print` / `stats_print` | no equivalent: `format!("{:?}", fslabsallocator_ctl::snapshot())` |
| heap profiling (`prof.*`, `profiling` feature) | not available |
| `background_threads`, `malloc_conf`, `opt.*`, arenas, extent hooks | not available |
| `unprefixed_malloc_on_supported_platforms` (replace C `malloc`) | not available |

## Behaviour differences to check

See `docs/LIMITS.md` for measurements. The ones most likely to matter:

* There is no background thread. Freed memory goes back to the OS when the
  shared pool overflows, or after about 1 s of disuse once the allocator is
  used again. Free space inside partly used segments only goes back with
  `fslabsallocator::purge()`. Long-running services with large swings in heap
  size should call `purge()` periodically, as they would with jemalloc's
  `arena.<i>.purge`.
* C code linked into the program keeps using the system `malloc`.
* No heap profiling, `malloc_conf`, arenas API or `mallctl`.
