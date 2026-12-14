#include "guest_process_manager.h"

#include <cassert>
#include <cstdint>
#include <new>
#include <utility>

using peanuts::runtime::GuestProcessManager;
using peanuts::runtime::GuestProcessToken;

int main() {
    GuestProcessManager manager;
    GuestProcessManager unrelatedManager;
    GuestProcessToken token;
    assert(!static_cast<bool>(token));
    assert(manager.createProcess(token));
    const uint64_t firstProcessId = token.processId();
    assert(firstProcessId != 0);
    assert(static_cast<bool>(token));
    assert(manager.processCount() == 1);

    GuestProcessManager::State state{};
    assert(manager.processState(firstProcessId, state));
    assert(state == GuestProcessManager::State::Created);
    assert(!unrelatedManager.startProcess(token));
    assert(!unrelatedManager.terminateProcess(token));
    assert(!unrelatedManager.releaseProcess(token));
    assert(manager.processCount() == 1);
    assert(!manager.createProcess(token));

    assert(manager.startProcess(token));
    assert(!manager.startProcess(token));
    assert(manager.processState(firstProcessId, state));
    assert(state == GuestProcessManager::State::Running);
    assert(!manager.releaseProcess(token));
    assert(manager.processCount() == 1);

    GuestProcessToken movedToken(std::move(token));
    assert(!static_cast<bool>(token));
    assert(token.processId() == 0);
    assert(static_cast<bool>(movedToken));
    assert(movedToken.processId() == firstProcessId);
    assert(!manager.terminateProcess(token));
    assert(manager.terminateProcess(movedToken));
    assert(!manager.terminateProcess(movedToken));
    assert(manager.processState(firstProcessId, state));
    assert(state == GuestProcessManager::State::Exited);
    assert(manager.releaseProcess(movedToken));
    assert(!static_cast<bool>(movedToken));
    assert(movedToken.processId() == 0);
    assert(!manager.processState(firstProcessId, state));
    assert(manager.processCount() == 0);

    constexpr uint64_t kCycles = 2048;
    uint64_t previousProcessId = firstProcessId;
    for (uint64_t cycle = 0; cycle < kCycles; ++cycle) {
        GuestProcessToken current;
        assert(manager.createProcess(current));
        const uint64_t processId = current.processId();
        assert(processId > previousProcessId);
        previousProcessId = processId;
        assert(manager.processCount() == 1);
        assert(manager.processState(processId, state));
        assert(state == GuestProcessManager::State::Created);
        assert(manager.startProcess(current));
        assert(manager.processState(processId, state));
        assert(state == GuestProcessManager::State::Running);
        assert(manager.terminateProcess(current));
        assert(manager.processState(processId, state));
        assert(state == GuestProcessManager::State::Exited);
        assert(manager.releaseProcess(current));
        assert(!static_cast<bool>(current));
        assert(manager.processCount() == 0);
        assert(!manager.processState(processId, state));
    }

    // Reuse the exact manager storage address and PID to reproduce the ABA case.
    alignas(GuestProcessManager) unsigned char storage[sizeof(GuestProcessManager)];
    GuestProcessToken staleToken;
    auto* firstAtAddress = new (storage) GuestProcessManager();
    assert(firstAtAddress->createProcess(staleToken));
    const uint64_t reusedPid = staleToken.processId();
    assert(reusedPid == 1);
    firstAtAddress->~GuestProcessManager();

    auto* secondAtSameAddress = new (storage) GuestProcessManager();
    GuestProcessToken freshToken;
    assert(secondAtSameAddress->createProcess(freshToken));
    assert(freshToken.processId() == reusedPid);
    assert(!secondAtSameAddress->startProcess(staleToken));
    assert(!secondAtSameAddress->terminateProcess(staleToken));
    assert(!secondAtSameAddress->releaseProcess(staleToken));
    assert(secondAtSameAddress->processState(reusedPid, state));
    assert(state == GuestProcessManager::State::Created);
    assert(secondAtSameAddress->startProcess(freshToken));
    assert(secondAtSameAddress->terminateProcess(freshToken));
    assert(secondAtSameAddress->releaseProcess(freshToken));
    secondAtSameAddress->~GuestProcessManager();
    return 0;
}
