# Phase 2.13 — shared PFS0/XCI NCA entry source

## Implementation

- Added a package-level resolver that selects the first non-empty `.nca` entry from either an NSP/PFS0 data region or an XCI secure HFS0 partition.
- XCI dispatch first checks the CardHeader `HEAD` marker and then runs the existing bounded XCI parser. The parser validates the root HFS0 metadata hash and the declared root/secure entry SHA-256 prefixes before exposing the secure archive.
- The resolver returns a zero-copy `ReadOnlyByteSource` view. The encrypted 0xC00-byte NCA header reader, AES-XTS header decryptor, main-header parser, production Sign1 verifier and supported section-integrity verifier now use that common entry interface.
- The package file descriptor, archive objects and NCA entry view remain alive for the whole operation. Source stability checks continue through NCA header acquisition and section-data verification.
- The package screen no longer blocks these two bounded NCA-header operations solely because the selected package is XCI.

## Memory and key handling

- Neither the NSP nor XCI package is copied into a complete memory buffer.
- The NCA is exposed through a bounded zero-copy entry view; the existing fixed 0xC00-byte header buffers and streamed section hashing remain in place.
- XCI secure-entry hash prefixes are verified by the XCI parser before the resolver exposes the NCA entry.
- The existing `header_key`-only parser and wipe-on-exit handling remain unchanged. The app does not persist the prod.keys contents or derived header key.
- This package-format I/O remains in C++; the existing Rust graphics/runtime ownership boundaries are unchanged. Vulkan handles, queue/fence operations and rendering ownership do not move across this change.

## Regression coverage

Host-native regression coverage resolves a first NCA through both PFS0 and XCI, reads through both zero-copy views, and rejects unsupported package data and an XCI whose secure partition has no NCA entry. The unified workflow now links the PFS0 reader implementation for this combined regression and includes the resolver in the Android native library.

## Explicit limits

The XCI CardHeader RSA signature is not verified by this change. This is not gamecard data decryption, ticket or title-key/rights processing, real Meta NCA CNMT extraction, ExeFS/RomFS extraction, guest-process creation, complete Horizon services, shader translation or title launching. Successful package or NCA header inspection must not be interpreted as commercial game compatibility or a rendering-performance result.
