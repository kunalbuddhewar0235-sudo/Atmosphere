# Phase 2.23 — CNMT verification progress and cancellation

The streaming CNMT content verifier accepts an optional progress callback. It reports bytes after each bounded read chunk and can stop with a distinct `Cancelled` result when the callback returns false. The callback is optional, so existing native verifier callers retain their prior behavior.

The Android package UI receives per-entry progress through JNI. UI updates are throttled to approximately every 8 MiB or at entry transitions, while cancellation is checked after each read chunk (at most 1 MiB). The Cancel action requests cooperative cancellation; the current bounded read is allowed to finish, then hashing stops, the Meta-NCA entry view is restored, source validity is checked, and the report records `cancelled` rather than a successful verification.

An active scan is also cancelled when a different package or prod.keys document is selected, a newer header/verification operation supersedes it, or the Activity is destroyed. Stale worker results remain guarded by the existing operation-generation checks. A listener exception is reported separately from a user cancellation.

This is cooperative cancellation: storage I/O already in progress cannot be interrupted mid-read. No device-wide tests are run at this stage; CI covers native regression tests and Android compilation.
