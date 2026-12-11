# Phase 1.07 — Horizon synchronization SVC ABI evidence audit

## 1. Scope and evidence pin

This phase inventories synchronization-related SVC definitions and the Mesosphere
kernel paths in the current upstream Atmosphère source. It is an **evidence and
implementation-readiness gate**, not a new guest SVC implementation.

Primary source: `Atmosphere-NX/Atmosphere`, upstream `master` commit
`48d32d17722d8d5785a9e35f4fdaf66df88a06a2` (11 December 2026 source snapshot
checked during this audit). The SVC definition file and the relevant Mesosphere
implementation files have the same Git blob SHAs as the project repository's
Phase 1.06 source snapshot. The project branch used as the local comparison
point is `3f6738eb18aec2f840f4a5b53a4097703392e698`.

The source is Atmosphère/Mesosphere's implementation, not a Nintendo-published
ABI specification. It is strong implementation evidence for this source
revision, but this audit does **not** independently prove that every edge case
is identical on the project's Nintendo Switch firmware 23.5.0 target. A
firmware-specific compatibility claim still requires a matching kernel/source
revision or direct firmware evidence.

## 2. Source-defined SVC IDs and argument contracts

The SVC definition macro supplies the SVC number, return type, and ordered
argument types. The following entries are present in the upstream source:

| SVC | Name | Declared return | Declared arguments |
|---:|---|---|---|
| `0x18` | `WaitSynchronization` | `Result` | `out_index: int32_t*`, `handles: Handle*`, `num_handles: int32_t`, `timeout_ns: int64_t` |
| `0x19` | `CancelSynchronization` | `Result` | `handle: Handle` |
| `0x1A` | `ArbitrateLock` | `Result` | `thread_handle: Handle`, `address: Address`, `tag: uint32_t` |
| `0x1B` | `ArbitrateUnlock` | `Result` | `address: Address` |
| `0x1C` | `WaitProcessWideKeyAtomic` | `Result` | `address: Address`, `cv_key: Address`, `tag: uint32_t`, `timeout_ns: int64_t` |
| `0x1D` | `SignalProcessWideKey` | `void` | `cv_key: Address`, `count: int32_t` |
| `0x34` | `WaitForAddress` | `Result` | `address: Address`, `arb_type: ArbitrationType`, `value: int64_t`, `timeout_ns: int64_t` |
| `0x35` | `SignalToAddress` | `Result` | `address: Address`, `signal_type: SignalType`, `value: int32_t`, `count: int32_t` |

Source: [`svc_definition_macro.hpp` lines 42–47 and 70–71](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libvapours/include/vapours/svc/svc_definition_macro.hpp#L42-L47).

Supporting type definitions:
- `Handle` is `u32`; `HandleWaitMask` is bit 30; `ArgumentHandleCountMax` is `0x40`; `WaitInfinite` is `-1`: [`svc_common.hpp` lines 25–39](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libvapours/include/vapours/svc/svc_common.hpp#L25-L39).
- `SignalType` values are 0 (Signal), 1 (SignalAndIncrementIfEqual), and 2 (SignalAndModifyByWaitingCountIfEqual). `ArbitrationType` values are 0 (WaitIfLessThan), 1 (DecrementAndWaitIfLessThan), 2 (WaitIfEqual), and 3 (WaitIfEqual64): [`svc_types_common.hpp` lines 266–276](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libvapours/include/vapours/svc/svc_types_common.hpp#L266-L276).

The AArch64 SVC table is built from this definition macro, with explicit special
entries for `WaitForAddress` and selected light IPC/exception calls:
[`kern_svc_tables.cpp`](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/arch/arm64/svc/kern_svc_tables.cpp).

## 3. Source-established behavior

### 3.1 WaitSynchronization — `0x18`

Mesosphere validates `0 <= num_handles <= 0x40`, validates/copies the user
handle array, resolves each handle to a `KSynchronizationObject` in the current
process handle table, waits on those objects, and closes the temporary object
references after the wait. A `ResultSessionClosed` from the wait is converted
to success by this SVC wrapper. Positive nanosecond timeouts are converted to
hardware ticks; non-positive values are forwarded unchanged.

The kernel wait scans the objects in the supplied order and immediately returns
the first already-signaled object's index. Otherwise it links a waiter node to
each object. When one object becomes available, the wait queue records that
object's index and unlinks the waiter from **all** objects. It marks the wait
non-cancellable after notification. A zero timeout returns TimedOut if no
object is already signaled. The result index is written through `out_index`.

This is a handle-table plus polymorphic synchronization-object wait, not a
condition-variable or mutex-only wait. The implementation's observable index
behavior is wait-any; this code does not provide a wait-all contract.

Sources: [SVC wrapper](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/svc/kern_svc_synchronization.cpp#L57-L118);
[kernel wait queue](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_synchronization_object.cpp#L25-L151).

### 3.2 CancelSynchronization — `0x19`

The SVC resolves its handle to a `KThread` and calls `WaitCancel()`. That method
cancels the active wait only when the thread is Waiting and the wait is marked
cancellable; it delegates to the wait queue's `CancelWait` implementation.
Otherwise it records a pending cancellation flag, which
`WaitSynchronization` checks before entering its wait. Therefore this is not a
generic "unblock any thread from any wait primitive" operation.

Sources: [SVC wrapper](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/svc/kern_svc_synchronization.cpp#L109-L118);
[`KThread::WaitCancel`](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_thread.cpp#L922-L935);
[wait-queue cancellation](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_synchronization_object.cpp#L38-L65).

### 3.3 ArbitrateLock / ArbitrateUnlock — `0x1A` / `0x1B`

Both SVCs validate a non-kernel, non-shadow-stack user address aligned to
32 bits. `ArbitrateLock` delegates to `KConditionVariable::WaitForAddress`.
That path checks the user word against `thread_handle | HandleWaitMask`; if the
tag does not match, it completes without waiting. If it matches, the kernel
resolves the owner thread, adds the current thread to that owner's waiter
structure, and waits. `ArbitrateUnlock` delegates to `SignalToAddress`,
which selects the next waiter by the kernel's priority-inheritance lock data,
writes the next owner tag (including the wait mask if waiters remain), issues an
inner-shareable data-memory barrier, then ends the selected wait.

**Important correction to the Phase 1.06 interpretation:** the Phase 1.06
`CooperativeSyncDomain` is a deterministic FIFO diagnostic model. Mesosphere's
lock waiter tree is priority ordered, and `RemoveWaiterByKey` explicitly
chooses the highest-priority waiter. FIFO order is therefore not the verified
Horizon lock-arbitration policy in this source. The Phase 1.06 device PASS
validates only the local diagnostic model; it does not validate SVC `0x1A` or
`0x1B`.

Sources: [SVC wrappers](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/svc/kern_svc_lock.cpp#L30-L65);
[condition/address lock path](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_condition_variable.cpp#L72-L147);
[priority-ordered waiters and owner selection](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_thread.cpp#L1116-L1265);
[priority comparators](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/include/mesosphere/kern_k_thread.hpp#L175-L255).

### 3.4 WaitProcessWideKeyAtomic / SignalProcessWideKey — `0x1C` / `0x1D`

The wait SVC validates that the lock-word address is a valid, 32-bit-aligned
user address, aligns `cv_key` down to a 32-bit boundary, converts positive
nanosecond timeout values to hardware ticks, then enters the process condition
variable. The kernel path releases the caller's address lock and hands it to a
waiting owner where applicable, writes the condition-variable waiter flag,
executes a memory barrier, and records the waiter in a tree keyed by
`cv_key` and thread priority.

Signal aligns the key in the same way. A count of zero or less signals all
matching waiters; a positive count signals at most that many. Signaling does
not necessarily make a waiter Ready immediately: the signaled thread's lock
word is atomically updated, and if another thread currently owns the lock, the
signaled thread is added to that owner's waiter list. It becomes runnable only
after the lock ownership path completes. The tree is ordered by key and then
priority, not specified here as a FIFO queue.

Sources: [SVC implementation](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/svc/kern_svc_condition_variable.cpp#L30-L79);
[condition-variable wait/signal/reacquisition](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_condition_variable.cpp#L150-L284);
[priority comparator](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/include/mesosphere/kern_k_thread.hpp#L175-L205).

### 3.5 WaitForAddress / SignalToAddress — `0x34` / `0x35`

The wrapper validates user-address accessibility and alignment: 32-bit aligned
for the first three wait modes and 64-bit aligned for `WaitIfEqual64`; signal
addresses are 32-bit aligned. Invalid enum values are rejected. Positive
timeouts are converted from nanoseconds to ticks; zero and negative values are
forwarded as-is.

The four wait predicates are:
- `WaitIfLessThan`: read a 32-bit user word and wait only if it is below
  `value`.
- `DecrementAndWaitIfLessThan`: atomically decrement a 32-bit word if it is
  below `value`, then wait.
- `WaitIfEqual`: wait only if a 32-bit word equals `value`.
- `WaitIfEqual64`: wait only if a 64-bit word equals `value`.

A failed predicate returns InvalidState; a zero timeout with a satisfied
predicate returns TimedOut without entering the wait queue. Signal types are:
- `Signal`: wake matching address waiters.
- `SignalAndIncrementIfEqual`: atomically increment the user word only if it
  equals `value`, then signal.
- `SignalAndModifyByWaitingCountIfEqual`: calculate and write a new user word
  based on the matching waiter count and `count`, then signal.

For both signal modes, `count <= 0` means signal all matching waiters; positive
counts bound the number signaled. The wait tree is ordered by address and
thread priority, so this is not the same as the local Phase 1.06 FIFO model.

Sources: [SVC validation, enums and timeout conversion](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/svc/kern_svc_address_arbiter.cpp#L30-L110);
[wait/signal kernel algorithms](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/source/kern_k_address_arbiter.cpp#L72-L285);
[priority comparator](https://github.com/Atmosphere-NX/Atmosphere/blob/48d32d17722d8d5785a9e35f4fdaf66df88a06a2/libraries/libmesosphere/include/mesosphere/kern_k_thread.hpp#L175-L205).

## 4. Compatibility gap against the current guest runtime

The current guest SVC dispatcher intentionally registers only terminal
`ExitProcess` (`0x07`) and `ExitThread` (`0x0A`). The source-confirmed
synchronization calls above remain Unsupported. This is the correct fail-closed
behavior until the runtime has the necessary primitives.

| Required kernel concept | Present in current guest runtime? | Why the source ABI cannot be wired directly |
|---|---|---|
| Process handle table and typed `KSynchronizationObject` handles | No | `WaitSynchronization` resolves handles to event/process/session-style synchronization objects and observes their signaled state. |
| Per-thread multi-object wait registrations and cancellation state | No | The kernel links one waiter to multiple objects, unlinks all links on completion/cancel, records the winning index, and uses per-wait cancellability. |
| Guest thread handles and priority inheritance | No | `ArbitrateLock` uses thread handles, owner/waiter chains, priority inheritance and highest-priority handoff. |
| User-memory atomic tag protocol | No complete implementation | Mutex arbitration and condition signaling rely on aligned user words, atomic compare/update, the handle wait mask and memory barriers. |
| Process-scoped condition-variable trees | No | The ABI uses an aligned process-wide key, waiter flag, tags and owner-lock reacquisition before resumption. |
| Priority-ordered address-arbiter queues | No | `WaitForAddress`/`SignalToAddress` use address-keyed priority trees plus 32/64-bit atomic predicates. |
| Horizon timeout clock and result mapping | No complete implementation | Positive nanoseconds are converted to kernel ticks with implementation-specific guard ticks; zero and negative values have distinct paths. |

The existing `CooperativeSyncDomain` provides a local test model with FIFO
mutex waiters and simplified condition events. It does not implement the
kernel's priority inheritance, guest handle table, tagged user-memory word
protocol, multi-object synchronization handles, wait cancellation semantics,
or address-arbiter atomic operations. It must not be used as the implementation
of these SVCs as-is.

## 5. Phase 1.07 code changes and gate decision

- No synchronization SVC handler is registered.
- `guest_svc_dispatcher_test.cpp` now explicitly asserts that the eight
  source-defined synchronization IDs remain Unsupported in the core dispatcher.
  This protects the implementation from accidental partial registration.
- The current dispatcher continues to expose only the verified terminal
  lifecycle handlers; no app behavior or version bump is intended in this
  evidence-only phase.
- The next implementation phase must begin with guest handle/object lifetimes,
  a priority-aware wait queue, atomic tagged guest-memory operations and the
  result/timeout/cancellation contract. Implementing only a FIFO wakeup callback
  would be incorrect.

## 6. Explicit non-claims

This report does not claim a complete Nintendo-published ABI transcription,
firmware-23.5.0 byte-for-byte equivalence, wait-all support, scheduler priority
or affinity support, timeout precision equivalence, or commercial Switch game
compatibility. Only the behavior described directly by the pinned Atmosphère
source paths is treated as established.
