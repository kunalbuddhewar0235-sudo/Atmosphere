# Phase 3.25 — Persistent Android title-session integration

## Purpose

Expose the authenticated Rust title loader as a persistent, bounded session that the Android application can start, advance and stop. This closes the gap between verified NSP metadata/program loading and actual execution slices in the Rust AArch64 guest CPU.

## Rust ownership

- A process-local registry owns one active `AuthenticatedTitleRuntime` at a time.
- Session handles are opaque, non-zero, monotonic 64-bit identifiers. A stale or unknown handle is rejected.
- A creation reservation is acquired before package authentication or guest-memory allocation. Concurrent starts cannot temporarily allocate multiple 1 GiB guest address spaces.
- The Android SAF descriptor is duplicated by JNI and transferred to Rust. Rust closes the duplicate on every return path; Android retains and closes its original descriptor.
- The loader uses the staging metadata-NCA discovery path, verifies CNMT, reconciles the package catalog, authenticates Program NCA and NPDM, loads the NSO, and creates process-owned guest memory/thread state.
- Thread-creation entropy comes from `/dev/urandom`. The session fails closed when secure entropy is unavailable; there is no PRNG fallback.

## Bounded execution and cleanup

- Each JNI execution request is limited to 1,000,000 guest instructions. The Activity currently submits 100,000-instruction slices.
- One session is allowed at a time. The default guest memory budget in the Activity is 1 GiB.
- Stop is requested between CPU slices, so a currently-running synchronous slice is allowed to finish.
- Rust releases the process address space, thread/TLS and scheduler resources only through the runtime's terminal-safe `stop_and_release` operation. The opaque handle is removed only after that operation succeeds.
- A failed cleanup leaves the handle available for an explicit retry instead of discarding the only reference to live memory.

## Android integration

The current launcher Activity exposes Start and Stop controls beneath the package/key picker. Start accepts NSP/PFS0 only and requires the user's selected `prod.keys`. Temporary Java and JNI key buffers are cleared after loading. The Activity shows load errors, process state, CPU slice count and scheduler disposition.

## Scope limits

This is a CPU execution integration milestone, not a claim of full Switch-game compatibility:
- XCI metadata discovery exists in Phase 3.24, but the complete XCI Program-NCA catalog-to-session path is not yet wired.
- Vulkan game rendering/Maxwell-NVN submission is not connected to the title session.
- Full Horizon services, filesystem services, audio, controller input, shader translation coverage, decompression and unsupported NSO relocations remain incomplete.
- The existing Android Activity remains a Kotlin shell around the Rust runtime; this PR does not claim a fully Rust UI.

## Validation required

Before merge, run the exact-head workflow checks: complete Rust unit/integration suite, host static library, shader compatibility suite, ARM64 Rust core build, Rust NativeActivity build/export checks, complete Android debug APK assembly and APK JNI/manifest/ELF verification. Device validation is separate and must be reported separately from CI.
