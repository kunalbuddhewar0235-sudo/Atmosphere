# Phase 1.11 — Guest synchronization SVC integration

## Source-audited SVC surface

The AArch64 SVC IDs and argument registers follow Atmosphère's
\`libraries/libvapours/include/vapours/svc/svc_definition_macro.hpp\`:

| SVC | Name | AArch64 arguments |
|---:|---|---|
| 0x11 | SignalEvent | x0 = writable event handle |
| 0x12 | ClearEvent | x0 = writable or readable event handle |
| 0x16 | CloseHandle | x0 = handle |
| 0x17 | ResetSignal | x0 = readable event or process handle |
| 0x18 | WaitSynchronization | x0 = output index pointer; x1 = handle array; x2 = signed handle count; x3 = timeout in nanoseconds |
| 0x19 | CancelSynchronization | x0 = thread handle |
| 0x45 | CreateEvent | x0 = output writable-handle pointer; x1 = output readable-handle pointer |

Implementation source cross-checks:

- \`kern_svc_event.cpp\`: SignalEvent requires a writable \`KEvent\`; ClearEvent accepts writable or readable event objects; CreateEvent allocates a paired writable and readable endpoint.
- \`kern_svc_synchronization.cpp\`: CloseHandle removes a process handle; ResetSignal accepts a readable event or process; WaitSynchronization validates handle count and input pointers, retains resolved object references across the wait, and converts SessionClosed to Success; CancelSynchronization resolves a thread object and requests cancellation.
- \`kern_k_synchronization_object.cpp\`: Wait checks signaled objects before zero timeout and pending cancellation; caller-order index is recorded on signalled completion; after an actual blocked wait, the output index is written when the wait ends.
- \`kern_k_handle_table.hpp/.cpp\`: process-scoped handles use a 15-bit table index and 15-bit non-zero linear ID, with bits 30–31 reserved; the table is bounded at 1024 entries.

## Implemented

- Added guest writable-range validation to \`GuestAddressSpace\`; \`MappedGuestAddressSpace\` checks write permission without modifying memory. The base default rejects unproven output ranges.
- CreateEvent creates two distinct handles sharing one waitable signal state. The writable endpoint can signal; both endpoints can be waited on or cleared; ResetSignal accepts only the readable endpoint.
- SignalEvent, ClearEvent, CloseHandle and ResetSignal are registered in the process executor's verified SVC dispatcher.
- WaitSynchronization decodes x0–x3, validates the output index and input handle-array pointers, resolves up to 0x40 typed handles, checks signalled state before timeout/cancellation, and either returns synchronously or blocks the exact guest thread.
- CancelSynchronization validates a typed thread handle and completes an active cancellable wait, or stores a pending cancellation request.
- Asynchronous signal, cancellation and virtual timeout completions are delivered by the scheduler: output index is written, x0 is restored with the result code, and the thread is enqueued/transitioned Blocked → Ready once.
- The service completion pump runs before scheduler thread selection and immediately after SVC dispatch, so event signals and wait cancellations do not need an external manual wake call.
- Invalid read-only/unmapped output ranges fail with InvalidPointer; wrong handle capability/type and stale handles fail with InvalidHandle; handle-table exhaustion returns OutOfHandles; allocation failure returns OutOfResource.

## Wait output-index behavior

The source distinguishes a wait that returns before entering the wait queue from one that actually blocks:

- If an object is already signaled, the output index is written immediately.
- A zero timeout that finds no signaled object returns TimedOut without writing the output index.
- A pending cancellation consumed before queueing returns Cancelled without writing the output index.
- A wait that actually blocks writes its final index (including -1 for timeout/cancellation) when the scheduler completes it.

The ABI integration test asserts these cases and verifies that guest output memory is not modified on the two early-error paths.

## Deliberate boundaries

This is a serialized, cooperative host execution model, not a full Horizon kernel scheduler or a parallel kernel implementation. Timed waits use the runtime's deterministic virtual-time advancement hook; hardware timer interrupts/real-time timer delivery are not implemented here.

The executor internally allocates typed thread handles and the CancelSynchronization handler validates them, but guest CreateThread (SVC 0x08), current-thread pseudo-handle semantics and guest handle transfer through IPC are not yet implemented. Consequently, the current guest ABI can create and operate on Event handles; callers cannot yet obtain arbitrary other-thread handles through a guest CreateThread path.

Process/Session handle creation, ArbitrateLock/Unlock, process-wide condition variables, WaitForAddress and SignalToAddress remain outside this phase.

## Verification

\`guest_sync_svc_integration_test.cpp\` exercises the registered handlers through the actual dispatcher, including CreateEvent pair outputs, writable/readable capability enforcement, immediate and blocked waits, signal delivery, CancelSynchronization, pending cancellation, virtual timeout, automatic scheduler completion delivery, early output-pointer validation, invalid/stale handles and CloseHandle.

The Android CI workflow compiles this integration test under C++17 with
\`-Wall -Wextra -Werror\`, runs the complete host-native regression suite,
then runs Android unit tests, lint, ARM64 APK construction and the isolated
Dynarmic device-smoke APK verification. Passing CI proves this SVC slice and
build pipeline only; it does not establish full Horizon ABI or game compatibility.
