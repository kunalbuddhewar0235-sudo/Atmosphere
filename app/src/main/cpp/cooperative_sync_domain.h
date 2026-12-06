#pragma once

#include "guest_address_space.h"

#include <cstdint>
#include <deque>
#include <map>
#include <mutex>
#include <set>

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

    LockResult lockMutex(uint64_t mutexId, uint64_t threadId) {
        if (mutexId == 0 || threadId == 0 || blocked_.count(threadId)) return LockResult::Invalid;
        auto& mutex = mutexes_[mutexId];
        if (mutex.owner == 0) {
            mutex.owner = threadId;
            return LockResult::Acquired;
        }
        if (mutex.owner == threadId) return LockResult::Deadlock;
        if (contains(mutex.waiters, threadId)) return LockResult::Invalid;
        mutex.waiters.push_back(threadId);
        blocked_.insert(threadId);
        return LockResult::Blocked;
    }

    WakeResult unlockMutex(uint64_t mutexId, uint64_t threadId) {
        auto it = mutexes_.find(mutexId);
        if (mutexId == 0 || threadId == 0 || it == mutexes_.end() ||
            it->second.owner != threadId) return {};
        auto& mutex = it->second;
        if (mutex.waiters.empty()) {
            mutex.owner = 0;
            return {true, 0};
        }
        const uint64_t next = mutex.waiters.front();
        mutex.waiters.pop_front();
        mutex.owner = next; // direct ownership handoff; no unlocked race window
        blocked_.erase(next);
        return {true, next};
    }

    bool waitCondition(uint64_t conditionId, uint64_t mutexId, uint64_t threadId) {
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
        return true;
    }

    WakeResult signalCondition(uint64_t conditionId) {
        auto it = conditions_.find(conditionId);
        if (conditionId == 0 || it == conditions_.end() || it->second.empty()) return {};
        const auto waiter = it->second.front();
        it->second.pop_front();
        // A signaled condition waiter must reacquire its mutex before it is runnable.
        auto& mutex = mutexes_[waiter.mutexId];
        if (mutex.owner == 0) {
            mutex.owner = waiter.threadId;
            blocked_.erase(waiter.threadId);
            return {true, waiter.threadId};
        }
        mutex.waiters.push_back(waiter.threadId);
        return {true, 0};
    }

    bool cancelConditionWait(uint64_t conditionId, uint64_t threadId) {
        auto it = conditions_.find(conditionId);
        if (it == conditions_.end()) return false;
        auto& queue = it->second;
        for (auto waiter = queue.begin(); waiter != queue.end(); ++waiter) {
            if (waiter->threadId == threadId) {
                const auto mutexId = waiter->mutexId;
                queue.erase(waiter);
                auto& mutex = mutexes_[mutexId];
                if (mutex.owner == 0) {
                    mutex.owner = threadId;
                    blocked_.erase(threadId);
                } else {
                    mutex.waiters.push_back(threadId);
                }
                return true;
            }
        }
        return false;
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
    size_t conditionWaiterCount(uint64_t conditionId) const {
        const auto it = conditions_.find(conditionId);
        return it == conditions_.end() ? 0 : it->second.size();
    }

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
    std::mutex atomicMutex_;
};

} // namespace peanuts::runtime
