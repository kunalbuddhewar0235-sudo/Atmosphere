# Peanuts graphics core (Rust)

This crate is the Rust foundation linked into the existing Android ARM64 native
library. It does not replace the Kotlin Android shell, JNI boundary, C++ Vulkan
renderer, Dynarmic CPU backend, or Horizon services.

## Memory module

The `memory` module is a dependency-free allocation budget and LRU eviction
planner. Its default policy is a **1.3 GiB hard cap** with an **80% soft-pressure
threshold**. When a new allocation pushes usage above that threshold, the
planner tries to reclaim the least-recently-used safe allocations back toward
the soft watermark, including when the incoming request crosses the hard cap.

The manager tracks allocation IDs, actual backing-allocation byte sizes,
last-use submission serials, LRU recency, and pins. It returns an eviction plan
but never destroys Vulkan objects. The C++ Vulkan owner verifies that an entry
has no external lease and its last GPU submission has completed, destroys the
Vulkan resource, and only then commits the eviction. A stale plan cannot evict
an allocation that has since been pinned or submitted again.

The shared budget is connected to the existing guest-buffer cache and to
Vulkan image/buffer resources adopted through `VulkanDeviceResourceManager`.
Android `onTrimMemory` requests a safe cache trim through the same manager;
partial reclamation is reported even when pinned or in-flight resources prevent
the requested target. JNI emits a `PeanutRustCore` log entry for device-side
trim diagnostics.

Guest-buffer uploads prefer a compatible `DEVICE_LOCAL | HOST_VISIBLE`
memory type, then use a host-visible fallback. Non-coherent mappings are flushed
before GPU use. This is still a direct-mapped per-buffer upload path: a shared
suballocated ring buffer is **not** implemented yet. Nor is every standalone
Vulkan allocation in every diagnostic/probe path accounted by the shared
manager. The 1.3 GiB policy is therefore a budget for the integrated resources,
not a hard guarantee on total process GPU memory or Android process RSS.

The C ABI is declared in
`app/src/main/cpp/peanuts_vram_memory_ffi.h`.

## Host tests

```sh
cargo test --manifest-path rust/peanuts-graphics-core/Cargo.toml --locked
```

## Android ARM64 build

With the Android NDK and cargo-ndk available, from the crate directory:

```sh
cargo ndk -t arm64-v8a --platform 28 build --release --locked
```


## Runtime policy engine

The `runtime_policy` module is the authoritative, allocation-free Rust
implementation of the advisory Android performance governor and guest-memory
budget calculation. Android remains responsible for collecting framework
samples; the policy does not change guest frame cadence, clocks, or resolution.
The C ABI exposes a packed governor decision and a versioned-layout
`PeanutsGuestMemoryBudgetFfi` result. JNI/Kotlin integration is deliberately
kept as a separate adapter step so the C++/Rust boundary can be validated
independently before replacing the existing Kotlin call paths.


## Graphics command-batch ABI

The `graphics_batch` module defines a version-1, flat frame-batch contract for
C++ producers and the Rust graphics runtime. A batch contains a fixed 24-byte
header, a contiguous table of 16-byte packet records, and opaque payload
ranges. The Rust entry point validates version, lengths, packet count, table
bounds, opcodes, flags, checked payload arithmetic, and the 16 MiB batch cap
before any consumer may interpret payload bytes.

The C++ producer owns the contiguous storage and calls the validator once per
batch; Rust retains no pointer. The live guest-pushbuffer submission path now
serializes each already-validated draw description, including the guest GPU
addresses, bounded vertex-binding extents, and vertex-attribute records, into
versioned payloads. Rust validates the complete batch envelope and all payload
ranges before C++ acquires guest-buffer leases or records Vulkan commands.

Rust does not yet interpret these draw payloads, translate Maxwell semantics or
shaders, create Vulkan objects, submit commands, or own Vulkan resources. The
existing C++ validator and Vulkan recorder remain authoritative for those steps.


## Vulkan submission lifecycle tracker

The submission_tracker module owns the device manager's submission serial state machine: prepare-before-submit reservations, queue-accept commit, cancelled serial gaps, exact per-fence completion, out-of-order completion tracking, and the contiguous completion watermark. It is exposed through a small C ABI and used by VulkanDeviceResourceManager.

C++ intentionally continues to own Vulkan handles and the shared_ptr leases that keep dependent objects alive. The Rust tracker decides when an exact submission is complete and when the contiguous watermark may advance; C++ then releases that submission's retained Vulkan owners and collects the guest buffer cache. vkDeviceWaitIdle is still called by C++ and is treated as the stronger proof that closes all accepted submission gaps. Moving this serial state machine does not transfer VkDevice calls or resource destruction to Rust.


## Vulkan resource metadata registry

The `resource_registry` module stores typed resource identities and immutable dependency edges for the C++ Vulkan lease layer. Resource IDs encode a slot and a non-wrapping generation; stale IDs are rejected after slot reuse. Registration is bounded to 65,536 live/allocated slots and 64 dependencies per resource. A dependency cannot be released while a registered dependant still references it, duplicate edges are rejected, and each new node may reference only existing nodes (so the graph cannot acquire cycles through this API).

The C++ `VulkanDeviceResourceManager` registers each adopted resource and its dependency IDs in Rust. The C++ `VulkanResourceObject` continues to retain the actual `shared_ptr` dependencies and owns every Vulkan handle. Its destructor destroys the Vulkan object first, retires the corresponding Rust metadata node, and only then lets the C++ dependency references fall away. Each lease shares the registry object so metadata remains available when an externally held lease outlives its manager.

The C ABI is declared in `app/src/main/cpp/peanuts_vulkan_resource_registry_ffi.h`; the C++ adapter is `app/src/main/cpp/peanuts_vulkan_resource_registry.h`. This is metadata/dependency validation only: Rust does not call Vulkan, own handles, submit work, or destroy resources.


## Rust-owned CNMT structural parser (Phase 2.24)

The bounded plaintext CNMT parser now lives in the `cnmt` Rust module. The
Android/C++ content pipeline calls it through the fixed-layout C ABI declared
in `app/src/main/cpp/peanuts_cnmt_ffi.h`. The C++ `CnmtReader` remains as a
compatibility adapter while its callers are migrated; it no longer owns the
CNMT parsing algorithm.

The Rust parser is allocation-free and enforces the existing 16 MiB file limit,
4,096-record limit, checked offset arithmetic, bounded extended-header and
record layout, and the trailing 32-byte digest boundary. Its caller-owned output
contract supports a sizing pass followed by an exact-capacity fill pass. A
capacity failure reports required counts without partially writing record
arrays. The parser reports the trailing digest as present but unverified; the
separate Rust/C++ digest-verification gate remains authoritative.

This is the first content-pipeline migration slice, not a completed Rust
rewrite. NCA cryptography, key-area unwrap, section decryption/integrity,
container readers, JNI/UI and Vulkan ownership have not been replaced by this
phase. Future migration steps should move one tested subsystem at a time and
retain the previous implementation only as a temporary adapter/reference until
the replacement is proven on host and Android ARM64.


## Rust-owned CNMT package catalog verifier (Phase 2.25)

The `cnmt_catalog` module now owns canonical content-ID filename generation
and reconciliation of CNMT content records against an enumerated NSP/PFS0 or
XCI secure-HFS0 NCA catalog. The C++ verifier remains a compatibility adapter
and supplies borrowed name descriptors plus the existing parsed record data.

The Rust verifier seeds one hash map from CNMT content IDs, so its lookup table
is bounded by the 4,096-record CNMT limit even when the package contains up to
65,536 entries. The package scan populates only requested IDs; unreferenced NCAs
never enter the map. It reserves capacity up front with fallible reservation,
stores no copied filename strings, and performs constant-time average lookups
after one metadata pass. Zero-sized package entries are
ignored; only canonical lowercase 32-hex-digit NCA names participate in a
match. It preserves the prior error ordering and partial matched-record count.

This phase is a metadata-only check. It does not read NCA payloads or replace
the explicit streaming SHA-256 content verifier.


## Rust-owned CNMT Patch extended-data validator (Phase 2.26)

The `cnmt_patch` module now owns the bounded structural validator for
PatchMetaExtendedData. It validates the six count fields, computes each
contiguous table extent with checked arithmetic, reconciles per-history and
per-delta subcounts with the aggregate header values, and requires the fragment
indicator array to consume the exact remainder of the supplied span.

The parser is allocation-free. It accepts no more than the existing 16 MiB
CNMT metadata bound, holds only scalar offsets/counters, and borrows the input
for one synchronous call. The stable C ABI returns a fixed 28-byte summary;
the existing C++ `CnmtPatchExtendedDataReader` interface is a compatibility
adapter and no longer contains the parser algorithm.

The validator intentionally does not interpret patch install actions,
history keys, content identities, or delta fragment payloads. These remain
opaque until their source-backed semantics are migrated separately.


## Rust-owned CNMT extended-header dispatcher (Phase 2.27)

The `cnmt_extended_header` module now owns the packaged-CNMT type dispatcher
and known fixed-header layouts for Application, Patch, AddOnContent, Delta and
SystemUpdate. It validates the outer CNMT layout against the already parsed
summary, checks the extended-header and record-table boundaries, validates
declared extended-data sizes, and handles SystemUpdate variation-table
versions 1 and 2. Patch metadata is delegated directly to the Rust-owned
`cnmt_patch` validator, without crossing back into C++.

Unknown content-meta types remain opaque rather than receiving guessed
schemas. Delta extended data also remains opaque after its declared size is
validated. The parser is allocation-free and uses borrowed byte slices,
checked offsets and fixed-layout input/output ABI structs. The C++ reader is
now a compatibility adapter that preserves its public result and partial
metadata-on-error behavior.

This phase does not interpret delta payloads, patch install actions, tickets,
rights, encrypted NCA sections or title launch semantics.


## Rust-first implementation and migration policy

New emulator functionality is implemented in Rust by default. Existing C++
subsystems are migrated incrementally: Rust becomes the owner of the actual
parsing, validation, state-machine or policy algorithm, while any C++ retained
at the boundary is limited to ABI translation and compatibility with existing
callers. A Rust wrapper that simply calls back into a C++ implementation does
not count as a completed migration.

Previously implemented code is also in scope for migration. Each subsystem is
audited for behavior, ownership, error contracts, concurrency and performance;
then moved behind a narrow, versioned C ABI with Rust unit tests and native
integration regressions. The old implementation is removed or reduced to an
adapter only after the Rust replacement passes the host-native regression
suite and the Android ARM64 compile/link gates.

Upstream Atmosphere, libvapours, Dynarmic and Android platform integration are
not bulk-translated merely to increase a Rust percentage. They are migrated
only where a self-contained boundary can be replaced without losing upstream
correctness, cryptographic guarantees, ABI compatibility or hardware-specific
behavior. Existing trusted cryptographic primitives remain the backend until a
separately validated Rust implementation is justified.

The migration order prioritizes the real game-loading path:
1. Container/package metadata and NCA main-header/section validation.
2. NCA key management, decryption, rights/ticket processing and content
   extraction.
3. Guest memory/address-space policy, mappings and synchronization.
4. Guest CPU process/thread lifecycle, scheduler and Horizon service IPC.
5. Vulkan resource lifetime, memory policy, command processing and submission.
6. Maxwell/NVN translation, shader compilation and game compatibility.

Each phase is delivered as a small reviewable change with Rust tests, C++
integration regressions, Android unit tests/lint and ARM64 APK build checks.
Full Nothing Phone 3a end-to-end testing remains a final integration gate after
the application path is complete; CI success alone is not evidence of Switch
game compatibility.

## Rust-owned NCA section integrity verifier (Phase 2.29)

The `nca_section_integrity` module now owns validation and verification for
contiguous NCA HierarchicalSha256Hash sections. Rust checks the filesystem
header mode, block geometry, section/region bounds and overlap, master digest,
and each data-block digest. Storage reads remain a callback and SHA-256 remains
provided by the existing libvapours primitive. The C++ verifier is a narrow
read-callback and ABI adapter. Unsupported transformed/sparse/compressed and
unimplemented hash/encryption layouts are rejected explicitly.

## Rust-owned NCA main-header parser (Phase 2.30)

The `nca_main_header` module owns structural parsing of the decrypted 0x400
byte NCA main header. It validates NCA0-NCA3 magic, distribution/content types,
content size, header-signature key generation, rights-ID presence, all four
filesystem sector ranges, the reserved header area and inter-section overlap.
It returns a fixed-width metadata structure and writes it only after complete
validation. NCA header decryption and Sign1 verification remain separate
security gates; a successful structural parse does not claim either has
succeeded. The C++ parser class is retained as a compatibility adapter.


## Rust-owned NCA prod.keys parser (Phase 2.31)

The `nca_prod_keys` module owns bounded parsing of the exact `header_key`
entry and selection of the requested application/ocean/system
`key_area_key` entry. It preserves the existing 1 MiB input cap, line trimming,
comment handling, header-key case sensitivity, key-area-name ASCII
case-insensitivity, duplicate detection, hexadecimal validation, key-index
and generation bounds, and error-code ordering.

The parser is allocation-free and decodes into fixed-size temporary key
buffers. The caller's entire output span is securely cleared before validation;
a key is copied out only after the complete selected entry validates. Secret
temporaries and caller-owned secret buffers are cleared with volatile stores.
The existing C++ parser classes are compatibility adapters only.

This phase does not derive keys from master keys, unwrap the NCA encrypted key
area, perform AES/XTS/CTR, resolve title keys or rights IDs, or decrypt content.
The existing AES and trusted cryptographic backend remain unchanged.


## Rust-owned PFS0/HFS0 archive readers (Phase 2.34)

The `package` module introduces a bounded random-access `ReadAt` contract,
an immutable-snapshot Unix `FileSource`, and in-memory test sources. NSP
PFS0 and XCI HFS0 metadata is parsed without materializing the package or
content entries. Entry views provide bounded random reads and chunk streaming.
The parsers reject unsafe/invalid UTF-8 names, duplicate names, out-of-range
data extents, overlapping file ranges, oversized metadata tables and unstable
sources.

HFS0 hash regions are verified incrementally with a dependency-free Rust
SHA-256 implementation and a bounded scratch buffer. The CNMT trailing-digest
verifier now uses the same Rust SHA-256 implementation rather than calling the
legacy C++ SHA backend.

The Rust XCI reader validates the CardHeader magic and supported root
partition location, checks the root HFS0 header digest, validates the allowed
root partition set, verifies declared root-partition hashes and parses the
secure HFS0 table. It returns bounded absolute content-entry views and verifies
the secure entries' declared hash prefixes. This is structural/hash inspection
only: retail RSA card-header signature verification, NCA header decryption,
rights/ticket processing, NCA filesystem extraction, executable loading and
game launch are not implemented by this phase.


## Rust-owned NCA section-integrity hashing (Phase 2.35)

The HierarchicalSha256Hash section verifier now computes the NCA master
hash and each data-block hash through the shared pure Rust SHA-256 module.
The previous C++ SHA-256 callback has been removed from this Rust verifier.
Storage reads remain a bounded callback because the backing source may be a
file, archive entry or decrypting stream; this change does not claim that the
NCA section itself is decrypted.

Host regression fixtures now verify a complete three-block section including
a partial final block, and reject a modified master digest and modified data
block. NCA header XTS decryption, AES-CTR storage reads, title/rights processing
and NCA executable extraction are still separate migration steps.


## Rust NCA AES foundation (Phase 2.36)

The Rust crypto module now provides AES-128 key-area block unwrap, arbitrary
byte-offset AES-CTR reads, and NCA2/NCA3 header-region XTS decryption. Header
decryption is transactional: the candidate 0xC00-byte plaintext is returned
only after the decrypted main header parses and each present section-header
SHA-256 digest matches. Key buffers and temporary AES block/counter material
are zeroized where owned by this module.

The module is covered by FIPS-197 AES-128 block decryption, CTR full-range and
unaligned-range known-answer tests, input-bound checks, and XTS tweak arithmetic
tests. It also includes a captured NCA3 header fixture that checks parsed
metadata and all present section-header hashes, plus a synthetic NCA2
compatibility vector that exercises the NCA2 repeated-zero section tweak rule.
The host suite passed 133 tests and the optimized host static-library build
completed after Cargo regenerated the dependency lockfile. Android ARM64
cross-compilation remains a separate validation gate for this phase.

This phase does not verify the NCA RSA Sign1 signature, decrypt NCA content
sections, resolve title/rights/ticket keys, or extract an executable. AES-CTR
and XTS are confidentiality transforms, not authentication; integrity checks
must remain in the data path before decrypted content is trusted.

## Rust NCA AES-CTR section source (Phase 2.37)

The NCA content-read layer now exposes a bounded `ReadAt` view over one
filesystem section. It translates section-relative requests to absolute
NCA-entry offsets before applying AES-CTR, including unaligned reads, without
materializing the complete section. It validates source stability, section
bounds, and the NCA 0x200-byte sector boundary. A constructor binds the reader
to an already validated main-header filesystem range and the corresponding
decrypted FS header's AES-CTR IV fields.

The AES-CTR upper IV parser validates the supported FS header version and
AES-CTR encryption type, then combines the little-endian Generation and
SecureValue fields into the 64-bit value consumed by the CTR implementation.
The host tests cover upper-IV decoding, invalid FS header modes, section
metadata construction, absolute-offset decryption, unaligned reads and bounds.

The reader is a decryption view only. It does not authenticate ciphertext,
implement sparse/compressed/patch filesystem transformations, or itself
verify the HierarchicalSha256Hash tree. Decrypted data must continue through
the Rust section-integrity verifier before it is trusted.

## Rust section-relative NCA integrity verification (Phase 2.38)

The NCA HierarchicalSha256Hash verifier now has a safe Rust entry point that
accepts a bounded section-relative ReadAt source. It maps the verifier's
absolute NCA offsets into that source while preserving the original C ABI
callback for the existing integration boundary. The same API accepts either
plain section bytes or a decrypting reader such as the Phase 2.37
NcaCtrSectionSource.

Host regressions cover successful verification through a section view,
short-source rejection, data-block digest mismatch, and a full encrypted NCA
section fixture that passes through AES-CTR decryption and then the Rust
master-hash/data-block verifier. The CTR source remains unauthenticated by
itself: the integrity verifier is the step that validates the resulting
plaintext against the FS-header master hash and per-block hash list.

## Rust NCA filesystem header and verified PFS0 data view (Phase 2.39)

A Rust parser now decodes the NCA filesystem header's format version, FS type,
hash type, encryption type, metadata-hash type, AES-CTR upper IV, hash block
size/count and the two regions used by the current contiguous
HierarchicalSha256Hash path. It detects patch, sparse and compression layer
metadata and rejects those transformations for this path instead of reading
them as plain contiguous data.

The public `verify_nca_section_and_open_pfs0` entry point parses the FS
header, validates the supported layout, invokes the Rust
HierarchicalSha256Hash verifier on the supplied section-relative ReadAt
source, and only then constructs `NcaVerifiedDataSource`. The lower-level
constructor and the integrity-result input are private, preventing callers
from fabricating a successful FFI result to mint a verified data view. Section
extent and source length are also checked before verification. The resulting
bounded source can be passed directly to `Pfs0Archive::parse`, so archive
metadata and entries can be inspected without copying the complete NCA
section.

Host fixtures verify successful hashes before PFS0 parsing, reject corrupted
data before exposing PFS0, and reject invalid section ranges and length
mismatches. This path is limited to PartitionFS, HierarchicalSha256Hash with
two layers, no metadata-hash layer, and no sparse/compression/patch transforms.
It does not implement RomFS, HierarchicalIntegrityHash, SHA3, AES-XTS or
AES-CTR-EX storage.


## Rust-owned guest thread-local region provider (Phase 3.19)

The guest-memory implementation now allocates native-layout 0x200-byte
thread-local regions from 4 KiB guest pages, packing eight slots per page.
Pages are selected top-down from a bounded guest runtime arena while skipping
existing mappings. Released slots are zeroed before reuse; an empty page is
unmapped and its committed-page accounting is returned. Generic protection,
permission locking and unmap operations reject allocator-owned pages so that
the TLR allocator remains the sole owner of their lifetime.

The process session implements the retryable thread-local-region provider
directly over its owned guest memory. Each address space receives a unique
identity and each destructive lifecycle transition advances a generation,
allowing the registry to distinguish a reused guest VA from the original
allocation. The provider maps bounded memory-budget failures to the explicit
thread-resource exhaustion result. The retry registry remains a separate
owner ledger: failed releases remain pending until a retry succeeds or the
entire address-space epoch is destroyed.

Host regressions cover eight-slot packing, allocation exhaustion, zero-on-free,
reuse, collision avoidance, protected allocator pages, invalid/double release,
real process-session allocation/release, distinct address-space identities,
and reset invalidation. This phase does not yet bind TLR allocation into the
guest CreateThread SVC transaction or provide a real guest TLS pointer through
the scheduler/CPU context. Android/device validation and full CI results must
be recorded before merge.


## Rust Ash Vulkan buffer-memory backend

The `ash_vulkan_memory` module provides the first concrete Rust implementation
of the `GpuMemoryBackend` contract. Given an already-created `ash::Device`,
the matching physical-device memory properties and `nonCoherentAtomSize`, it
creates a Vulkan buffer, queries its memory requirements, chooses a compatible
host-visible memory type, allocates and binds `VkDeviceMemory`, and keeps the
allocation persistently mapped. Memory selection prefers host-coherent and
device-local properties when available, with a host-visible fallback.

CPU copies are bounds-checked and serialized. Coherent memory needs no explicit
cache operation; non-coherent flush/invalidate operations align the offset and
end to `nonCoherentAtomSize`, clamp at the allocation boundary, and use
`VK_WHOLE_SIZE` when the range reaches the end. Backing destruction unmaps,
destroys the buffer, then frees its memory. If the manager is destroyed while a prepared or submitted workload still references a resource, it deliberately retains that backing rather than freeing memory that a GPU may still access; normal shutdown should collect all fences before dropping the manager. The crate uses Ash without its
dynamic loader feature: Android/Vulkan device creation and lifetime remain the
responsibility of the future Rust renderer bootstrap.

This backend currently allocates buffers only. It is not yet instantiated by
the Android NativeActivity or wired into the live render/descriptor/command
submission path. Image allocation, suballocation arenas, device-local staging
uploads, queue synchronization integration and physical Adreno 810 validation
remain outstanding. Host tests exercise memory-type choice and cache-range
arithmetic; they do not execute Vulkan.


## Android Vulkan device bootstrap

The Rust Android shell now creates a Vulkan instance and Android surface when NativeActivity delivers a native window. It selects an integrated-first physical device with graphics and compute queues plus surface presentation support, creates the logical device, and instantiates the Ash host-visible buffer-memory backend. The shell retains the native window and tears down the Vulkan surface and device on TerminateWindow. Swapchain creation, image allocation, command recording/submission, descriptor and pipeline integration, and physical Adreno 810 testing remain outstanding.


## Android Vulkan swapchain ownership

The Rust NativeActivity path now negotiates the Android surface capabilities, selects an 8-bit UNORM surface format (BGRA preferred), resolves the surface extent against the acquired window size, chooses a bounded image count and a supported composite-alpha mode, and uses FIFO presentation. It creates swapchain images and color image views, then recreates the swapchain on window resize after waiting for device idle. Once replacement creation succeeds, the old swapchain is retired and released immediately; when the replacement creation call itself fails, the old swapchain remains available. Failures during image/view setup leave no active swapchain and can be retried from a null old-swapchain handle. This stage does not yet record commands, clear or draw images, submit GPU work, or present frames.
