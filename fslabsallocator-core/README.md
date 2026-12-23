# fslabsallocator-core

The pure-Rust allocator engine behind [`fslabsallocator`](../fslabsallocator).
It replaces `tikv-jemalloc-sys` and the jemalloc C library. Most users want the
`fslabsallocator` crate instead; this crate exposes the raw
`alloc`/`dealloc`/`realloc` functions and a jemalloc-style `compat` module.
