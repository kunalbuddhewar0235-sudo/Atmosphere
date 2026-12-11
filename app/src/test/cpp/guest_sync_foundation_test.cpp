#include "guest_sync_foundation.h"
#include "mapped_guest_address_space.h"

#include <array>
#include <cassert>
#include <cstdint>
#include <vector>

using peanuts::cpu::GuestMemoryPermission;
using peanuts::runtime::GuestSyncFoundation;

int main() {
    constexpr auto rw = GuestMemoryPermission::Read | GuestMemoryPermission::Write;
    constexpr auto readOnly = GuestMemoryPermission::Read;
    peanuts::cpu::MappedGuestAddressSpace memory(4096);
    assert(memory.map(0x1000, 0x100, rw));
    assert(memory.map(0x2000, 4, readOnly));

    GuestSyncFoundation sync(memory);
    assert(sync.registerThread(1, 0x101, 30)); // low-priority owner
    assert(sync.registerThread(2, 0x102, 5));  // highest-priority waiter
    assert(sync.registerThread(3, 0x103, 10));
    assert(sync.registerThread(4, 0x104, 20));
    assert(sync.registerThread(5, 0x105, 2));
    assert(sync.createEvent(0x201));
    assert(sync.createEvent(0x202));
    assert(sync.createProcessObject(0x203));
    assert(sync.createSessionObject(0x204, true));

    // Typed handles reject wrong object classes and duplicate values.
    assert(sync.handleType(0x101).value() == GuestSyncFoundation::ObjectType::Thread);
    assert(sync.handleType(0x201).value() == GuestSyncFoundation::ObjectType::Event);
    assert(!sync.createEvent(0x101));
    assert(sync.signalObject(0x101) == GuestSyncFoundation::Result::InvalidHandle);
    assert(sync.signalObject(0x203) == GuestSyncFoundation::Result::Success);
    assert(sync.objectSignaled(0x203));
    assert(sync.resetObject(0x204) == GuestSyncFoundation::Result::InvalidHandle);

    // WaitSynchronization preserves caller handle order for the winning index.
    auto result = sync.waitSynchronization(1, {0x201, 0x204, 0x202}, 100);
    assert(result.result == GuestSyncFoundation::Result::Success && result.index == 1);
    result = sync.waitSynchronization(1, {0x201, 0x202}, 100);
    assert(result.result == GuestSyncFoundation::Result::Blocked && result.index == -1);
    result = sync.waitSynchronization(2, {0x201}, GuestSyncFoundation::WaitInfinite);
    assert(result.result == GuestSyncFoundation::Result::Blocked);
    result = sync.waitSynchronization(3, {0x202, 0x201}, GuestSyncFoundation::WaitInfinite);
    assert(result.result == GuestSyncFoundation::Result::Blocked);

    // Signaling an object wakes all linked waiters and records each wait-any index.
    assert(sync.signalObject(0x201) == GuestSyncFoundation::Result::Success);
    GuestSyncFoundation::ThreadSnapshot thread{};
    assert(sync.thread(1, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(thread.lastResult == GuestSyncFoundation::Result::Success && thread.lastIndex == 0);
    assert(sync.thread(2, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(thread.lastIndex == 0);
    assert(sync.thread(3, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(thread.lastIndex == 1);

    // Cancellation resolves a cancellable WaitSynchronization registration.
    assert(sync.resetObject(0x201) == GuestSyncFoundation::Result::Success);
    result = sync.waitSynchronization(4, {0x201}, GuestSyncFoundation::WaitInfinite);
    assert(result.result == GuestSyncFoundation::Result::Blocked);
    assert(sync.cancelSynchronization(0x104) == GuestSyncFoundation::Result::Success);
    assert(sync.thread(4, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(thread.lastResult == GuestSyncFoundation::Result::Cancelled);

    // CancelSynchronization on a non-waiting thread sets a pending cancellation
    // consumed by that thread's next WaitSynchronization entry.
    assert(sync.cancelSynchronization(0x104) == GuestSyncFoundation::Result::Success);
    // Existing signal readiness wins over a pending cancel, as in the source
    // wait path; the pending cancellation is consumed on the next real wait.
    assert(sync.signalObject(0x201) == GuestSyncFoundation::Result::Success);
    result = sync.waitSynchronization(4, {0x201}, 100);
    assert(result.result == GuestSyncFoundation::Result::Success && result.index == 0);
    assert(sync.thread(4, thread) && thread.pendingCancellation);
    assert(sync.resetObject(0x201) == GuestSyncFoundation::Result::Success);
    result = sync.waitSynchronization(4, {0x201}, 100);
    assert(result.result == GuestSyncFoundation::Result::Cancelled);
    assert(sync.thread(4, thread) && !thread.pendingCancellation);

    // Zero timeout is immediate; positive timeout expires through virtual time.
    result = sync.waitSynchronization(1, {0x201}, 0);
    assert(result.result == GuestSyncFoundation::Result::TimedOut);
    result = sync.waitSynchronization(1, {0x201}, 50);
    assert(result.result == GuestSyncFoundation::Result::Blocked);
    sync.advanceTime(49);
    assert(sync.thread(1, thread) && thread.state == GuestSyncFoundation::ThreadState::Waiting);
    sync.advanceTime(1);
    assert(sync.thread(1, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(thread.lastResult == GuestSyncFoundation::Result::TimedOut);

    // The kernel SVC caps WaitSynchronization's handle array at 0x40 and
    // rejects invalid handles before blocking.
    std::vector<GuestSyncFoundation::Handle> tooMany(GuestSyncFoundation::MaxWaitHandles + 1, 0x201);
    result = sync.waitSynchronization(1, tooMany, 1);
    assert(result.result == GuestSyncFoundation::Result::InvalidArgument);
    result = sync.waitSynchronization(1, {0x2ff}, 1);
    assert(result.result == GuestSyncFoundation::Result::InvalidHandle);
    assert(sync.waitSynchronization(1, {}, 0).result ==
           GuestSyncFoundation::Result::TimedOut);

    // Guest atomic operations use the mapped address-space compare-write
    // transaction, enforce alignment, and honor guest write permissions.
    uint32_t observed = 0;
    assert(sync.atomicLoad32(0x1000, observed) == GuestSyncFoundation::Result::Success);
    assert(observed == 0);
    bool exchanged = false;
    uint32_t expected = 0;
    assert(sync.compareExchange32(0x1000, expected, 0x12345678, exchanged) ==
           GuestSyncFoundation::Result::Success);
    assert(exchanged);
    expected = 0;
    assert(sync.compareExchange32(0x1000, expected, 0xABCDEF01, exchanged) ==
           GuestSyncFoundation::Result::Success);
    assert(!exchanged && expected == 0x12345678);
    assert(sync.atomicStore32(0x1000, 0) == GuestSyncFoundation::Result::Success);
    assert(sync.atomicLoad32(0x1001, observed) == GuestSyncFoundation::Result::InvalidAddress);
    assert(sync.atomicStore32(0x2000, 1) == GuestSyncFoundation::Result::InvalidAddress);

    // ArbitrateLock checks the guest word before owner-handle resolution.
    assert(sync.atomicStore32(0x1000, 0) == GuestSyncFoundation::Result::Success);
    assert(sync.arbitrateLock(2, 0x2ff, 0x1000, 0x102) ==
           GuestSyncFoundation::LockOutcome::AcquiredFastPath);
    assert(sync.atomicStore32(0x1000, 0x2ff | GuestSyncFoundation::HandleWaitMask) ==
           GuestSyncFoundation::Result::Success);
    assert(sync.arbitrateLock(2, 0x2ff, 0x1000, 0x102) ==
           GuestSyncFoundation::LockOutcome::Invalid);
    assert(sync.atomicStore32(0x1000, 0) == GuestSyncFoundation::Result::Success);

    // Tagged 32-bit lock words use thread handles plus HandleWaitMask. Waiters
    // are selected by effective priority, not arrival/FIFO order.
    constexpr uint64_t mutexAddress = 0x1010;
    assert(sync.seedMutexOwner(mutexAddress, 1, true) == GuestSyncFoundation::Result::Success);
    assert(sync.arbitrateLock(3, 0x101, mutexAddress, 0x103) ==
           GuestSyncFoundation::LockOutcome::Blocked);
    assert(sync.arbitrateLock(2, 0x101, mutexAddress, 0x102) ==
           GuestSyncFoundation::LockOutcome::Blocked);
    assert(sync.waiterCount(mutexAddress) == 2);
    assert(sync.thread(1, thread) && thread.effectivePriority == 5); // inheritance

    // Releasing the low-priority owner transfers directly to the highest
    // priority waiter and leaves the wait bit set while another waiter remains.
    assert(sync.arbitrateUnlock(1, mutexAddress) == GuestSyncFoundation::Result::Success);
    assert(sync.mutexOwner(mutexAddress) == 2);
    assert(sync.thread(2, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(sync.thread(1, thread) && thread.effectivePriority == 30);
    assert(sync.atomicLoad32(mutexAddress, observed) == GuestSyncFoundation::Result::Success);
    assert(observed == (0x102 | GuestSyncFoundation::HandleWaitMask));
    assert(sync.thread(3, thread) && thread.state == GuestSyncFoundation::ThreadState::Waiting);

    // The transferred owner releases to the remaining waiter, and the final
    // unlock clears the user lock word.
    assert(sync.arbitrateUnlock(2, mutexAddress) == GuestSyncFoundation::Result::Success);
    assert(sync.mutexOwner(mutexAddress) == 3);
    assert(sync.thread(3, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(sync.atomicLoad32(mutexAddress, observed) == GuestSyncFoundation::Result::Success);
    assert(observed == 0x103);
    assert(sync.arbitrateUnlock(3, mutexAddress) == GuestSyncFoundation::Result::Success);
    assert(sync.mutexOwner(mutexAddress) == 0);
    assert(sync.atomicLoad32(mutexAddress, observed) == GuestSyncFoundation::Result::Success);
    assert(observed == 0);

    // KThread objects are also synchronization objects. A thread handle may
    // be waited on and becomes signaled when that thread terminates.
    result = sync.waitSynchronization(4, {0x102}, GuestSyncFoundation::WaitInfinite);
    assert(result.result == GuestSyncFoundation::Result::Blocked);

    // Deadlock cycles are rejected rather than creating an unresolvable wait chain.
    constexpr uint64_t mutexA = 0x1020;
    constexpr uint64_t mutexB = 0x1024;
    assert(sync.seedMutexOwner(mutexA, 0x102, true) == GuestSyncFoundation::Result::Success);
    assert(sync.seedMutexOwner(mutexB, 0x101, true) == GuestSyncFoundation::Result::Success);
    assert(sync.arbitrateLock(2, 0x101, mutexA, 1) ==
           GuestSyncFoundation::LockOutcome::Blocked);
    assert(sync.arbitrateLock(1, 0x102, mutexB, 2) ==
           GuestSyncFoundation::LockOutcome::Deadlock);
    assert(sync.terminateThread(2));
    assert(sync.mutexOwner(mutexA) == 1);
    assert(sync.thread(4, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(thread.lastResult == GuestSyncFoundation::Result::Success && thread.lastIndex == 0);
    assert(sync.arbitrateUnlock(1, mutexA) == GuestSyncFoundation::Result::Success);

    // Exiting a blocked mutex waiter removes it without changing the owner.
    constexpr uint64_t terminateAddress = 0x1030;
    assert(sync.seedMutexOwner(terminateAddress, 1, true) == GuestSyncFoundation::Result::Success);
    assert(sync.arbitrateLock(4, 0x101, terminateAddress, 0x104) ==
           GuestSyncFoundation::LockOutcome::Blocked);
    assert(sync.waiterCount(terminateAddress) == 1);
    assert(sync.terminateThread(4));
    assert(sync.waiterCount(terminateAddress) == 0);
    assert(sync.mutexOwner(terminateAddress) == 1);

    // Exiting an owner transfers the lock to the highest-priority surviving
    // waiter and removes the terminating thread from the handle-backed registry.
    assert(sync.arbitrateLock(3, 0x101, terminateAddress, 0x103) ==
           GuestSyncFoundation::LockOutcome::Blocked);
    assert(sync.arbitrateLock(5, 0x101, terminateAddress, 0x105) ==
           GuestSyncFoundation::LockOutcome::Blocked);
    assert(sync.terminateThread(1));
    assert(sync.mutexOwner(terminateAddress) == 5);
    assert(sync.thread(5, thread) && thread.state == GuestSyncFoundation::ThreadState::Ready);
    assert(sync.waiterCount(terminateAddress) == 1);
    assert(sync.arbitrateUnlock(5, terminateAddress) == GuestSyncFoundation::Result::Success);
    assert(sync.mutexOwner(terminateAddress) == 3);
    assert(sync.arbitrateUnlock(3, terminateAddress) == GuestSyncFoundation::Result::Success);

    // A reset drops all process-scoped handles, objects, waiter registrations
    // and ownership metadata; old handles can no longer resolve.
    assert(sync.handleCount() > 0 && sync.threadCount() == 5);
    sync.reset();
    assert(sync.handleCount() == 0 && sync.threadCount() == 0);
    assert(!sync.hasHandle(0x101));
    return 0;
}
