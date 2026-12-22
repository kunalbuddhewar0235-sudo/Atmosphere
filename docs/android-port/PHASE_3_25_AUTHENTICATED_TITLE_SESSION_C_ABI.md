# Phase 3.25 — Authenticated title-session C ABI

## Objective

Expose the existing process-owned Rust title runtime as a stable opaque C ABI so a thin Android/JNI adapter can own a launch session without owning guest memory, process state, thread resources, or scheduler internals.

## API

- `peanuts_authenticated_title_session_create_owned_fd`: adopts and closes the supplied duplicated package FD on every path; consumes a seekable NSP/PFS0 source through the Phase 3.24 authenticated metadata-NCA discovery and process-owned title loader.
- `peanuts_authenticated_title_session_run_slice`: runs one bounded execution slice and reports scheduler disposition, process state, thread ID and requeue status.
- `peanuts_authenticated_title_session_query`: returns process state and loaded-module summary.
- `peanuts_authenticated_title_session_stop`: stops a Ready session and releases process-owned resources.
- `peanuts_authenticated_title_session_destroy`: frees the opaque handle only after the runtime has successfully reached/reconciled a terminal state.

The C ABI structs are fixed-width/versioned and have matching Rust and C++ size checks. Calls on one handle must be serialized; an adapter must not run, stop, query, or destroy the same handle concurrently.

## Safety and resource limits

- The FD is transferred to Rust. Android must pass a duplicated descriptor and must not close the original SAF descriptor on Rust's behalf.
- PROD keys and optional title keys are borrowed only during session creation and never retained by the session. Inputs are limited to the existing 1 MiB parser caps.
- Guest logical memory budget is capped at 2 GiB; the default runtime configuration remains 1 GiB.
- Each instruction slice is bounded to at most 1,000,000 instructions. The default adapter slice budget is 20,000.
- Guest thread entropy comes from the OS `/dev/urandom` source. Failure is reported; no predictable PRNG fallback is used.
- The session returns summaries and opaque handles only. It exposes no raw guest-memory pointers.

## Explicit boundary

This PR adds the Rust C ABI and header declarations. The Android JNI methods and Activity lifecycle wiring are not included yet; Phase 3.26 must duplicate the SAF descriptor, pass app-selected key bytes, keep the handle on one serialized execution worker, run bounded slices, and stop/destroy on close. The current launch API consumes NSP/PFS0. XCI metadata discovery exists, but XCI-to-runtime HFS0 catalog support remains separate. No phone install or game-execution result is implied by CI.
