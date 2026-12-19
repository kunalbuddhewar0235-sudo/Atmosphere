# Phase 2.29 — Rust-owned NCA section integrity verification

Rust now owns the structural policy and verification loop for the contiguous
NCA `HierarchicalSha256Hash` section format. The migration includes bounded
filesystem-header validation, sector-to-byte range checks, checked arithmetic,
hash/data region validation, block-count reconciliation, master-hash checking,
per-block digest checking, mismatch indexing, and stable error mapping.

The Android storage adapter remains responsible for supplying complete reads
at absolute NCA-entry offsets. AES-CTR mode is accepted only when the supplied
callback promises plaintext reads, preserving decrypt-before-hash layering.
The existing Atmosphère/libvapours SHA-256 generator remains the hashing
primitive behind the shared C ABI backend; no crypto implementation or new
dependency is introduced.

Memory use is explicitly bounded by the existing format policy: the hash
region and block size are each limited to at most 1 MiB. The verifier uses
fallible reservations and publishes verified section ranges only after all
required blocks pass. C++ remains a thin compatibility adapter.

The implementation continues to reject unsupported storage transforms,
non-hierarchical hash formats, invalid block sizes, malformed/overlapping
regions, and out-of-bounds section ranges. It does not add support for
AES-XTS, AES-CTR-Ex, sparse, compressed, patch, SHA3, or
HierarchicalIntegrityHash layouts.

Validation is required through Rust host tests, the complete C++ regression
suite, Android unit tests, lint, and the ARM64 APK build. Full device testing
remains deferred until application completion.
