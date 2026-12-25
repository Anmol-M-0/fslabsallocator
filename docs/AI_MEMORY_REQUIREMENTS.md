# AI Memory Allocator Requirements (CPU & GPU)

This document defines the complete set of engineering requirements for
`fslabsallocator` to serve as a full-stack memory allocator for modern AI
workloads — covering **CPU (host) memory**, **Host ↔ GPU boundary memory**,
and **GPU (device / VRAM) memory** — for both inference serving and training
pipelines.

It serves two purposes:

1. **Gap analysis:** Records what `fslabsallocator` already satisfies today
   (referencing [`ARCHITECTURE.md`](ARCHITECTURE.md) and [`LIMITS.md`](LIMITS.md))
   versus what is missing.
2. **Design contract:** Specifies the exact capabilities, invariants, APIs,
   and benchmarks required before claiming full CPU+GPU AI readiness.

> **Current status:** `fslabsallocator` v0.1 is a fast, pure-Rust **host (CPU)
> general-purpose allocator** replacing `tikv-jemallocator`. It has **no** GPU,
> CUDA, pinned-memory, NUMA, THP, or C `malloc` interposition support today.

---

## 1. Target AI Architecture Overview

AI systems do not have a single flat heap. They operate across distinct memory
tiers with different addressing, coherence, lifetime, and fault semantics:

```mermaid
flowchart TB
    App["AI Runtime / Framework (Serving Engine, Inference, Training, RAG, Agents)"]

    App --> Host["Tier 1: Host (CPU) Memory - fslabsallocator-core (existing)"]
    App --> Boundary["Tier 2: Host to GPU Boundary - Pinned, Write-Combined, Unified, RDMA/IPC"]
    App --> Device["Tier 3: Device (GPU / VRAM) Memory - Stream-Ordered Pools, VMM, Multi-GPU"]

    Host --> H1["Small/Medium Host Objects (Tokens, JSON, RPC, ASTs, Graph Nodes)"]
    Host --> H2["NUMA-Local & HugePage Arenas (CPU Weights, KV Offload, Embeddings)"]
    Host --> H3["Dedicated Huge / File-Backed (mmap safetensors, KV Swap, Scratch)"]

    Boundary --> B1["Pinned Host Staging (cudaHostAlloc / cuMemHostAlloc)"]
    Boundary --> B2["Unified / Managed Memory (cudaMallocManaged + Prefetch Hints)"]
    Boundary --> B3["NIC / NVMe Direct / GPUDirect (Aligned DMA-Registered Pools)"]

    Device --> D1["Stream-Ordered Pools (Tensor Activations, Workspace)"]
    Device --> D2["Caching / Slab / VMM Allocator (Weights, Optimizer States, Defrag)"]
    Device --> D3["Paged KV-Cache & Static Pools (Fixed-Block Attention Pages, CUDA Graphs)"]
    Device --> D4["Multi-GPU / IPC / Collective (NVLink, Peer Access, NCCL, Export Handles)"]
```

### Key architectural rule

GPU device pointers **cannot** be managed by `fslabsallocator-core`'s current
in-band metadata design:

* Host code dereferences unit 0 of each 4 MiB-aligned segment via
  `ptr & !(4 MiB - 1)` ([`ARCHITECTURE.md`](ARCHITECTURE.md)).
* Freed small objects store an intrusive free list **inside the object bytes**.

Therefore, **all GPU and non-CPU-dereferenceable memory tiers MUST keep
metadata strictly out-of-band on the host** (radix tree, interval map, or
handle table keyed by `(device_id, ptr)` or virtual region handle).

---

## 2. Tier 1: CPU (Host) Memory Requirements

### 2.1 Fast Allocation, Cross-Thread Pipelines & Fragmentation

AI serving and ingestion pipelines combine small bursts (JSON/gRPC parsing,
tokenization, prompt templating, agent tool states) with large transient
tensors, embedding batches, and producer→consumer handoffs across async workers.

| Requirement | Why AI Needs It | Status Today | Target / Action |
|---|---|---|---|
| Low-latency small alloc/free | Tokenizers, request structs, graph builders | **Met** (12–15 ms 64 B LIFO x10M; ~19 instrs, no atomics on fast path) | Maintain regression floor |
| Lock-free cross-thread free (no false sharing) | Tokenizer/batcher thread allocates, worker frees | **Met** (pointer-stack tcache; no write to freed block; 18 ms vs 82 ms jemalloc) | Maintain; add bounded per-thread cache tuning |
| Fast batched producer→consumer transfer | Async queues, streaming SSE/gRPC | **Met** (512-ptr transfer cache; 47–54 ms vs 62–67 ms jemalloc) | Evaluate adaptive batch sizes under >64 threads |
| Zero-copy buffer growth | Growing context/prompt/serialization buffers | **Met** on Linux (`mremap`, 11 ms vs 1196–1569 ms jemalloc) | Add `VirtualAlloc`/platform equivalents where possible |
| Huge transient buffer reuse | 8–32 MiB staging/activation arrays | **Met** (16-block / 256 MiB cache; 3.8 ms vs 83 ms jemalloc) | Make cache cap & decay runtime-configurable (AI batches often exceed 256 MiB) |
| Anti-fragmentation & cross-class reuse | Long-running multi-day servers with shifting request sizes | **Partial** (12.2x RSS/live after 90% random small free; +266 MiB on new class) | Add optional slab compaction / purge thresholds and class-aware recycling metrics |
| Scalable large-block search on huge heaps | 64–512 GiB host RAM inference nodes | **Gap** (first-fit scan over non-full segments) | Replace linear scan with size-segregated bitmaps / free-list buckets (`O(1)` / `O(log n)`) |
| High-core-count arena scaling | Dual-socket EPYC/Xeon/Grace (64–256+ cores) | **Gap** (fixed `min(16, 4 * CPUs)` arenas, round-robin) | Allow up to 128–256+ arenas, thread-to-arena affinity, and dynamic rebalancing |
| Preemption-safe locking | Heavy oversubscription (Ray, Tokio, OpenMP, Python GIL) | **Gap** (spin-then-yield locks; no futex fallback) | Add adaptive spin → futex/OS-wait lock to prevent convoy/CPU burn |

### 2.2 NUMA Topology Awareness

Multi-socket CPU inference (MoE offloading, CPU+GPU hybrid serving, large
vector indexes) loses 20–50%+ memory bandwidth on remote NUMA reads.

* **NUMA-local arenas:** Bind arenas to NUMA nodes (`getcpu` / sched_getcpu)
  and allocate backing memory with `mbind` / `MPOL_PREFERRED` / `MPOL_BIND`
  (Linux) or `VirtualAllocExNuma` (Windows).
* **Cross-socket free routing:** Freeing memory allocated on node `A` from a
  thread on node `B` MUST return it to node `A`'s arena (preserving locality).
* **Node-interleaved huge allocations:** Option for `MPOL_INTERLEAVE` on
  multi-socket shared tensors, KV-cache offload slabs, and HNSW/IVF vector
  indexes.
* **GPU-to-NUMA affinity:** Expose mapping between each GPU's PCIe root
  complex (`numa_node`) and the corresponding host arena for staging/pinned
  allocations.

### 2.3 Huge Pages (THP & Explicit `hugetlbfs`)

Large embeddings, CPU KV caches, and staging buffers incur heavy TLB miss
overhead with 4 KiB pages.

* **Transparent Huge Pages (THP):** Support opt-in `madvise(MADV_HUGEPAGE)` on
  2 MiB-aligned huge segments and large runs, plus `MADV_NOHUGEPAGE` mode to
  control memory bloat on latency-sensitive small heaps.
* **Explicit Huge Pages (2 MiB / 1 GiB):** Optional `MAP_HUGETLB` backend for
  static model weights and KV offload pools.
* **Alignment guarantees:** Preserve cache-line (64 B), AVX-512 (64 B),
  DMA/page (4 KiB), DirectIO (4 KiB / 512 B), and SIMD/GPU-vector alignments
  (128 B / 256 B / 512 B) and 2 MiB huge-page alignment cleanly without
  excessive address-space over-reservation (currently `align >= 4 MiB`
  over-reserves `align` bytes of VA).

### 2.4 Memory Reclamation, Idle Decay & OOM Resilience

Bursty AI traffic (batch spikes, long-context requests, RAG re-indexing) causes
sawtooth RSS curves that trigger container/cgroups OOM kills if memory stays
retained.

* **Optional background purge thread:** Today there is no background thread;
  idle processes keep pooled segments (up to `64 MiB + 25%` of in-use segments)
  and up to 256 MiB of huge cache until the next allocator call or explicit
  `purge()` ([`LIMITS.md`](LIMITS.md)).
* **cgroup / container memory pressure awareness:**
  * Read Linux cgroup v1/v2 `memory.max`, `memory.high`, and `memory.current`.
  * Register pressure callbacks / PSI (`memory.pressure`) listeners to trigger
    graduated cache flushing (tcache → transfer cache → huge cache → segment
    pool → partial-segment `MADV_DONTNEED`).
* **Soft & hard memory caps (budgets):** Allow configuring per-pool or global
  host limits with deterministic behavior: `try_alloc` returns `Err(OutOfMemory)`
  instead of crashing the process; trigger user-supplied eviction callbacks
  (e.g., evict cold KV cache or LRU embeddings) before failing.
* **OOM headroom / emergency reserve:** Optional pre-allocated reserve released
  only during OOM handling so telemetry, graceful drain, and logging succeed.
* **Graceful `dealloc` reclamation on Linux:** Support `MADV_FREE` vs
  `MADV_DONTNEED` policy (fast lazy reclaim vs immediate RSS drop).

### 2.5 C/C++ Interop, Python & Ecosystem Compatibility

Real AI stacks mix Rust with C/C++/CUDA libraries (`libtorch`, `llama.cpp`,
`onnxruntime`, `libcudart`, `NCCL`, `RocksDB`, `Arrow`, Python C extensions).

* **Optional C ABI export feature:** Feature-gated `malloc`, `calloc`,
  `realloc`, `free`, `posix_memalign`, `aligned_alloc`, `malloc_usable_size`
  (today `fslabsallocator` does **not** replace C `malloc`; see
  [`LIMITS.md`](LIMITS.md)).
* **Sub-allocator / custom arena API:** Explicit arena handles (`ArenaId`),
  scoped bump/resettable arenas (for per-request/per-step scratch), and
  custom extent hooks (equivalent to `arena.<i>.extent_hooks` /
  `MALLOCX_ARENA`) so frameworks can back arenas with `mmap` files, shm,
  hugetlbfs, or pinned memory.
* **`LD_PRELOAD`able cdylib target:** Optional standalone `.so` so Python/C++
  AI processes can adopt and benchmark `fslabsallocator` without recompiling.
* **Cross-platform native VM backends:** Replace the non-Unix system-allocator
  fallback with native `VirtualAlloc`/`VirtualFree` (`MEM_RESET`/`MEM_DECOMMIT`)
  on Windows and tested macOS/ARM64 (Apple Silicon unified memory) support.

### 2.6 File-Backed, Shared & Cold-Start Memory

* **`mmap` / weight-loading pools:** Managed read-only / copy-on-write regions
  for `safetensors`, GGUF, checkpoint streaming, and shared-memory multi-worker
  model loading (avoiding duplicate copies per worker process).
* **Cross-process IPC shared memory:** `shm_open` / `memfd_create` backed
  pools with safe reference counting for multi-process serving (e.g., separate
  API gateway, tokenizer, and engine worker processes).
* **`mlock` / `munlock` support:** Pin critical hot-path host buffers against
  swapping on memory-constrained nodes.

### 2.7 Runtime Configuration

* Replace compile-time-only constants (arena count, decay time, huge-cache cap,
  tcache limits, THP mode, purge mode) with an optional typed Rust config builder
  **and** optional env-var parsing (e.g., `FSLABS_CONF`), keeping zero-config
  defaults intact.

---

## 3. Tier 2: Host ↔ GPU Boundary Memory Requirements

Host↔GPU transfers often dominate latency for decode, RAG ingestion,
embedding streaming, and CPU-offloaded MoE/KV layers.

### 3.1 Pinned (Page-Locked) Host Memory Pool

Pageable host memory forces the CUDA driver to perform an extra hidden CPU copy
into an internal staging buffer on every `cudaMemcpyAsync`.

* **Pooled pinned allocator:** Backed by `cudaHostAlloc` / `cuMemHostAlloc`
  (or `cudaHostRegister` for existing `fslabsallocator` huge buffers).
* **Why pooling is mandatory:** `cuMemHostAlloc` and `cudaHostRegister` invoke
  expensive kernel page-pinning syscalls; allocating/freeing pinned buffers per
  request destroys throughput.
* **Registration flags:**
  * `Default` (page-locked H2D/D2H async DMA)
  * `Portable` (accessible from all CUDA contexts / multiple GPUs)
  * `Mapped` (zero-copy GPU access over PCIe/NVLink; `cuMemHostGetDevicePointer`)
  * `WriteCombined` (uncached WC memory for fast CPU→GPU streaming writes; warn
    or guard against slow CPU reads)
* **NUMA & PCIe affinity:** Pin host pages strictly on the NUMA node attached
  to the target GPU to avoid cross-socket PCIe traffic.
* **Pinning budget & pressure:** Cap total pinned bytes (over-pinning starves
  the OS page cache and triggers OOM kills). Support unpinning/evicting idle
  pinned slabs on memory pressure.
* **Stream-ordered release:** Pinned staging buffers MUST NOT be recycled or
  unpinned until the H2D/D2H copy on the associated CUDA stream completes
  (event-tracked reuse).

### 3.2 Unified / Managed Memory (UVM / HMM / Grace-Hopper)

* **Managed allocator backend:** `cudaMallocManaged` with configurable
  attachment (`Global`, `Host`, `Single`).
* **Data movement & residency hints:** Expose `prefetch_async(stream)`,
  `mem_advise` (`SetReadMostly`, `SetPreferredLocation`, `SetAccessedBy`),
  and range-granularity hints so CPU-offloaded KV/weights don't thrash pages
  over PCIe.
* **Coherent unified platforms (Apple Silicon / AMD MI300A / Grace Hopper):**
  Detect hardware-coherent shared memory and skip redundant staging copies
  while keeping alignment and lifecycle contracts uniform.

### 3.3 Storage & Network Direct DMA (GPUDirect / RDMA / io_uring)

* **Page- & DMA-aligned host pools** (4 KiB / 64 KiB / 2 MiB aligned) compatible
  with:
  * **io_uring** registered buffers (`IORING_REGISTER_BUFFERS`)
  * **GPUDirect Storage (cuFile)** direct NVMe ↔ VRAM checkpoint/KV loads
  * **RDMA / InfiniBand / RoCE / NCCL** registered memory regions (`ibv_reg_mr`
    with cached MR keys keyed by region)
* **Immutability while in-flight:** Never `munmap`, `madvise(MADV_DONTNEED)`,
  or shrink a region while DMA/RDMA/async-IO registrations are active.

---

## 4. Tier 3: GPU (Device / VRAM) Memory Requirements

This is the largest missing component in `fslabsallocator` today. VRAM is
10–100x scarcer than host RAM, far more expensive to allocate/free via driver
calls, and bound by asynchronous execution order.

### 4.1 Out-of-Band Metadata & Device Addressing

* **Zero dereferencing of device pointers from CPU:** All block headers, free
  lists, split/coalesce trees, stream tags, and stats live exclusively in host
  RAM (allocated from Tier 1 `fslabsallocator-core`).
* **Fast lookup structure:** Per-device slab/pool table + radix/B-tree mapping
  `(device_id, device_ptr)` → `BlockMeta` in `O(1)`/`O(log n)` without holding
  a global lock.
* **Device pointer alignment:** Default minimum alignment of **256 bytes**
  (CUDA hardware/cublas/cutlass requirement; 512 bytes recommended for some
  Tensor Core / FP8 / TMA kernels), plus support for explicit alignments up to
  2 MiB / 64 KiB (required for VMM granularity and NCCL).

### 4.2 Stream-Ordered Allocation & Recycling (Critical Correctness)

Unlike CPU code, GPU kernels execute **asynchronously** relative to the host
call that launched them. Calling `free(ptr)` on the CPU while a kernel on
stream `S` is still reading `ptr` causes **silent memory corruption**.

* **Stream-tagged ownership:** Every allocation records its `creator_stream`
  and any additional streams registered via `record_stream(ptr, stream)`.
* **Safe reuse rules:**
  1. Same-stream reuse is immediately safe in program order (CUDA guarantees
     FIFO execution within a stream).
  2. Cross-stream reuse is **forbidden** until every recorded stream has
     completed past the `free` point (tracked via lightweight pooled
     `cudaEvent_t` fences or `cuStreamGetValue` / driver stream-ordered pools).
  3. On `free(ptr)` while events are still pending, move the block to a
     *deferred-free* / *pending-event* queue instead of calling the driver.
* **Multi-stream contention isolation:** Per-stream free lists (or fast-path
  buckets) to avoid cross-stream false dependencies and excessive event syncs.
* **Interoperability with `cudaMallocAsync` / `cudaMemPool_t`:** Support
  wrapping or delegating to native CUDA stream-ordered memory pools where
  available (CUDA 11.2+) alongside a custom caching/VMM pool for platforms or
  policies that need finer control.
* **Stream synchronization hygiene:** Never call `cudaDeviceSynchronize()` on
  the hot path. Use lazy event polling (`cudaEventQuery`), falling back to
  blocking wait only under true OOM pressure before failing.

### 4.3 Virtual Memory Management (VMM) & Zero-Copy Defragmentation

Static `cudaMalloc` allocations cannot be shrunk, split across physical pages,
or grown in place. Under variable sequence lengths and dynamic batching, naive
caching allocators hit severe VRAM fragmentation (OOM even when total free VRAM
is high — e.g., 20 GiB free across scattered holes, unable to allocate 2 GiB).

* **Driver VMM backend (`cuMemCreate` / `cuMemReserveAddress` / `cuMemMap` /
  `cuMemSetAccess`):**
  * Reserve large virtual address ranges up front (cheap VA space).
  * Back them dynamically with physical allocation handles at device
    granularity (typically 2 MiB; query via
    `cuMemGetAllocationGranularity`).
  * **Grow tensors in place** by mapping additional physical chunks onto the
    tail VA (GPU equivalent of `mremap`).
  * **Shrink / release unused physical chunks** without invalidating base VA.
  * **Defragment without copying** (or via minimal physical remapping) by
    remapping physical handles to form contiguous virtual ranges when a large
    contiguous allocation fails.
  * **Expandable segments** (same concept as PyTorch's
    `PYTORCH_CUDA_ALLOC_CONF=expandable_segments:True`) to eliminate
    segment-size fragmentation spikes.
* **Coherent fallback:** Fall back to block-splitting/coalescing caching pools
  (`cuMemAlloc`) on older drivers or hardware without VMM support.

### 4.4 Dual-Pool & Size-Class Design for AI Tensor Patterns

GPU allocations follow a bimodal distribution: many small/medium tensors
(metadata, norms, biases, tiny workspaces) and a few huge blocks (weights,
activations, KV caches, optimizer states).

* **Small pool** (e.g., `<= 1 MiB`): Size-classed slabs carved from larger
  device chunks (2–20 MiB), rounded with bounded internal waste (≤12.5–25%).
* **Large pool** (e.g., `> 1 MiB`): Coalescing best-fit / segregated free-tree
  (red-black / B-tree ordered by `(size, addr)`) inside expandable VMM
  segments.
* **Block splitting & coalescing:** Split oversized free blocks on allocation;
  immediately coalesce adjacent free blocks on free (within the same segment
  and compatible stream state) to prevent checkerboard fragmentation.
* **Dedicated huge allocations** (e.g., model weights, static KV slabs): Option
  to isolate long-lived allocations in a **persistent/static pool** so they
  never sit adjacent to short-lived activations (eliminates permanent pinning
  of mixed segments).
* **Lifetime-hinted allocation classes:** Allow callers to tag allocations as
  `Static` (weights), `Epoch/Request` (KV/activations), `Transient` (matmul
  workspace), or `Comm` (NCCL/all-reduce buffers).

### 4.5 AI-Specific Specialized GPU Pools

* **Paged KV-cache allocator (for LLM serving):**
  * Fixed-size block pool (e.g., 16/32/64/128 tokens per block) across layers.
  * `O(1)` alloc/free with reference counting for **prefix caching** /
    **copy-on-write** (beam search, shared system prompts, parallel sampling).
  * Swap-out / swap-in hooks connecting directly to Tier 1/2 pinned host
    pools for preemption under load.
  * Zero-fragmentation guarantee across variable sequence lengths.
* **Workspace / scratchpad pools:**
  * Per-stream transient buffers for cuBLAS, cuDNN, FlashAttention, and Triton
    kernels, reclaimed at kernel/step boundary with no fragmentation.
* **CUDA Graph compatible pools:**
  * Support capturing allocations into `cudaGraph_t` with **fixed virtual
    addresses** across replays (`cudaMemPoolSetAttribute` / dedicated
    graph-private pools).
  * Guarantee that graph-owned memory is never coalesced into, released from,
    or relocated away from the graph while the graph handle is alive.
* **Static-shape activation / checkpointing planner hook:**
  * Accept offline memory schedules (interval coloring / bump offsets) so
    compiled models (TensorRT/XLA/Inductor-style graphs) run inside one
    pre-reserved contiguous slab with zero runtime fragmentation.

### 4.6 Multi-GPU, Peer Access & Collectives

* **Per-device isolation:** Independent allocator instances and locks per
  `device_id`; zero cross-device lock contention.
* **Multi-GPU context safety:** Handle device switching cleanly (store device ID
  explicitly; never assume current thread-local CUDA context matches the
  pointer's device).
* **Peer-to-peer (P2P) access control:** Manage `cuMemSetAccess` /
  `cudaDeviceEnablePeerAccess` permissions across NVLink/PCIe topologies.
* **CUDA IPC / Fabric handles for sharing:**
  * Export/import device allocations across processes (`cuMemExportToShareableHandle`
    for VMM, `cudaIpcGetMemHandle` for legacy, `CU_MEM_HANDLE_TYPE_FABRIC` for
    multi-node NVLink/GB200 fabric).
  * Essential for tensor-parallel / pipeline-parallel multi-process inference
    and RL weight-sync (training → inference).
* **Collective-safe buffers (NCCL / RCCL):** Support symmetric/aligned
  allocations registered with collectives (e.g., NVLink-sharp / multicast /
  `ncclMemAlloc` compatibility hooks) and guaranteed address stability for
  registered communication buffers.

### 4.7 GPU OOM Handling, Defragmentation & Recovery Ladder

When a GPU allocation cannot be satisfied immediately, execute a deterministic
recovery ladder before returning `Err(OutOfMemory)`:

1. Poll all pending deferred-free events (`cudaEventQuery`) and reclaim newly
   completed blocks.
2. Coalesce newly freed blocks and retry.
3. Run a **local stream sync** (not global, unless permitted) on streams holding
   deferred frees and retry.
4. Flush unused cached segments back to the driver (`empty_cache` / unmap free
   VMM chunks) so driver/other pools can satisfy the request.
5. Attempt **VMM defragmentation** (remap free physical chunks into a
   contiguous VA range).
6. Invoke user-registered **eviction callback** (e.g., evict cold prefix-cache
   KV blocks, swap layers to Tier 2 pinned host RAM, or flush framework caches).
7. Return a structured `OomError` containing `requested`, `align`, `device_id`,
   `stream_id`, `free_driver_bytes`, `reserved_bytes`, `allocated_bytes`, and
   `largest_free_block` (so the runtime can shed load or log actionable diagnostics).

### 4.8 Multi-Backend Portability (Beyond NVIDIA CUDA)

Keep the core GPU pool logic (`src/gpu/` — interval trees, stream-event state
machine, lifetime pools, KV-block table, telemetry, OOM ladder) strictly
**backend-agnostic** behind a trait (`DeviceMemoryBackend`), so backends plug in
cleanly:

| Backend | Key Primitives | Notes |
|---|---|---|
| **CUDA (NVIDIA)** | `cuMem*` VMM, `cudaMallocAsync`, `cudaHostAlloc`, `cudaEvent*`, IPC/Fabric | Primary target |
| **ROCm / HIP (AMD)** | `hipMallocAsync`, `hipHostMalloc`, `hipMem*` VMM, MI300A unified | Near-1:1 trait mapping with CUDA |
| **Metal (Apple Silicon)** | `MTLBuffer` / `MTLHeap`, unified zero-copy shared memory | Critical for local macOS inference |
| **Vulkan / WebGPU / SYCL / XPU** | `VkDeviceMemory` / sub-allocation slabs, Intel `zeMemAllocDevice` | Optional future backends |
| **CPU Mock Backend** | Host `mmap` + simulated async event queue | Enables CI fuzzing, TSan, Valgrind, and deterministic tests **with no GPU required** |

The **CPU Mock Backend** is mandatory: it lets the stream-ordered lifetime
state machine, coalescing, KV refcounting, and OOM ladder be fuzz-tested in CI
on standard CPU runners.

---

## 5. Cross-Cutting Requirements (Both CPU & GPU)

### 5.1 Observability, Telemetry & Profiling

Today `fslabsallocator_ctl::snapshot()` returns global host totals while taking
all 53 class + 16 arena locks ([`LIMITS.md`](LIMITS.md)). AI operators need
richer, lock-free-friendly visibility across every tier:

* **Per-tier & per-device stats** (lock-free atomic snapshots where possible):
  * `allocated_bytes`, `active_bytes` (backing pages), `reserved_bytes` (driver/OS mapped)
  * `peak_allocated_bytes`, `peak_reserved_bytes` (with `reset_peak()` for per-benchmark/per-request watermarks)
  * `fragmentation_ratio` = `1 - (largest_free_block / total_free_bytes)` and `reserved / allocated`
  * `num_allocs`, `num_frees`, `num_retries`, `num_ooms`, `num_driver_syncs`, `num_cache_hits`, `num_cache_misses`
  * **Pinned bytes** and **pending deferred-free bytes** (memory awaiting GPU events)
  * **Latency histograms** (p50 / p99 / p99.9) for hot-path alloc/free and slow-path driver calls
* **Allocation-site / lifetime attribution (profiling mode):**
  * Optional feature-gated tracking with stack traces / caller tags / tensor IDs
    (model layer, request ID, tenant ID) — filling the `jeprof`/heap-profiling
    gap noted in [`LIMITS.md`](LIMITS.md).
  * Snapshot dump compatible with Prometheus/OpenTelemetry metrics and flamegraph/memory-timeline visualizers (like PyTorch's `memory_snapshot` JSON).
* **Split-second overhead budget:** Monitoring reads MUST NOT stall inference
  decode loops (avoid taking all arena/class locks on every scrape).

### 5.2 Multi-Tenancy, Quotas & Fairness

Multi-model and multi-tenant inference servers share both host RAM and VRAM.

* **Named pools / quotas:** Hard and soft byte limits per tenant, model, or
  request group (`PoolBudget { soft_limit, hard_limit, device_id }`).
* **Fault isolation:** One tenant's memory spike MUST hit its own quota (and
  trigger load shedding or eviction) without starving or OOM-killing other
  tenants sharing the same GPU or host node.
* **Reservation guarantees:** Guaranteed minimum headroom for critical system
  tasks (health checks, tokenizer control plane, active decode slots).

### 5.3 Debugging, Hardening & Safety

Today `fslabsallocator` has no guard pages, double-free detection, or invalid-free
detection ([`LIMITS.md`](LIMITS.md)). For AI development and production safety:

* **Debug / sanitizer feature mode** (zero cost when disabled):
  * Canary bytes / redzones around allocations for buffer-overrun detection.
  * Guard pages (`PROT_NONE`) between large/huge host allocations.
  * Poison/junk filling on alloc (`0xAA`) and free (`0xDD`) to catch
    use-after-free and uninitialized reads.
  * Double-free and foreign-pointer detection via metadata validation.
  * **GPU stream-safety verifier:** Detect use-after-free across streams,
    missing `record_stream`, and leaked allocations on process/context teardown.
* **Hardening options (production):**
  * Optional free-list pointer obfuscation (safe-linking) for untrusted-input
    services (e.g., public LLM APIs parsing arbitrary prompts/images/files).
  * Zero-on-free option for multi-tenant sensitive data (preventing cross-tenant
    prompt/KV/embedding leakage in both host RAM and GPU VRAM).
* **Zero panics / aborts on allocation failure:** Return null / `Err(OomError)`
  cleanly across every tier.
* **Clean teardown & `fork()` safety:**
  * Host: existing `pthread_atfork` lock ordering.
  * GPU: note that CUDA contexts are **not** fork-safe after initialization;
    document and guard against using device pools in forked children.

### 5.4 Determinism & Reproducibility

* **Deterministic replay mode:** Optional seeded/single-threaded allocation
  order for reproducing rare training NaNs, OOMs, or fragmentation bugs.
* **Allocation trace recording & replay:** Compact binary event log
  `(timestamp, thread, op, device, stream, size, align, ptr_id)` that can be
  replayed offline against candidate allocator policies and fragmentation tweaks.

### 5.5 Zero-Overhead Modularity & Feature Gating

A critical strength of `fslabsallocator` today is **zero C toolchain, no
`build.rs`, no `unsafe extern` symbols** for pure-Rust consumers. **Do not
break that.**

---

## 6. Proposed Workspace / Crate Architecture

Keep the existing host-only crates untouched in toolchain requirements, and layer
new capabilities as opt-in crates:

| Crate | Status | Responsibility | C / Driver Toolchain? |
|---|---|---|---|
| `fslabsallocator-core` | Exists | Pure-Rust host engine (`small`, `large`, `huge`, `segment`, `os`, `compat`). Add optional NUMA/THP/futex/config features behind `cfg`. | **No** (default) |
| `fslabsallocator` | Exists | `GlobalAlloc` / `Allocator` wrapper (`Fslabs`). | **No** |
| `fslabsallocator-ctl` | Exists | Typed stats, purge, tuning config, pressure hooks, peak/fragmentation metrics. | **No** |
| `fslabsallocator-global` | Exists | Drop-in `#[global_allocator]`. | **No** |
| `fslabsallocator-device` | **Proposed** | Backend-agnostic GPU allocator core: out-of-band metadata, stream-ordered state machine, VMM/coalescing pools, KV block pool, OOM ladder, quotas, **CPU mock backend**. | **No** |
| `fslabsallocator-cuda` | **Proposed** | CUDA driver/runtime backend (`cuMem*` VMM, `cudaMallocAsync`, `cudaHostAlloc` pinned, UVM, CUDA Graph pools, IPC/Fabric, event pool). Loaded via `dlopen` (`libcuda.so`) or feature-gated FFI so builds stay clean without CUDA toolkit. | Optional (`dlopen` default) |
| `fslabsallocator-rocm` | **Proposed** | ROCm/HIP backend implementing `fslabsallocator-device` traits. | Optional |
| `fslabsallocator-metal` | **Proposed** | Apple Silicon Metal unified-memory backend. | macOS only |
| `fslabsallocator-ffi` | **Proposed** | Optional C ABI (`malloc`/`free` cdylib + `fslabs_gpu_*` C API for Python/C++/PyTorch pluggable allocator hooks, e.g., `CUDAPluggableAllocator`). | C ABI export only |

---

## 7. Prioritized Implementation Roadmap

### Phase 1 — Production-Grade Host AI Allocator (CPU)

1. Runtime configuration builder (`FslabsConfig`) + optional `FSLABS_CONF` env var.
2. Adaptive spin→futex locks and scalable arena count (up to 128–256+).
3. `O(1)` / size-segregated large-run free structure (replace linear segment scan).
4. Optional background decay/purge thread + cgroup v2 memory-pressure hook.
5. Opt-in THP (`MADV_HUGEPAGE`) and `MADV_FREE` vs `MADV_DONTNEED` policy.
6. Improved `fslabsallocator-ctl` (lock-free atomic metrics, peak reset, fragmentation ratio, per-arena stats, histogram hooks).
7. Debug/sanitization feature (redzones, poison fill, double-free check, leak report).

### Phase 2 — Host ↔ GPU Boundary & Device Core (No GPU Hardware Required First)

1. Define `fslabsallocator-device` traits (`DeviceMemoryBackend`, `EventHandle`, `StreamId`, `AllocHint`, `OomError`).
2. Implement out-of-band metadata table, size-classed small pool, coalescing large pool, and deferred stream-ordered event recycler.
3. Implement deterministic **CPU Mock Backend** with fuzzing, TSan, and trace replay tests.
4. Implement **Paged KV-Cache Block Pool** (refcounted prefix sharing + swap hooks).
5. Implement host-pinned pool abstraction (NUMA-aware, budget-capped, event-tracked reuse).

### Phase 3 — CUDA Backend & Framework Integration

1. `fslabsallocator-cuda` using runtime `dlopen` of `libcuda.so` (zero hard link dependency when GPU absent).
2. `cuMemHostAlloc` / `cudaHostRegister` pinned pool + `cudaMallocManaged` + prefetch/advise helpers.
3. CUDA `cudaMallocAsync` / `cudaMemPool_t` wrapper **and** custom VMM (`cuMemCreate`/`cuMemMap`) expandable-segment backend.
4. CUDA Graph-compatible fixed-VA private pools.
5. OOM recovery ladder + eviction callbacks.
6. `fslabsallocator-ffi` exposing PyTorch `CUDAPluggableAllocator`-compatible C symbols and optional `malloc`/`free` cdylib.

### Phase 4 — Multi-GPU, Distributed & Multi-Vendor

1. Multi-GPU topology discovery (PCIe/NVLink/NUMA affinity map) + P2P `cuMemSetAccess`.
2. CUDA IPC & NVLink Fabric handle export/import.
3. NCCL / GPUDirect Storage / RDMA-registered DMA buffer pools.
4. ROCm/HIP and Apple Silicon Metal backends.
5. Multi-tenant hard/soft quotas + optional zero-on-free tenant isolation.

---

## 8. Acceptance Criteria & Benchmark Suite

Every phase should be validated against concrete AI-representative workloads
(extending `tools/limits/` and `tools/direct-bench/`):

### CPU (Host) Benchmarks

* **Tokenizer & JSON/gRPC burst:** 1–256 threads, skewed small sizes (16 B–4 KiB), p50/p99/p99.9 latency.
* **Cross-thread serving pipeline:** Producer→consumer with varying batch sizes, thread counts, and burstiness.
* **Vector/RAG index churn:** Mixed 64 KiB–64 MiB blocks on 64–256 GiB virtual heaps.
* **Sawtooth burst + cgroup limit:** Repeated 10x traffic spikes under hard cgroup v2 `memory.max` with zero OOM kills.
* **Multi-socket NUMA bandwidth:** Local vs remote read bandwidth on dual-socket servers (≥90% local-node placement).

### Host ↔ GPU Boundary Benchmarks

* **Async H2D/D2H throughput:** Pooled pinned vs pageable vs raw `cudaHostAlloc` (GiB/s & p99 latency).
* **CPU-offloaded KV/MoE streaming:** Sustained overlapping compute + copy with zero page-pinning stalls.

### GPU (Device / VRAM) Benchmarks

* **LLM serving simulation (variable sequence length):** Fragmentation ratio (`reserved / peak_allocated`), OOM rate, and TTFT/TPOT latency jitter vs `cudaMallocAsync` and PyTorch caching allocator.
* **Paged KV-cache churn:** Prefix hit/miss + beam-search copy-on-write refcount throughput.
* **Training step trace replay:** Replay real Transformer forward/backward/optimizer allocation traces; measure peak VRAM, driver calls, sync count, and step overhead (`<1%` allocator CPU overhead).
* **CUDA Graph capture/replay:** Fixed-VA stability across thousands of graph replays with dynamic external batching.
* **Multi-stream stress:** Concurrent compute + comms + H2D/D2H streams under simulated and real GPU execution with **zero** cross-stream data races (verified via compute-sanitizer / CPU mock verifier).

---

## 9. Related Documentation

* [`ARCHITECTURE.md`](ARCHITECTURE.md) — how the current host engine works
* [`LIMITS.md`](LIMITS.md) — measured performance and limits vs `tikv-jemallocator`
* [`MIGRATING.md`](MIGRATING.md) — moving from `tikv-jemallocator`
* [`TESTING.md`](TESTING.md) — existing test suites and benchmark harnesses
* [`REGRESSION_REPORT.md`](REGRESSION_REPORT.md) — regression campaign results
