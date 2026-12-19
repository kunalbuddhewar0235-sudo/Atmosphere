# Phase 2.28 — Rust-owned CNMT trailing-digest verification

Rust now owns CNMT digest input validation, the exact trailing 0x20-byte digest
boundary, constant-time comparison, temporary digest clearing, and stable
error mapping. The existing C++ verifier is retained only as a compatibility
adapter for current NCA metadata-reader call sites.

The hash primitive remains Atmosphère/libvapours Sha256Generator in a narrow
C ABI backend. Rust passes the original borrowed CNMT prefix directly; no
CNMT-sized copy or intermediate buffer is created. This avoids an unverified
cryptographic rewrite or a new dependency in this phase.

Rust tests cover null, short and oversized spans, digest width, ABI assumptions,
and mismatch detection at every digest byte. Existing C++ known-answer and NCA
Meta reader integration tests exercise the real libvapours backend through
the Rust-owned verifier. Host regressions and Android ARM64 build remain
required CI gates.

This phase does not claim retail package/device validation. CNMT digest
verification remains separate from NCA Sign1 and hierarchical section checks.
