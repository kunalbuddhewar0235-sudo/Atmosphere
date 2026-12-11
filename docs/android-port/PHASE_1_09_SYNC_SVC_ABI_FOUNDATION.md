# Phase 1.09 — Synchronization SVC ABI foundation

## Scope

This phase adds a source-backed AArch64 ABI decoder for WaitSynchronization
and CancelSynchronization. It does not register either SVC in the runtime
dispatcher. The current process executor has no process-scoped Horizon handle
table or integrated wait-object wakeup path, so registering a partial handler
would park guest threads without a trustworthy resume/result path.

## Source-audited contracts

The Atmosphère Mesosphere/libvapours implementation inspected for this phase
defines the following contract:

- svc_definition_macro.hpp:
  - SVC 0x18: WaitSynchronization(OUTPUT(int32_t, out_index),
    INPTR(Handle, handles), INPUT(int32_t, num_handles),
    INPUT(int64_t, timeout_ns)).
  - SVC 0x19: CancelSynchronization(INPUT(Handle, handle)).
- kern_svc_synchronization.cpp:
  - WaitSynchronization rejects num_handles below zero or greater than
    ArgumentHandleCountMax with ResultOutOfRange.
  - For a non-empty array it checks the input pointer, copies handles and
    resolves them as KSynchronizationObject instances. Invalid pointer and
    invalid handle resolution return ResultInvalidPointer and ResultInvalidHandle.
  - The wrapper converts ResultSessionClosed from the wait into success.
  - CancelSynchronization resolves the supplied handle specifically as KThread;
    failure returns ResultInvalidHandle, then invokes KThread::WaitCancel().
- kern_k_synchronization_object.cpp:
  - Wait checks termination request, scans objects in caller order, writes the
    selected index through out_index, checks zero timeout, checks pending
    cancellation, links wait nodes, marks the thread cancellable, sleeps, and
    writes the final synchronized index after wake.
  - The SVC timeout is in nanoseconds and is converted to hardware ticks before
    entering the synchronization-object wait implementation.
- kern_k_thread.cpp:
  - WaitCancel cancels a currently waiting cancellable thread with
    ResultCancelled; otherwise it records a pending cancellation for a later
    cancellable wait.

The SVC result module is 1. Result values use (description << 9) | module.
Descriptions used here are InvalidHandle 114, InvalidPointer 115, TimedOut
117, Cancelled 118, OutOfRange 119, SessionClosed 123, InvalidState 125, and
TerminationRequested 59.

## Implemented

- Named SVC IDs 0x18 and 0x19.
- Decodes the AArch64 register layout:
  - WaitSynchronization: x0=out_index pointer, x1=handles pointer,
    x2=num_handles, x3=timeout_ns.
  - CancelSynchronization: x0=thread handle.
- Validates the signed 32-bit handle count against [0, 0x40] before reading
  the array.
- Skips the handle-array dereference for count zero, as the source does.
- Copies a non-empty handle array from guest memory in little-endian order,
  preserving caller order.
- Provides a bounded guest-memory write helper for the output index.
- Defines source-derived result values and SessionClosed-to-Success
  normalization.
- Adds host regression tests for register decoding, count bounds, pointer
  failures, output-index writes, result encodings and cancellation handle
  extraction.

## Intentionally not enabled

The SVCs remain absent from registerCoreGuestSvcHandlers() and return
Unsupported through the normal dispatcher. This is deliberate: the current
runtime still lacks a shared guest handle table which maps guest handles to
reference-counted synchronization objects, and it lacks a completion bridge
which writes the wait result/index and makes the exact blocked executor thread
runnable exactly once. An ABI decoder is not a substitute for those semantics.

The next integration gate is a process-owned handle/object table shared by SVC
dispatch and synchronization state, followed by a pending-wait completion
record (output pointer, selected index, result) tied to the blocked guest
thread. Cancellation, signaled-object wakeup and timeout must each complete
that record and enqueue the thread exactly once before 0x18 and 0x19 are
registered.

## Verification

The workflow adds guest_sync_svc_abi_test.cpp to the host-native C++ regression
suite. CI success validates this ABI boundary only; it does not establish full
Horizon synchronization behavior or commercial game compatibility.
