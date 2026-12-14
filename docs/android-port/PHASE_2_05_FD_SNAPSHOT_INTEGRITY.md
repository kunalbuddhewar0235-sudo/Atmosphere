# Phase 2.05 — detect same-size file-backed source mutation

## Defect addressed

Phase 2.04 binds PFS0 metadata to the exact source object and source size. That blocks swapping in a different same-sized source object. A writable file could still be modified in place through the same inode and descriptor without changing its length.

## Change

The byte-source contract now exposes an optional stability check. Immutable memory/test sources retain the default immutable-source contract. `FileDescriptorByteSource` snapshots device, inode, size, modification time and change time at open and compares that metadata during reads. PFS0 parse/entry reads and encrypted NCA header-region reads reject a changed file-backed snapshot.

This is a filesystem mutation detector, not a cryptographic integrity proof. Callers must still prevent adversarial writers that can preserve all observed metadata.

## Regression coverage

- Same-size rewrite on the same file descriptor invalidates the FD source snapshot.
- File-backed reads fail after mutation.
- A parsed PFS0 archive rejects same-object, same-size mutation without changing the caller's output buffer.

## Scope

No NCA key derivation, AES-XTS decryption, signature validation, CNMT parsing or title launch is added.
