# fslabsallocator-global

Sets [`fslabsallocator`](../fslabsallocator) (a pure-Rust allocator) as the
`#[global_allocator]` on every target.

```toml
[dependencies]
fslabsallocator-global = "0.1"
```

```rust
use fslabsallocator_global as _;
```
