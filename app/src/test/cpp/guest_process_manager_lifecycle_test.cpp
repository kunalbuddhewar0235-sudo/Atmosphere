#include "guest_process_manager.h"
#include <cassert>
#include <cstdint>
#include <new>
#include <utility>
using peanuts::runtime::GuestProcessManager;
using peanuts::runtime::GuestProcessToken;
int main() {
    GuestProcessManager manager, unrelatedManager;
    GuestProcessToken token;
    assert(!static_cast<bool>(token));
    assert(manager.createProcess(token));
    const uint64_t firstProcessId = token.processId();
    assert(firstProcessId != 0 && static_cast<bool>(token));
    assert(manager.processCount() == 1);
    GuestProcessManager::State state{};
    assert(manager.processState(firstProcessId, state));
    assert(state == GuestProcessManager::State::Created);
    assert(!unrelatedManager.startProcess(token));
    assert(!unrelatedManager.terminateProcess(token));
    assert(!unrelatedManager.releaseProcess(token));
    assert(manager.processCount() == 1 && !manager.createProcess(token));
    assert(manager.startProcess(token) && !manager.startProcess(token));
    assert(manager.processState(firstProcessId, state) && state == GuestProcessManager::State::Running);
    assert(!manager.releaseProcess(token));
    GuestProcessToken movedToken(std::move(token));
    assert(!static_cast<bool>(token) && token.processId() == 0);
    assert(static_cast<bool>(movedToken) && movedToken.processId() == firstProcessId);
    assert(!manager.terminateProcess(token));
    assert(manager.terminateProcess(movedToken) && !manager.terminateProcess(movedToken));
    assert(manager.processState(firstProcessId, state) && state == GuestProcessManager::State::Exited);
    assert(manager.releaseProcess(movedToken));
    assert(!static_cast<bool>(movedToken) && movedToken.processId() == 0);
    assert(!manager.processState(firstProcessId, state) && manager.processCount() == 0);

    constexpr uint64_t kCycles = 2048;
    uint64_t previousProcessId = firstProcessId;
    for (uint64_t cycle = 0; cycle < kCycles; ++cycle) {
        GuestProcessToken current;
        assert(manager.createProcess(current));
        const uint64_t processId = current.processId();
        assert(processId > previousProcessId); previousProcessId = processId;
        assert(manager.processCount() == 1);
        assert(manager.processState(processId, state) && state == GuestProcessManager::State::Created);
        assert(manager.startProcess(current));
        assert(manager.processState(processId, state) && state == GuestProcessManager::State::Running);
        assert(manager.terminateProcess(current));
        assert(manager.processState(processId, state) && state == GuestProcessManager::State::Exited);
        assert(manager.releaseProcess(current));
        assert(!static_cast<bool>(current) && manager.processCount() == 0);
        assert(!manager.processState(processId, state));
    }

    // Force address and PID reuse: identity, not pointer/PID, must reject token.
    alignas(GuestProcessManager) unsigned char storage[sizeof(GuestProcessManager)];
    GuestProcessToken staleToken, replacementToken;
    auto* first = new (storage) GuestProcessManager();
    assert(first->createProcess(staleToken) && staleToken.processId() == 1);
    first->~GuestProcessManager();
    auto* replacement = new (storage) GuestProcessManager();
    assert(replacement->createProcess(replacementToken) && replacementToken.processId() == 1);
    assert(!replacement->startProcess(staleToken));
    assert(!replacement->terminateProcess(staleToken));
    assert(!replacement->releaseProcess(staleToken));
    assert(replacement->startProcess(replacementToken));
    assert(replacement->terminateProcess(replacementToken));
    assert(replacement->releaseProcess(replacementToken));
    replacement->~GuestProcessManager();
    return 0;
}
