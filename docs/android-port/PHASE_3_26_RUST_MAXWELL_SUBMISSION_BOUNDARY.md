# Phase 3.26 — Rust semantic Maxwell draw-submission boundary

## Purpose

Phase 3.25 added a persistent, authenticated Rust-owned NSP title process and bounded AArch64 CPU slices. It did not connect guest execution to a working game renderer. The next safe integration point is the boundary between the existing Maxwell guest-draw recorder and Vulkan resource acquisition.

The live C++ draw recorder already serializes each validated draw into a versioned flat batch and calls Rust before it acquires guest-buffer leases, resolves pipelines, or records Vulkan commands. Phase 3.26 makes that Rust call authoritative for the semantic contents of the batch rather than checking only the packet envelope.

## What changed

- The Rust validator now accepts only the known validated-draw opcode and exact version-1 header/payload layouts.
- Packet payloads must be contiguous, ordered, non-overlapping, and consume the complete batch. Unknown opcodes, gaps, aliased payload ranges, and trailing data are rejected.
- Draw metadata is checked for valid subchannel/topology, nonzero element counts, bounded binding/attribute counts, and legal draw flags.
- Vertex bindings are checked for unique buffer IDs, valid strides and extents, legal flags, and non-overflowing guest GPU ranges.
- Vertex attributes are checked for unique attribute indices, an existing binding, supported backend-format IDs, valid numeric types and byte widths, and in-stride/in-range fetch offsets.
- Indexed draws are checked for legal 8/16/32-bit index widths and exact index byte extent. Non-indexed draws have their minimum vertex fetch extent recomputed independently.
- The existing generic batch C ABI now zero-initializes its output report on failure. The new semantic C ABI does the same.
- The live guest draw recorder calls the semantic validator before resource acquisition, pipeline resolution, or Vulkan command recording.
- Rust core startup self-check now includes the graphics-batch ABI/layout check.

## Safety and performance properties

Validation uses bounded, fixed-size stack arrays and unaligned reads from the caller-owned byte batch. It does not allocate, retain pointers, touch Vulkan handles, or copy guest memory. The existing 16 MiB batch cap, 65,536-packet cap, and C++ 1,024-draw cap remain in effect. Invalid descriptors fail before GPU buffer leases are acquired or command buffers are modified.

The validator rechecks the non-indexed vertex range itself. For indexed draws, the C++ Maxwell decoder and guest-memory validator remain responsible for interpreting the index data and computing the highest referenced vertex; Rust verifies the serialized descriptor’s index extent and that every claimed resource range is internally safe.

## Explicitly not completed

This phase does not connect the persistent title session to NVN command submission, implement the full Maxwell/NVN pipeline/shader/texture/render-target translation path, or prove presentation of game frames. It also does not replace the C++ Vulkan queue/command-buffer/presentation owner. The next integration step must preserve those ownership boundaries while connecting authenticated process GPU work to the live draw stream and fence lifetime.

## Validation required

CI must run the host Rust unit/integration suite, ARM64 Rust static-library build, Android C++/JNI link, and complete debug APK assembly. A physical Nothing Phone 3a run is still required for validation of real guest draws, swapchain presentation, memory pressure, and sustained thermals.
