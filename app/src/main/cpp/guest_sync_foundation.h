#pragma once

#include "guest_address_space.h"

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <map>
#include <optional>
#include <set>
#include <unordered_map>
#include <utility>
#include <vector>

namespace peanuts::runtime {

// A serialized host-side foundation for modelling the source-audited Horizon
// synchronization contracts. It is not a kernel scheduler and does not execute
// guest SVCs. Waiter selection is priority-first; sequence is only a deterministic
// tie-break for equal priorities in this test model.
class GuestSyncFoundation {
public:
    using Handle = uint32_t;
    static constexpr uint32_t HandleWaitMask = (1u << 30u);
    static constexpr size_t MaxWaitHandles = 0x40;
    static constexpr int64_t WaitInfinite = -1;

    enum class ObjectType : uint8_t { Event, Process, Session, Thread };
    enum class ThreadState : uint8_t { Ready, Waiting, Exited };
    enum class WaitKind : uint8_t { None, SynchronizationObjects, MutexArbitration };
    enum class Result : uint8_t {
        Success, Blocked, TimedOut, Cancelled, InvalidHandle, InvalidArgument,
        InvalidAddress, InvalidState, Deadlock, Terminated
    };

    struct WaitResult {
        Result result = Result::InvalidState;
        int32_t index = -1;
    };

    struct ThreadSnapshot {
        uint64_t id = 0;
        Handle handle = 0;
        int32_t basePriority = 0;
        int32_t effectivePriority = 0;
        ThreadState state = ThreadState::Ready;
        WaitKind waitKind = WaitKind::None;
        bool waitCancellable = false;
        bool pendingCancellation = false;
        uint64_t waitAddress = 0;
        uint64_t waitOwnerThread = 0;
        Result lastResult = Result::Success;
        int32_t lastIndex = -1;
    };

    explicit GuestSyncFoundation(peanuts::cpu::GuestAddressSpace& memory)
        : memory_(memory) {}

    bool registerThread(uint64_t threadId, Handle handle, int32_t priority) {
        if (threadId == 0 || handle == 0 || handles_.count(handle) ||
            threads_.count(threadId)) return false;
        ThreadInfo info{};
        info.id = threadId;
        info.handle = handle;
        info.basePriority = priority;
        info.effectivePriority = priority;
        const uint64_t objectId = nextObjectId_++;
        info.objectId = objectId;
        threads_.emplace(threadId, info);
        objects_.emplace(objectId, SyncObject{ObjectType::Thread, false});
        handles_.emplace(handle, HandleEntry{ObjectType::Thread, objectId});
        return true;
    }

    bool createWaitable(Handle handle, ObjectType type, bool signaled = false) {
        if (handle == 0 || handles_.count(handle) || type == ObjectType::Thread)
            return false;
        const uint64_t objectId = nextObjectId_++;
        objects_.emplace(objectId, SyncObject{type, signaled});
        handles_.emplace(handle, HandleEntry{type, objectId});
        return true;
    }

    bool createEvent(Handle handle, bool signaled = false) {
        return createWaitable(handle, ObjectType::Event, signaled);
    }
    bool createProcessObject(Handle handle, bool signaled = false) {
        return createWaitable(handle, ObjectType::Process, signaled);
    }
    bool createSessionObject(Handle handle, bool signaled = false) {
        return createWaitable(handle, ObjectType::Session, signaled);
    }

    bool closeHandle(Handle handle) {
        const auto it = handles_.find(handle);
        if (it == handles_.end()) return false;
        handles_.erase(it);
        // Waits retain their resolved object IDs. Existing wait registrations
        // remain valid until notified/cancelled/timed out, matching the kernel's
        // temporary object-reference lifetime during WaitSynchronization.
        return true;
    }

    bool hasHandle(Handle handle) const { return handles_.count(handle) != 0; }
    std::optional<ObjectType> handleType(Handle handle) const {
        const auto it = handles_.find(handle);
        if (it == handles_.end()) return std::nullopt;
        return it->second.type;
    }

    WaitResult waitSynchronization(uint64_t threadId,
                                   const std::vector<Handle>& handles,
                                   int64_t timeoutNs) {
        auto threadIt = threads_.find(threadId);
        if (threadIt == threads_.end()) return {Result::InvalidHandle, -1};
        auto& thread = threadIt->second;
        if (thread.state != ThreadState::Ready || thread.waitKind != WaitKind::None)
            return {Result::InvalidState, -1};
        if (handles.size() > MaxWaitHandles) return {Result::InvalidArgument, -1};

        std::vector<uint64_t> objectIds;
        objectIds.reserve(handles.size());
        for (const Handle handle : handles) {
            const auto entry = handles_.find(handle);
            if (entry == handles_.end())
                return {Result::InvalidHandle, -1};
            objectIds.push_back(entry->second.objectId);
        }

        // The kernel checks already-signaled objects and a zero timeout
        // before consuming a pending cancellation request.
        for (size_t i = 0; i < objectIds.size(); ++i) {
            const auto object = objects_.find(objectIds[i]);
            if (object != objects_.end() && object->second.signaled) {
                thread.lastResult = Result::Success;
                thread.lastIndex = static_cast<int32_t>(i);
                return {Result::Success, static_cast<int32_t>(i)};
            }
        }
        if (timeoutNs == 0) {
            thread.lastResult = Result::TimedOut;
            thread.lastIndex = -1;
            return {Result::TimedOut, -1};
        }
        if (thread.pendingCancellation) {
            thread.pendingCancellation = false;
            thread.lastResult = Result::Cancelled;
            thread.lastIndex = -1;
            return {Result::Cancelled, -1};
        }

        thread.state = ThreadState::Waiting;
        thread.waitKind = WaitKind::SynchronizationObjects;
        thread.waitCancellable = true;
        thread.waitHandles = std::move(objectIds);
        thread.deadlineNs = makeDeadline(timeoutNs);
        thread.waitSequence = nextSequence_++;
        thread.lastResult = Result::Blocked;
        thread.lastIndex = -1;
        for (const auto objectId : thread.waitHandles)
            objectWaiters_[objectId].push_back(threadId);
        sortObjectWaiters();
        return {Result::Blocked, -1};
    }

    Result signalObject(Handle handle) {
        const auto entry = handles_.find(handle);
        if (entry == handles_.end() || entry->second.type == ObjectType::Thread)
            return Result::InvalidHandle;
        auto object = objects_.find(entry->second.objectId);
        if (object == objects_.end()) return Result::InvalidHandle;
        object->second.signaled = true;
        notifyObjectSignaled(entry->second.objectId);
        return Result::Success;
    }

    Result resetObject(Handle handle) {
        const auto entry = handles_.find(handle);
        if (entry == handles_.end() ||
            (entry->second.type != ObjectType::Event &&
             entry->second.type != ObjectType::Process))
            return Result::InvalidHandle;
        auto object = objects_.find(entry->second.objectId);
        if (object == objects_.end()) return Result::InvalidHandle;
        object->second.signaled = false;
        return Result::Success;
    }

    // Source-shaped CancelSynchronization: a thread handle is required.
    // Cancellable object waits are removed now; non-cancellable waits receive
    // a pending cancel bit for a later cancellable wait boundary.
    Result cancelSynchronization(Handle threadHandle) {
        const auto entry = handles_.find(threadHandle);
        if (entry == handles_.end() || entry->second.type != ObjectType::Thread)
            return Result::InvalidHandle;
        auto threadIt = threads_.find(entry->second.objectId);
        if (threadIt == threads_.end() || threadIt->second.state == ThreadState::Exited)
            return Result::InvalidHandle;
        auto& thread = threadIt->second;
        if (thread.state == ThreadState::Waiting && thread.waitCancellable) {
            finishWait(thread, Result::Cancelled, -1);
        } else {
            thread.pendingCancellation = true;
        }
        return Result::Success;
    }

    // Guest atomic word operations use the address-space's atomic compare-write
    // primitive as the linearization point. No host std::atomic is placed over
    // guest virtual memory; guest addresses may be mapped/unmapped and permissioned.
    Result atomicLoad32(uint64_t address, uint32_t& value) {
        if ((address & 3u) != 0) return Result::InvalidAddress;
        std::array<uint8_t, 4> bytes{};
        if (!memory_.read(address, bytes.data(), bytes.size())) return Result::InvalidAddress;
        value = decode32(bytes.data());
        return Result::Success;
    }

    Result atomicStore32(uint64_t address, uint32_t value) {
        if ((address & 3u) != 0) return Result::InvalidAddress;
        std::array<uint8_t, 4> desired{};
        encode32(value, desired.data());
        std::array<uint8_t, 4> expected{};
        for (unsigned attempt = 0; attempt < 64; ++attempt) {
            if (!memory_.read(address, expected.data(), expected.size()))
                return Result::InvalidAddress;
            const auto exchanged = memory_.compareWrite(
                address, expected.data(), desired.data(), desired.size());
            if (exchanged == peanuts::cpu::GuestCompareWriteResult::Exchanged)
                return Result::Success;
            if (exchanged == peanuts::cpu::GuestCompareWriteResult::InvalidRange)
                return Result::InvalidAddress;
            // A compare mismatch is genuine contention; retry with the latest word.
        }
        return Result::InvalidState;
    }

    Result compareExchange32(uint64_t address, uint32_t& expected, uint32_t desired,
                             bool& exchanged) {
        exchanged = false;
        if ((address & 3u) != 0) return Result::InvalidAddress;
        std::array<uint8_t, 4> expectedBytes{}, desiredBytes{};
        encode32(expected, expectedBytes.data());
        encode32(desired, desiredBytes.data());
        const auto result = memory_.compareWrite(address, expectedBytes.data(),
                                                 desiredBytes.data(), desiredBytes.size());
        if (result == peanuts::cpu::GuestCompareWriteResult::InvalidRange)
            return Result::InvalidAddress;
        if (result == peanuts::cpu::GuestCompareWriteResult::Mismatch) {
            std::array<uint8_t, 4> observed{};
            if (!memory_.read(address, observed.data(), observed.size()))
                return Result::InvalidAddress;
            expected = decode32(observed.data());
            return Result::Success;
        }
        exchanged = true;
        return Result::Success;
    }

    // Test/model hook for the guest fast path: record the owner whose handle
    // has already been published into the guest mutex word by guest code.
    Result seedMutexOwner(uint64_t address, uint64_t ownerThreadId,
                          bool hasWaiters = false) {
        if ((address & 3u) != 0 || mutexOwners_.count(address) ||
            mutexWaiters_.count(address)) return Result::InvalidState;
        auto owner = threads_.find(ownerThreadId);
        if (owner == threads_.end() || owner->second.state == ThreadState::Exited)
            return Result::InvalidHandle;
        const uint32_t word = owner->second.handle |
            (hasWaiters ? HandleWaitMask : 0u);
        const auto stored = atomicStore32(address, word);
        if (stored != Result::Success) return stored;
        mutexOwners_[address] = ownerThreadId;
        recomputePriorities();
        return Result::Success;
    }

    enum class LockOutcome : uint8_t { AcquiredFastPath, Blocked, Invalid, Deadlock };
    LockOutcome arbitrateLock(uint64_t waiterThreadId, Handle ownerHandle,
                              uint64_t address, uint32_t tag) {
        (void)tag; // Preserved for audit; Mesosphere keys owner waiters by address.
        auto waiter = threads_.find(waiterThreadId);
        if (waiter == threads_.end() || waiter->second.state != ThreadState::Ready ||
            waiter->second.waitKind != WaitKind::None) return LockOutcome::Invalid;
        if ((address & 3u) != 0) return LockOutcome::Invalid;
        uint32_t word = 0;
        if (atomicLoad32(address, word) != Result::Success) return LockOutcome::Invalid;
        // Mesosphere checks the tagged user word before resolving the owner
        // thread handle. A stale/mismatched tag is an immediate success path.
        if (word != (ownerHandle | HandleWaitMask))
            return LockOutcome::AcquiredFastPath;
        if (ownerHandle == 0) return LockOutcome::Invalid;
        auto ownerHandleIt = handles_.find(ownerHandle);
        if (ownerHandleIt == handles_.end() || ownerHandleIt->second.type != ObjectType::Thread)
            return LockOutcome::Invalid;
        auto owner = threads_.find(ownerHandleIt->second.objectId);
        if (owner == threads_.end() || owner->second.state == ThreadState::Exited)
            return LockOutcome::Invalid;
        const auto knownOwner = mutexOwners_.find(address);
        if (knownOwner != mutexOwners_.end() && knownOwner->second != owner->first)
            return LockOutcome::Invalid;
        mutexOwners_[address] = owner->first;
        if (wouldDeadlock(waiterThreadId, owner->first)) return LockOutcome::Deadlock;

        auto& queue = mutexWaiters_[address];
        if (containsWaiter(queue, waiterThreadId)) return LockOutcome::Invalid;
        queue.push_back({waiterThreadId, nextSequence_++});
        waiter->second.state = ThreadState::Waiting;
        waiter->second.waitKind = WaitKind::MutexArbitration;
        waiter->second.waitCancellable = false;
        waiter->second.waitAddress = address;
        waiter->second.waitOwnerThread = owner->first;
        waiter->second.waitTag = tag;
        waiter->second.lastResult = Result::Blocked;
        waitingOwner_[waiterThreadId] = owner->first;
        recomputePriorities();
        return LockOutcome::Blocked;
    }

    Result arbitrateUnlock(uint64_t ownerThreadId, uint64_t address) {
        const auto owner = mutexOwners_.find(address);
        if ((address & 3u) != 0 || owner == mutexOwners_.end() ||
            owner->second != ownerThreadId) return Result::InvalidState;
        return releaseMutex(address, ownerThreadId);
    }

    void advanceTime(uint64_t nanoseconds) {
        virtualTimeNs_ = nanoseconds > std::numeric_limits<uint64_t>::max() - virtualTimeNs_
            ? std::numeric_limits<uint64_t>::max() : virtualTimeNs_ + nanoseconds;
        std::vector<uint64_t> expired;
        for (const auto& entry : threads_) {
            const auto& thread = entry.second;
            if (thread.state == ThreadState::Waiting && thread.deadlineNs &&
                *thread.deadlineNs <= virtualTimeNs_) expired.push_back(thread.id);
        }
        sortThreadsByPriority(expired);
        for (const uint64_t id : expired) {
            auto it = threads_.find(id);
            if (it != threads_.end() && it->second.state == ThreadState::Waiting)
                finishWait(it->second, Result::TimedOut, -1);
        }
    }

    bool terminateThread(uint64_t threadId) {
        auto it = threads_.find(threadId);
        if (it == threads_.end() || it->second.state == ThreadState::Exited) return false;
        auto& thread = it->second;
        removeWaitRegistration(thread);
        waitingOwner_.erase(threadId);
        thread.state = ThreadState::Exited;
        thread.waitKind = WaitKind::None;
        thread.waitCancellable = false;
        thread.waitHandles.clear();
        thread.deadlineNs.reset();
        thread.waitAddress = 0;
        thread.waitOwnerThread = 0;
        thread.pendingCancellation = false;
        thread.lastResult = Result::Terminated;
        thread.lastIndex = -1;

        std::vector<uint64_t> ownedAddresses;
        for (const auto& owner : mutexOwners_)
            if (owner.second == threadId) ownedAddresses.push_back(owner.first);
        for (const auto address : ownedAddresses) {
            if (releaseMutex(address, threadId) != Result::Success) return false;
        }
        // KThread is itself a KSynchronizationObject in Mesosphere. A completed
        // thread becomes signaled for WaitSynchronization waiters.
        const auto threadObject = objects_.find(thread.objectId);
        if (threadObject != objects_.end()) {
            threadObject->second.signaled = true;
            notifyObjectSignaled(thread.objectId);
        }
        recomputePriorities();
        return true;
    }

    bool thread(uint64_t id, ThreadSnapshot& out) const {
        const auto it = threads_.find(id);
        if (it == threads_.end()) return false;
        const auto& t = it->second;
        out = {t.id, t.handle, t.basePriority, t.effectivePriority, t.state,
               t.waitKind, t.waitCancellable, t.pendingCancellation,
               t.waitAddress, t.waitOwnerThread, t.lastResult, t.lastIndex};
        return true;
    }

    bool objectSignaled(Handle handle) const {
        const auto entry = handles_.find(handle);
        if (entry == handles_.end() || entry->second.type == ObjectType::Thread) return false;
        const auto object = objects_.find(entry->second.objectId);
        return object != objects_.end() && object->second.signaled;
    }

    size_t waiterCount(uint64_t address) const {
        const auto it = mutexWaiters_.find(address);
        return it == mutexWaiters_.end() ? 0 : it->second.size();
    }

    uint64_t mutexOwner(uint64_t address) const {
        const auto it = mutexOwners_.find(address);
        return it == mutexOwners_.end() ? 0 : it->second;
    }

    uint64_t virtualTimeNs() const { return virtualTimeNs_; }
    size_t threadCount() const { return threads_.size(); }
    size_t handleCount() const { return handles_.size(); }

    void reset() {
        handles_.clear();
        objects_.clear();
        threads_.clear();
        objectWaiters_.clear();
        mutexOwners_.clear();
        mutexWaiters_.clear();
        waitingOwner_.clear();
        nextObjectId_ = 1;
        nextSequence_ = 1;
        virtualTimeNs_ = 0;
    }

private:
    struct HandleEntry { ObjectType type; uint64_t objectId; };
    struct SyncObject { ObjectType type; bool signaled; };
    struct MutexWaiter { uint64_t threadId; uint64_t sequence; };
    struct ThreadInfo {
        uint64_t id = 0;
        uint64_t objectId = 0;
        Handle handle = 0;
        int32_t basePriority = 0;
        int32_t effectivePriority = 0;
        ThreadState state = ThreadState::Ready;
        WaitKind waitKind = WaitKind::None;
        bool waitCancellable = false;
        bool pendingCancellation = false;
        std::vector<uint64_t> waitHandles;
        std::optional<uint64_t> deadlineNs;
        uint64_t waitSequence = 0;
        uint64_t waitAddress = 0;
        uint64_t waitOwnerThread = 0;
        uint32_t waitTag = 0;
        Result lastResult = Result::Success;
        int32_t lastIndex = -1;
    };

    peanuts::cpu::GuestAddressSpace& memory_;
    std::map<Handle, HandleEntry> handles_;
    std::map<uint64_t, SyncObject> objects_;
    std::map<uint64_t, ThreadInfo> threads_;
    std::map<uint64_t, std::vector<uint64_t>> objectWaiters_;
    std::map<uint64_t, uint64_t> mutexOwners_;
    std::map<uint64_t, std::vector<MutexWaiter>> mutexWaiters_;
    std::map<uint64_t, uint64_t> waitingOwner_;
    uint64_t nextObjectId_ = 1;
    uint64_t nextSequence_ = 1;
    uint64_t virtualTimeNs_ = 0;

    std::optional<uint64_t> makeDeadline(int64_t timeoutNs) const {
        if (timeoutNs <= 0) return std::nullopt;
        const uint64_t timeout = static_cast<uint64_t>(timeoutNs);
        return timeout > std::numeric_limits<uint64_t>::max() - virtualTimeNs_
            ? std::numeric_limits<uint64_t>::max() : virtualTimeNs_ + timeout;
    }

    static uint32_t decode32(const uint8_t* bytes) {
        return uint32_t{bytes[0]} | (uint32_t{bytes[1]} << 8u) |
               (uint32_t{bytes[2]} << 16u) | (uint32_t{bytes[3]} << 24u);
    }
    static void encode32(uint32_t value, uint8_t* bytes) {
        for (unsigned i = 0; i < 4; ++i)
            bytes[i] = static_cast<uint8_t>(value >> (i * 8u));
    }

    static bool containsWaiter(const std::vector<MutexWaiter>& queue, uint64_t id) {
        return std::any_of(queue.begin(), queue.end(),
                           [id](const MutexWaiter& waiter) { return waiter.threadId == id; });
    }

    void sortThreadsByPriority(std::vector<uint64_t>& ids) const {
        std::stable_sort(ids.begin(), ids.end(), [this](uint64_t lhs, uint64_t rhs) {
            const auto a = threads_.find(lhs), b = threads_.find(rhs);
            if (a == threads_.end()) return false;
            if (b == threads_.end()) return true;
            if (a->second.effectivePriority != b->second.effectivePriority)
                return a->second.effectivePriority < b->second.effectivePriority;
            return a->second.waitSequence < b->second.waitSequence;
        });
    }

    void sortObjectWaiters() {
        for (auto& object : objectWaiters_) sortThreadsByPriority(object.second);
    }

    void notifyObjectSignaled(uint64_t objectId) {
        auto waiters = objectWaiters_.find(objectId);
        if (waiters == objectWaiters_.end()) return;
        std::vector<uint64_t> selected = waiters->second;
        sortThreadsByPriority(selected);
        for (const uint64_t waiterId : selected) {
            auto it = threads_.find(waiterId);
            if (it == threads_.end() || it->second.state != ThreadState::Waiting ||
                it->second.waitKind != WaitKind::SynchronizationObjects) continue;
            const auto index = firstHandleIndex(it->second.waitHandles, objectId);
            if (index >= 0) finishWait(it->second, Result::Success, index);
        }
    }

    int32_t firstHandleIndex(const std::vector<uint64_t>& objectIds, uint64_t objectId) const {
        for (size_t i = 0; i < objectIds.size(); ++i)
            if (objectIds[i] == objectId) return static_cast<int32_t>(i);
        return -1;
    }

    void removeWaitRegistration(ThreadInfo& thread) {
        if (thread.waitKind == WaitKind::SynchronizationObjects) {
            for (const uint64_t objectId : thread.waitHandles) {
                auto it = objectWaiters_.find(objectId);
                if (it == objectWaiters_.end()) continue;
                auto& ids = it->second;
                ids.erase(std::remove(ids.begin(), ids.end(), thread.id), ids.end());
                if (ids.empty()) objectWaiters_.erase(it);
            }
        } else if (thread.waitKind == WaitKind::MutexArbitration) {
            auto it = mutexWaiters_.find(thread.waitAddress);
            if (it != mutexWaiters_.end()) {
                auto& queue = it->second;
                queue.erase(std::remove_if(queue.begin(), queue.end(),
                    [&thread](const MutexWaiter& waiter) { return waiter.threadId == thread.id; }),
                    queue.end());
                if (queue.empty()) mutexWaiters_.erase(it);
            }
        }
    }

    void finishWait(ThreadInfo& thread, Result result, int32_t index) {
        removeWaitRegistration(thread);
        waitingOwner_.erase(thread.id);
        thread.state = ThreadState::Ready;
        thread.waitKind = WaitKind::None;
        thread.waitCancellable = false;
        thread.waitHandles.clear();
        thread.deadlineNs.reset();
        thread.waitAddress = 0;
        thread.waitOwnerThread = 0;
        thread.lastResult = result;
        thread.lastIndex = index;
        recomputePriorities();
    }

    bool wouldDeadlock(uint64_t requester, uint64_t owner) const {
        std::set<uint64_t> seen;
        while (owner != 0 && seen.insert(owner).second) {
            if (owner == requester) return true;
            const auto next = waitingOwner_.find(owner);
            if (next == waitingOwner_.end()) return false;
            owner = next->second;
        }
        return false;
    }

    void recomputePriorities() {
        for (auto& entry : threads_)
            entry.second.effectivePriority = entry.second.basePriority;
        for (size_t pass = 0; pass < threads_.size(); ++pass) {
            bool changed = false;
            for (const auto& lock : mutexWaiters_) {
                const auto ownerId = mutexOwners_.find(lock.first);
                if (ownerId == mutexOwners_.end()) continue;
                auto owner = threads_.find(ownerId->second);
                if (owner == threads_.end()) continue;
                for (const auto& waiter : lock.second) {
                    const auto thread = threads_.find(waiter.threadId);
                    if (thread == threads_.end() || thread->second.state == ThreadState::Exited)
                        continue;
                    if (thread->second.effectivePriority < owner->second.effectivePriority) {
                        owner->second.effectivePriority = thread->second.effectivePriority;
                        changed = true;
                    }
                }
            }
            if (!changed) break;
        }
        sortObjectWaiters();
    }

    Result releaseMutex(uint64_t address, uint64_t ownerThreadId) {
        auto owner = mutexOwners_.find(address);
        if (owner == mutexOwners_.end() || owner->second != ownerThreadId)
            return Result::InvalidState;
        auto queueIt = mutexWaiters_.find(address);
        if (queueIt == mutexWaiters_.end() || queueIt->second.empty()) {
            uint32_t expected = 0;
            const auto atomicResult = atomicLoad32(address, expected);
            if (atomicResult != Result::Success) return atomicResult;
            bool exchanged = false;
            const auto cas = compareExchange32(address, expected, 0, exchanged);
            if (cas != Result::Success) return cas;
            if (!exchanged) return Result::InvalidState;
            mutexOwners_.erase(owner);
            recomputePriorities();
            return Result::Success;
        }

        auto& queue = queueIt->second;
        queue.erase(std::remove_if(queue.begin(), queue.end(), [this](const MutexWaiter& waiter) {
            const auto thread = threads_.find(waiter.threadId);
            return thread == threads_.end() || thread->second.state != ThreadState::Waiting ||
                   thread->second.waitKind != WaitKind::MutexArbitration;
        }), queue.end());
        if (queue.empty()) {
            mutexWaiters_.erase(queueIt);
            return releaseMutex(address, ownerThreadId);
        }
        std::stable_sort(queue.begin(), queue.end(), [this](const MutexWaiter& lhs, const MutexWaiter& rhs) {
            const auto& a = threads_.at(lhs.threadId);
            const auto& b = threads_.at(rhs.threadId);
            if (a.effectivePriority != b.effectivePriority)
                return a.effectivePriority < b.effectivePriority;
            return lhs.sequence < rhs.sequence;
        });
        const MutexWaiter selected = queue.front();
        const auto next = threads_.find(selected.threadId);
        if (next == threads_.end()) return Result::InvalidState;
        const bool remaining = queue.size() > 1;
        const uint32_t desired = next->second.waitTag | (remaining ? HandleWaitMask : 0u);
        uint32_t expected = 0;
        const auto loaded = atomicLoad32(address, expected);
        if (loaded != Result::Success) return loaded;
        bool exchanged = false;
        const auto cas = compareExchange32(address, expected, desired, exchanged);
        if (cas != Result::Success || !exchanged) return Result::InvalidState;
        // Commit the queue mutation only after the guest lock-word CAS succeeds.
        queue.erase(queue.begin());

        mutexOwners_[address] = selected.threadId;
        // Remaining waiters now inherit from the new owner, not the previous one.
        for (const auto& waiter : queue)
            waitingOwner_[waiter.threadId] = selected.threadId;
        next->second.state = ThreadState::Ready;
        next->second.waitKind = WaitKind::None;
        next->second.waitCancellable = false;
        next->second.waitAddress = 0;
        next->second.waitOwnerThread = 0;
        next->second.waitHandles.clear();
        next->second.deadlineNs.reset();
        next->second.lastResult = Result::Success;
        next->second.lastIndex = -1;
        waitingOwner_.erase(selected.threadId);
        if (queue.empty()) mutexWaiters_.erase(address);
        recomputePriorities();
        return Result::Success;
    }
};

} // namespace peanuts::runtime
