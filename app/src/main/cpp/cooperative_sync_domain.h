#pragma once

#include "guest_address_space.h"

#include <cstdint>
#include <deque>
#include <map>
#include <mutex>
#include <set>
#include <vector>

namespace peanuts::runtime {

// Deterministic synchronization model for serialized cooperative guest slices.
// It is not a Horizon kernel object or a host-thread blocking primitive.
class CooperativeSyncDomain {
public:
    enum class LockResult : uint8_t { Acquired, Blocked, Invalid, Deadlock };
    enum class AtomicResult : uint8_t { Ok, InvalidAddress, UnsupportedWidth };

    struct WakeResult {
        bool ok = false;
        uint64_t threadId = 0;
    };

    struct CancellationResult {
        bool ok = false;
        std::vector<uint64_t> awakenedThreads;
    };

    LockResult lockMutex(uint64_t mutexId, uint64_t threadId) {
        if (mutexId == 0 || threadId == 0 || blocked_.count(threadId)) return LockResult::Invalid;
        auto& mutex = mutexes_[mutexId];
        if (mutex.owner == 0) {
            mutex.owner = threadId;
            return LockResult::Acquired;
        }
        if (mutex.owner == threadId) return LockResult::Deadlock;
        if (contains(mutex.waiters, threadId)) return LockResult::Invalid;
        if (wouldDeadlock(threadId, mutex.owner)) return LockResult::Deadlock;
        mutex.waiters.push_back(threadId);
        waitingMutex_[threadId] = mutexId;
        blocked_.insert(threadId);
        return LockResult::Blocked;
    }

    WakeResult unlockMutex(uint64_t mutexId, uint64_t threadId) {
        auto it = mutexes_.find(mutexId);
        if (mutexId == 0 || threadId == 0 || it == mutexes_.end() ||
            it->second.owner != threadId) return {};
        const auto wake = handoff(it->first, it->second);
        // An unowned mutex with no waiters has no synchronization state.
        // Reclaim its map node so one-shot mutex IDs do not accumulate.
        if (wake.ok && it->second.owner == 0 && it->second.waiters.empty())
            mutexes_.erase(it);
        return wake;
    }

    bool waitCondition(uint64_t conditionId, uint64_t mutexId, uint64_t threadId,
                       WakeResult* releasedWake = nullptr) {
        if (releasedWake) *releasedWake = {};
        if (conditionId == 0 || mutexId == 0 || threadId == 0 ||
            blocked_.count(threadId)) return false;
        auto mutex = mutexes_.find(mutexId);
        if (mutex == mutexes_.end() || mutex->second.owner != threadId) return false;
        conditions_[conditionId].push_back({threadId, mutexId});
        blocked_.insert(threadId);
        const auto released = unlockMutex(mutexId, threadId);
        if (!released.ok) {
            conditions_[conditionId].pop_back();
            blocked_.erase(threadId);
            return false;
        }
        if (releasedWake) *releasedWake = released;
        return true;
    }

    WakeResult signalCondition(uint64_t conditionId) {
        auto it = conditions_.find(conditionId);
        if (conditionId == 0 || it == conditions_.end() || it->second.empty()) return {};
        const auto waiter = it->second.front();
        it->second.pop_front();
        // Empty condition queues carry no state. Reclaim their map node so a
        // long-lived process that uses many one-shot condition IDs does not
        // retain one allocation per condition until process reset.
        if (it->second.empty()) conditions_.erase(it);
        // A signaled condition waiter must reacquire its mutex before it is runnable.
        auto& mutex = mutexes_[waiter.mutexId];
        if (mutex.owner == 0) {
            mutex.owner = waiter.threadId;
            waitingMutex_.erase(waiter.threadId);
            blocked_.erase(waiter.threadId);
            return {true, waiter.threadId};
        }
        if (contains(mutex.waiters, waiter.threadId))
            return {false, 0};
        mutex.waiters.push_back(waiter.threadId);
        waitingMutex_[waiter.threadId] = waiter.mutexId;
        return {true, 0};
    }

    bool cancelConditionWait(uint64_t conditionId, uint64_t threadId,
                             WakeResult* reacquiredWake = nullptr) {
        if (reacquiredWake) *reacquiredWake = {};
        auto it = conditions_.find(conditionId);
        if (it == conditions_.end()) return false;
        auto& queue = it->second;
        for (auto waiter = queue.begin(); waiter != queue.end(); ++waiter) {
            if (waiter->threadId == threadId) {
                const auto mutexId = waiter->mutexId;
                queue.erase(waiter);
                if (queue.empty()) conditions_.erase(it);
                auto& mutex = mutexes_[mutexId];
                if (mutex.owner == 0) {
                    mutex.owner = threadId;
                    waitingMutex_.erase(threadId);
                    blocked_.erase(threadId);
                    if (reacquiredWake) *reacquiredWake = {true, threadId};
                } else {
                    if (contains(mutex.waiters, threadId)) return false;
                    mutex.waiters.push_back(threadId);
                    waitingMutex_[threadId] = mutexId;
                    if (reacquiredWake) *reacquiredWake = {true, 0};
                }
                return true;
            }
        }
        return false;
    }

    // Remove a terminating guest thread from every wait structure. If it
    // owned mutexes, directly hand each mutex to its first still-valid FIFO
    // waiter and report those newly runnable threads to the scheduler.
    // Reserve all wake notifications before a caller performs an irreversible
    // operation such as terminating the guest executor thread. This method is
    // intentionally state-neutral so callers can abort safely if allocation fails.
    bool prepareThreadTermination(uint64_t threadId, CancellationResult& result) const {
        result.ok = false;
        result.awakenedThreads.clear();
        if (threadId == 0) return false;

        size_t wakeCapacity = 0;
        for (const auto& entry : mutexes_) {
            if (entry.second.owner == threadId && !entry.second.waiters.empty())
                ++wakeCapacity;
        }
        try {
            result.awakenedThreads.reserve(wakeCapacity);
        } catch (...) {
            return false;
        }
        return true;
    }

    // Commit a previously prepared termination. The capacity check happens
    // before any synchronization-state mutation; after it passes, handoff
    // notifications fit in the reserved vector without allocation.
    bool terminateThread(uint64_t threadId, CancellationResult& result) {
        result.ok = false;
        if (threadId == 0) return false;

        size_t wakeCapacity = 0;
        for (const auto& entry : mutexes_) {
            if (entry.second.owner == threadId && !entry.second.waiters.empty())
                ++wakeCapacity;
        }
        if (result.awakenedThreads.capacity() < wakeCapacity) return false;
        result.awakenedThreads.clear();

        for (auto condition = conditions_.begin(); condition != conditions_.end();) {
            auto& waiters = condition->second;
            for (auto waiter = waiters.begin(); waiter != waiters.end();) {
                if (waiter->threadId == threadId) waiter = waiters.erase(waiter);
                else ++waiter;
            }
            if (waiters.empty()) condition = conditions_.erase(condition);
            else ++condition;
        }

        for (auto& entry : mutexes_) {
            auto& waiters = entry.second.waiters;
            for (auto waiter = waiters.begin(); waiter != waiters.end();) {
                if (*waiter == threadId) waiter = waiters.erase(waiter);
                else ++waiter;
            }
        }
        waitingMutex_.erase(threadId);
        blocked_.erase(threadId);

        for (auto mutex = mutexes_.begin(); mutex != mutexes_.end();) {
            if (mutex->second.owner != threadId) {
                ++mutex;
                continue;
            }
            mutex->second.owner = 0;
            const auto wake = handoff(mutex->first, mutex->second);
            if (!wake.ok) return false;
            if (wake.threadId != 0) result.awakenedThreads.push_back(wake.threadId);
            if (mutex->second.owner == 0 && mutex->second.waiters.empty())
                mutex = mutexes_.erase(mutex);
            else
                ++mutex;
        }
        result.ok = true;
        return true;
    }

    // Convenience path for callers that do not have an earlier irreversible
    // step. Scheduler-driven termination must use the prepare/commit overloads.
    CancellationResult terminateThread(uint64_t threadId) {
        CancellationResult result{};
        if (!prepareThreadTermination(threadId, result)) return result;
        (void)terminateThread(threadId, result);
        return result;
    }

    // Synchronization objects and wait registrations are process-local.
    void reset() {
        mutexes_.clear();
        conditions_.clear();
        blocked_.clear();
        waitingMutex_.clear();
    }

    bool isBlocked(uint64_t threadId) const { return blocked_.count(threadId) != 0; }
    uint64_t mutexOwner(uint64_t mutexId) const {
        const auto it = mutexes_.find(mutexId);
        return it == mutexes_.end() ? 0 : it->second.owner;
    }
    size_t mutexWaiterCount(uint64_t mutexId) const {
        const auto it = mutexes_.find(mutexId);
        return it == mutexes_.end() ? 0 : it->second.waiters.size();
    }
    size_t mutexEntryCountForTesting() const { return mutexes_.size(); }
    size_t conditionWaiterCount(uint64_t conditionId) const {
        const auto it = conditions_.find(conditionId);
        return it == conditions_.end() ? 0 : it->second.size();
    }
    size_t conditionEntryCountForTesting() const { return conditions_.size(); }

    // Serialized 32/64-bit guest-memory atomics. The domain lock supplies a
    // single deterministic linearization point; this does not emulate LDAXR/STXR.
    AtomicResult atomicLoad(peanuts::cpu::GuestAddressSpace& memory,
                            uint64_t address, size_t width, uint64_t& value) {
        std::lock_guard<std::mutex> guard(atomicMutex_);
        if (!validAtomicAddress(address, width)) return width == 4 || width == 8
            ? AtomicResult::InvalidAddress : AtomicResult::UnsupportedWidth;
        uint8_t bytes[8]{};
        if (!memory.read(address, bytes, width)) return AtomicResult::InvalidAddress;
        value = decode(bytes, width);
        return AtomicResult::Ok;
    }

    AtomicResult atomicStore(peanuts::cpu::GuestAddressSpace& memory,
                             uint64_t address, size_t width, uint64_t value) {
        std::lock_guard<std::mutex> guard(atomicMutex_);
        if (!validAtomicAddress(address, width)) return width == 4 || width == 8
            ? AtomicResult::InvalidAddress : AtomicResult::UnsupportedWidth;
        uint8_t bytes[8]{};
        encode(bytes, width, value);
        return memory.write(address, bytes, width) ? AtomicResult::Ok : AtomicResult::InvalidAddress;
    }

    AtomicResult compareExchange(peanuts::cpu::GuestAddressSpace& memory,
                                 uint64_t address, size_t width, uint64_t& expected,
                                 uint64_t desired, bool& exchanged) {
        std::lock_guard<std::mutex> guard(atomicMutex_);
        exchanged = false;
        if (!validAtomicAddress(address, width)) return width == 4 || width == 8
            ? AtomicResult::InvalidAddress : AtomicResult::UnsupportedWidth;
        uint8_t bytes[8]{};
        if (!memory.read(address, bytes, width)) return AtomicResult::InvalidAddress;
        const uint64_t current = decode(bytes, width);
        const uint64_t mask = width == 4 ? 0xffffffffull : UINT64_MAX;
        if (current == (expected & mask)) {
            encode(bytes, width, desired & mask);
            if (!memory.write(address, bytes, width)) return AtomicResult::InvalidAddress;
            exchanged = true;
        } else {
            expected = current;
        }
        return AtomicResult::Ok;
    }

private:
    struct MutexState { uint64_t owner = 0; std::deque<uint64_t> waiters; };
    struct ConditionWaiter { uint64_t threadId; uint64_t mutexId; };
    bool wouldDeadlock(uint64_t requester, uint64_t owner) const {
        std::set<uint64_t> visited;
        while (owner != 0 && visited.insert(owner).second) {
            if (owner == requester) return true;
            const auto waiting = waitingMutex_.find(owner);
            if (waiting == waitingMutex_.end()) return false;
            const auto mutex = mutexes_.find(waiting->second);
            if (mutex == mutexes_.end()) return false;
            owner = mutex->second.owner;
        }
        return false;
    }
    WakeResult handoff(uint64_t mutexId, MutexState& mutex) {
        while (!mutex.waiters.empty()) {
            const uint64_t next = mutex.waiters.front();
            mutex.waiters.pop_front();
            const auto waiting = waitingMutex_.find(next);
            if (waiting == waitingMutex_.end() || waiting->second != mutexId ||
                blocked_.count(next) == 0) {
                if (waiting != waitingMutex_.end()) waitingMutex_.erase(waiting);
                blocked_.erase(next);
                continue;
            }
            waitingMutex_.erase(waiting);
            blocked_.erase(next);
            mutex.owner = next; // direct ownership handoff; no unlocked race window
            return {true, next};
        }
        mutex.owner = 0;
        return {true, 0};
    }

    static bool contains(const std::deque<uint64_t>& queue, uint64_t id) {
        for (const auto value : queue) if (value == id) return true;
        return false;
    }
    static bool validAtomicAddress(uint64_t address, size_t width) {
        return (width == 4 || width == 8) && (address % width) == 0;
    }
    static uint64_t decode(const uint8_t* bytes, size_t width) {
        uint64_t value = 0;
        for (size_t i = 0; i < width; ++i) value |= uint64_t{bytes[i]} << (i * 8);
        return value;
    }
    static void encode(uint8_t* bytes, size_t width, uint64_t value) {
        for (size_t i = 0; i < width; ++i) bytes[i] = static_cast<uint8_t>(value >> (i * 8));
    }

    std::map<uint64_t, MutexState> mutexes_;
    std::map<uint64_t, std::deque<ConditionWaiter>> conditions_;
    std::set<uint64_t> blocked_;
    std::map<uint64_t, uint64_t> waitingMutex_;
    std::mutex atomicMutex_;
};

} // namespace peanuts::runtime
