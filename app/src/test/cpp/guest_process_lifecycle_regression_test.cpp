#include "guest_process_sync_runtime.h"

#include <cassert>
#include <memory>

using peanuts::runtime::GuestProcessSyncObject;

int main() {
    GuestProcessSyncObject process(1, 42, false);
    assert(process.processId() == 42);
    assert(process.processState() == GuestProcessSyncObject::State::Created);
    assert(!process.isSignaled());

    // Start is a one-way Created -> Running transition and publishes a
    // resettable state-change notification.
    assert(process.start());
    assert(process.processState() == GuestProcessSyncObject::State::Running);
    assert(process.isSignaled());
    assert(!process.start());
    assert(process.resetStateChangeSignal());
    assert(!process.isSignaled());

    // Termination is terminal. A reset request must never make an exited
    // process appear unsignaled to a waiter.
    assert(process.terminate());
    assert(process.processState() == GuestProcessSyncObject::State::Exited);
    assert(process.isExited());
    assert(process.isSignaled());
    assert(!process.resetStateChangeSignal());
    assert(process.isSignaled());
    assert(!process.terminate());

    // Construction with an initially signaled state preserves the same
    // terminal semantics even when ResetSignal is attempted before exit.
    GuestProcessSyncObject initiallySignaled(2, 43, true);
    assert(initiallySignaled.isSignaled());
    assert(initiallySignaled.resetStateChangeSignal());
    assert(!initiallySignaled.isSignaled());
    assert(initiallySignaled.terminate());
    assert(initiallySignaled.isSignaled());
    assert(!initiallySignaled.resetStateChangeSignal());
    assert(initiallySignaled.isSignaled());
    return 0;
}
