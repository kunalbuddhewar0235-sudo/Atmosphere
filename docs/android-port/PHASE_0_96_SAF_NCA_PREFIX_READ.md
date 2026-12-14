# Phase 0.96 — SAF-backed bounded NCA prefix read

## Scope

Advance the persisted SAF package path from PFS0 directory inspection to a bounded read from an actual NCA entry, without allocating the complete entry or implying title execution.

## Change

- The Android diagnostic reopens the selected persisted document URI as a read-only file descriptor.
- The native reader parses the PFS0 directory, selects the first non-empty `.nca` entry and reads at most 0x400 bytes at that entry's validated data-region offset.
- The diagnostic reports the entry name and full entry size, the number of prefix bytes actually read, and whether an NCA magic value is visible in the raw prefix.
- It does not allocate memory based on the entry's full size.

## Validation

The unified Android workflow must compile the JNI and Kotlin entry points, run native PFS0 regressions, run Android unit tests/lint and verify the ARM64 APK artifacts. A user device run is still required to prove the Storage Access Framework provider grants random-access descriptor reads for a real NSP.

## Boundaries

The NCA header body, including the magic field at offset 0x200, may be encrypted. A raw prefix with no visible NCA magic is not treated as a malformed package. Header decryption, rights/key handling, integrity verification, CNMT parsing, ExeFS/NSO extraction, guest-process creation and title launch remain unsupported.
