# Peanuts graphics core (Rust)

This crate is the Rust foundation linked into the existing Android ARM64 native
library. It does not replace the Kotlin Android shell, JNI boundary, C++ Vulkan
renderer, Dynarmic CPU backend, or Horizon services.

## Memory module

The first production-oriented module is `memory`, a dependency-free Vulkan
allocation budget and LRU eviction planner. Its default policy is a **1.3 GiB
hard cap** with an **80% soft-pressure threshold**.

The manager tracks allocation IDs, byte sizes, last-use submission serials,
LRU recency, and pins. It returns an eviction plan but never destroys Vulkan
objects. The C++ Vulkan owner must confirm that a resource has no outstanding
lease and that its last submission has completed, destroy the Vulkan resource,
and then commit the eviction. A stale plan cannot evict an allocation that has
since been pinned or submitted again.

The C ABI is declared in
`app/src/main/cpp/peanuts_vram_memory_ffi.h`. A caller can request a trim plan
for Android memory-pressure handling through `peanuts_vram_manager_plan_trim`.
The current module supplies the policy and ABI; wiring the plan into all
Vulkan allocations and Android lifecycle callbacks is a separate integration
step and is not claimed complete yet.

## Host tests

```sh
cargo test --manifest-path rust/peanuts-graphics-core/Cargo.toml --locked
```

## Android ARM64 build

With the Android NDK and cargo-ndk available, from the crate directory:

```sh
cargo ndk -t arm64-v8a --platform 28 build --release --locked
```
