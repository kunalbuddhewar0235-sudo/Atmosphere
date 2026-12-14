#include "guest_service_session_table.h"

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
        reply = {0xA1};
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
    using Table = peanuts::runtime::GuestServiceSessionTable;
    using Result = Table::Result;
    Table table;
    assert(!table.bindProcess(0));
    assert(table.bindProcess(77));
    assert(!table.bindProcess(88));

    Table::Handle handle = 0;
    assert(table.open(88, std::make_shared<BlockingEndpoint>(), handle) == Result::InvalidOwner);
    assert(table.open(77, {}, handle) == Result::InvalidService);
    auto endpoint = std::make_shared<BlockingEndpoint>();
    assert(table.open(77, endpoint, handle) == Result::Success);
    assert(handle != 0 && table.count(77) == 1);
    assert(!table.lookup(88, handle));
    assert(table.lookup(77, handle));
    assert(table.close(88, handle) == Result::InvalidOwner);

    auto session = table.lookup(77, handle);
    assert(session);
    bool requestSucceeded = false;
    std::thread worker([&] {
        const uint8_t request = 0x11;
        std::vector<uint8_t> reply;
        requestSucceeded = session->sendSyncRequest(&request, 1, reply) ==
            peanuts::runtime::GuestServiceSession::Result::Success;
        assert(reply.size() == 1 && reply[0] == 0xA1);
    });
    endpoint->waitUntilEntered();
    assert(table.close(77, handle) == Result::SessionBusy);
    assert(table.count(77) == 1);
    endpoint->release();
    worker.join();
    assert(requestSucceeded);
    assert(table.close(77, handle) == Result::Success);
    assert(table.count(77) == 0);
    assert(!table.lookup(77, handle));
    assert(table.close(77, handle) == Result::InvalidHandle);

    Table::Handle previous = handle;
    for (size_t i = 0; i < 128; ++i) {
        Table::Handle current = 0;
        auto nextEndpoint = std::make_shared<BlockingEndpoint>();
        assert(table.open(77, nextEndpoint, current) == Result::Success);
        assert(current != 0 && current != previous);
        assert(table.close(77, current) == Result::Success);
        previous = current;
    }
    table.reset(77);
    assert(table.count(77) == 0);
    assert(table.bindProcess(88));
    table.reset(88);
    return 0;
}
