# Phase 2.05 — detect backing-file mutation during package reads

## Finding

Phase 2.04 bound PFS0 metadata to the exact byte-source object and rejected source-size changes. The POSIX file-descriptor source still considered a same-inode, same-size rewrite valid. A caller that violated the immutable-source contract could therefore alter package bytes after parsing without changing the size observed by PFS0.

## Change

- Capture device, inode, size, modification time and change time when the descriptor source is created.
- Check that snapshot on validity/size queries and before/after each random-access read.
- Transfer the snapshot across move construction/assignment and clear it on close.
- Add a regression that rewrites a file without changing its length and confirms the old source becomes invalid.

## Limits

This is best-effort metadata-based mutation detection; timestamp granularity and provider behavior vary. The immutable-source lifetime contract remains mandatory. This is not a cryptographic content hash or proof of file authenticity.
