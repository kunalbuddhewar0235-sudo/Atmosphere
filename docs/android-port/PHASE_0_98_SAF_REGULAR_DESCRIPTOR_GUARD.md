# Phase 0.98 — reject non-regular SAF descriptors on the pread path

## Finding

The Android package reader reports that its descriptor source requires a regular file, and its random-access implementation uses pread(). The constructor previously accepted any descriptor whose fstat() succeeded and whose st_size was non-negative. Pipes and sockets can therefore appear valid at construction and fail later with a less useful metadata/read error because they are not seekable regular files.

## Correction

- Require fstat() to identify a regular file before retaining the duplicated descriptor.
- Close the duplicate immediately when the descriptor is not suitable for positional reads.
- Keep the existing duplicate ownership, pread() loop, EINTR handling, bounds checks and move semantics.

## Regression coverage

Adds a pipe-descriptor case and verifies it is rejected at construction, while existing regular-file positional-read, original-FD close, move, empty-read, and truncation tests continue.

## Scope

Some Android document providers intentionally expose streamed/non-seekable descriptors. This implementation now rejects them explicitly rather than claiming support. Adding a bounded sequential-spooling adapter for such providers is a separate feature and is not part of this phase.
