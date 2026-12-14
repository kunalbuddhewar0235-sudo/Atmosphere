#include "guest_process_sync_runtime.h"

#include <cassert>
#include <condition_variable>
#include <cstdint>
#include <memory>
#include <mutex>
#include <thread>
#include <vector>

namespace {
class BlockingEndpoint final : public peanuts::runtime::GuestIpcServiceEndpoint {
public:
    bool dispatch(const uint8_t*, size_t, std::vector<uint8_t>& reply) override {
        std::unique_lock<std::mutex> lock(mutex_);
        entered_ = true;
        condition_.notify_all();
        condition_.wait(lock, [&] { return released_; });
        reply = {0xA1, 0xB2};
        return true;
    }
    void waitUntilEntered() {
        std::unique_lock<std::mutex> lock(mutex_);
        condition_.wait(lock, [&] { return entered_; });
    }
    void release() {
        std::lock_guard<std::mutex> lock(mutex_);
        released_ = true;
        condition_.notify_all();
    }
private:
    std::mutex mutex_;
    std::condition_variable condition_;
    bool entered_ = false;
    bool released_ = false;
};
}

int main() {
    using Runtime = peanuts::runtime::GuestProcessSyncRuntime;
    using Result = Runtime::ServiceSessionResult;

    Runtime runtime;
    assert(runtime.createProcessRecordWithId(77));
    assert(runtime.startProcessById(77));

    Runtime::Handle eventHandle = 0;
    Runtime::Handle processHandle = 0;
    Runtime::Handle threadHandle = 0;
    assert(runtime.createEvent(eventHandle));
    assert(runtime.openProcessHandle(77, processHandle));
    assert(runtime.registerProcessThread(77, 0x55, threadHandle));
    assert(eventHandle != 0 && processHandle != 0 && threadHandle != 0);
    assert(eventHandle != processHandle && eventHandle != threadHandle &&
           processHandle != threadHandle);

    auto endpoint = std::make_shared<BlockingEndpoint>();
    Runtime::Handle serviceHandle = 0;
    assert(runtime.openServiceSession(77, endpoint, serviceHandle) == Result::Success);
    assert(serviceHandle != 0);
    // Service sessions, thread handles, process handles and events all draw
    // from the same KHandleTable allocator/generation namespace.
    assert(serviceHandle != eventHandle && serviceHandle != processHandle &&
           serviceHandle != threadHandle);
    assert(runtime.serviceSessionCount(77) == 1);
    assert(runtime.serviceSessionCount(88) == 0);
    assert(runtime.closeServiceSession(88, serviceHandle) == Result::InvalidOwner);

    std::shared_ptr<peanuts::runtime::GuestServiceSession> session;
    std::shared_ptr<peanuts::runtime::GuestServiceSession> wrongOwnerSession;
    std::shared_ptr<peanuts::runtime::GuestServiceSession> eventSession;
    assert(runtime.lookupServiceSession(77, serviceHandle, session));
    assert(session);
    assert(!runtime.lookupServiceSession(88, serviceHandle, wrongOwnerSession));
    assert(!wrongOwnerSession); // failed lookup does not publish an old result
    assert(!runtime.lookupServiceSession(77, eventHandle, eventSession));
    assert(!eventSession);

    bool requestSucceeded = false;
    std::thread worker([&] {
        const uint8_t request[] = {0x11, 0x22};
        std::vector<uint8_t> reply;
        requestSucceeded =
            session->sendSyncRequest(request, sizeof(request), reply) ==
            peanuts::runtime::GuestServiceSession::Result::Success;
        assert(reply == std::vector<uint8_t>({0xA1, 0xB2}));
    });
    endpoint->waitUntilEntered();
    assert(runtime.closeServiceSession(77, serviceHandle) == Result::SessionBusy);
    assert(runtime.serviceSessionCount(77) == 1);
    endpoint->release();
    worker.join();
    assert(requestSucceeded);
    assert(runtime.closeServiceSession(77, serviceHandle) == Result::Success);
    assert(runtime.serviceSessionCount(77) == 0);
    assert(!runtime.lookupServiceSession(77, serviceHandle, session));
    assert(runtime.closeServiceSession(77, serviceHandle) == Result::InvalidHandle);

    // Reopening uses the same table allocator and a fresh generation, so a
    // closed service handle cannot alias a thread/event/process handle.
    auto secondEndpoint = std::make_shared<BlockingEndpoint>();
    Runtime::Handle secondHandle = 0;
    assert(runtime.openServiceSession(77, secondEndpoint, secondHandle) == Result::Success);
    assert(secondHandle != serviceHandle && secondHandle != eventHandle &&
           secondHandle != processHandle && secondHandle != threadHandle);
    assert(runtime.closeHandle(secondHandle));
    assert(runtime.serviceSessionCount(77) == 0);
    assert(runtime.handleCount() == 3); // original event/process/thread handles remain

    // Duplicated service-session handles remain process-owned. Closing one
    // alias releases only that handle; closing the final alias closes the
    // service object and removes the ownership record.
    auto aliasEndpoint = std::make_shared<BlockingEndpoint>();
    Runtime::Handle originalServiceHandle = 0;
    Runtime::Handle duplicateServiceHandle = 0;
    assert(runtime.openServiceSession(
        77, aliasEndpoint, originalServiceHandle) == Result::Success);
    assert(runtime.duplicateHandle(originalServiceHandle, duplicateServiceHandle));
    assert(duplicateServiceHandle != 0 &&
           duplicateServiceHandle != originalServiceHandle);
    assert(runtime.serviceSessionCount(77) == 1);
    std::shared_ptr<peanuts::runtime::GuestServiceSession> duplicateSession;
    assert(runtime.lookupServiceSession(77, duplicateServiceHandle, duplicateSession));
    assert(duplicateSession);
    assert(runtime.closeHandle(originalServiceHandle));
    assert(runtime.serviceSessionCount(77) == 1);
    assert(!runtime.lookupServiceSession(77, originalServiceHandle, session));
    assert(runtime.lookupServiceSession(77, duplicateServiceHandle, duplicateSession));
    assert(runtime.closeHandle(duplicateServiceHandle));
    assert(runtime.serviceSessionCount(77) == 0);
    assert(!runtime.lookupServiceSession(77, duplicateServiceHandle, duplicateSession));

    // Process termination can race an in-flight request. The first attempt
    // transitions the process to Exited but leaves its busy session intact;
    // a repeated call must retry cleanup while still reporting no new exit.
    auto thirdEndpoint = std::make_shared<BlockingEndpoint>();
    Runtime::Handle thirdServiceHandle = 0;
    assert(runtime.openServiceSession(77, thirdEndpoint, thirdServiceHandle) ==
           Result::Success);
    Runtime::Handle thirdServiceAlias = 0;
    assert(runtime.duplicateHandle(thirdServiceHandle, thirdServiceAlias));
    assert(runtime.serviceSessionCount(77) == 1);
    std::shared_ptr<peanuts::runtime::GuestServiceSession> thirdSession;
    assert(runtime.lookupServiceSession(77, thirdServiceHandle, thirdSession));
    bool thirdRequestSucceeded = false;
    std::thread inFlightWorker([&] {
        const uint8_t request[] = {0x33};
        std::vector<uint8_t> reply;
        thirdRequestSucceeded =
            thirdSession->sendSyncRequest(request, sizeof(request), reply) ==
            peanuts::runtime::GuestServiceSession::Result::Success;
    });
    thirdEndpoint->waitUntilEntered();
    assert(!runtime.terminateProcessById(77));
    assert(runtime.serviceSessionCount(77) == 1);
    thirdEndpoint->release();
    inFlightWorker.join();
    assert(thirdRequestSucceeded);
    assert(!runtime.terminateProcessById(77)); // retries cleanup, not the terminal transition
    assert(runtime.serviceSessionCount(77) == 0);
    std::shared_ptr<peanuts::runtime::GuestServiceSession> terminatedSession;
    assert(!runtime.lookupServiceSession(77, thirdServiceHandle, terminatedSession));
    assert(!runtime.lookupServiceSession(77, thirdServiceAlias, terminatedSession));
    assert(!runtime.lookupServiceSession(77, serviceHandle, terminatedSession));
    assert(runtime.handleCount() == 3);

    runtime.reset();
    assert(runtime.handleCount() == 0);
    assert(runtime.processCount() == 0);
    return 0;
}
