#pragma once

#include "guest_sync_svc_abi.h"
#include "guest_service_session.h"

#include <algorithm>
#include <array>
#include <cstddef>
#include <cstdint>
#include <limits>
#include <memory>
#include <new>
#include <mutex>
#include <optional>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

namespace peanuts::runtime {

enum class GuestSyncObjectType : uint8_t { Event, Process, Session, Thread };

struct GuestSignalState {
    explicit GuestSignalState(bool initial = false) : signaled(initial) {}
    bool signaled = false;
};

class GuestSyncObject {
public:
    GuestSyncObject(uint64_t objectId, GuestSyncObjectType type, bool signaled = false)
        : objectId_(objectId), type_(type),
          signalState_(std::make_shared<GuestSignalState>(signaled)),
          writableEvent_(type == GuestSyncObjectType::Event) {}
    GuestSyncObject(uint64_t objectId, GuestSyncObjectType type,
                    std::shared_ptr<GuestSignalState> signalState,
                    bool writableEvent = false)
        : objectId_(objectId), type_(type), signalState_(std::move(signalState)),
          writableEvent_(writableEvent) {}
    virtual ~GuestSyncObject() = default;

    uint64_t objectId() const { return objectId_; }
    GuestSyncObjectType type() const { return type_; }
    // Event-pair readable/writable wrappers share this synchronization state.
    const void* signalIdentity() const {
        // The normal runtime always supplies a state. Preserve distinct
        // identity for defensive low-level objects constructed with null state.
        return signalState_ ? static_cast<const void*>(signalState_.get())
                            : static_cast<const void*>(this);
    }
    virtual bool isSignaled() const { return signalState_ && signalState_->signaled; }
    virtual void signal() { if (signalState_) signalState_->signaled = true; }
    virtual void resetSignal() { if (signalState_) signalState_->signaled = false; }
    bool isWritableEvent() const {
        return type_ == GuestSyncObjectType::Event && writableEvent_;
    }
    bool isReadableEvent() const {
        return type_ == GuestSyncObjectType::Event && !writableEvent_;
    }

private:
    uint64_t objectId_;
    GuestSyncObjectType type_;
    std::shared_ptr<GuestSignalState> signalState_;
    bool writableEvent_ = false;
};

// A process has two separate pieces of synchronization state: its lifecycle
// state and a resettable state-change notification. Exited is terminal and
// therefore remains signaled even if ResetSignal is attempted.
class GuestProcessSyncObject final : public GuestSyncObject {
public:
    enum class State : uint8_t { Created, Running, Exited };

    GuestProcessSyncObject(uint64_t objectId, uint64_t processId,
                           bool stateChangeSignaled = false)
        : GuestSyncObject(objectId, GuestSyncObjectType::Process, stateChangeSignaled),
          processId_(processId) {}

    uint64_t processId() const { return processId_; }
    State processState() const { return state_; }
    bool isExited() const { return state_ == State::Exited; }

    bool isSignaled() const override {
        return isExited() || GuestSyncObject::isSignaled();
    }

    // Process creation and execution are distinct lifecycle states. Starting
    // a process publishes a state-change notification that ResetSignal may clear.
    bool start() {
        if (state_ != State::Created) return false;
        state_ = State::Running;
        GuestSyncObject::signal();
        return true;
    }

    bool terminate() {
        if (isExited()) return false;
        state_ = State::Exited;
        GuestSyncObject::signal();
        return true;
    }

    bool resetStateChangeSignal() {
        if (isExited() || !GuestSyncObject::isSignaled()) return false;
        GuestSyncObject::resetSignal();
        return true;
    }

private:
    const uint64_t processId_;
    State state_ = State::Created;
};

class GuestThreadSyncObject final : public GuestSyncObject {
public:
    GuestThreadSyncObject(uint64_t objectId, uint64_t threadId)
        : GuestSyncObject(objectId, GuestSyncObjectType::Thread), threadId_(threadId) {}
    uint64_t threadId() const { return threadId_; }
    bool cancellationPending() const { return cancellationPending_; }
    void setCancellationPending(bool value) { cancellationPending_ = value; }

private:
    uint64_t threadId_;
    bool cancellationPending_ = false;
};

class GuestServiceSessionSyncObject final : public GuestSyncObject {
public:
    GuestServiceSessionSyncObject(
        uint64_t objectId, uint64_t processId,
        std::shared_ptr<GuestServiceSession> serviceSession)
        : GuestSyncObject(objectId, GuestSyncObjectType::Session),
          processId_(processId), serviceSession_(std::move(serviceSession)) {}

    uint64_t processId() const { return processId_; }
    std::shared_ptr<GuestServiceSession> serviceSession() const {
        return serviceSession_;
    }

private:
    uint64_t processId_;
    std::shared_ptr<GuestServiceSession> serviceSession_;
};

// The bit layout follows Atmosphere KHandleTable:
//   bits  0..14: table index
//   bits 15..29: non-zero linear ID (generation)
//   bits 30..31: reserved and required to be zero.
class GuestProcessHandleTable {
public:
    using Handle = uint32_t;
    static constexpr size_t MaxTableSize = 1024;
    static constexpr uint32_t IndexMask = 0x7FFFu;
    static constexpr uint32_t LinearIdMask = 0x7FFFu;
    static constexpr uint32_t ReservedMask = 0xC0000000u;

    enum class Result : uint8_t { Success, InvalidHandle, InvalidType, OutOfHandles, OutOfRange, OutOfResource };

    GuestProcessHandleTable() { reset(); }

    Result insert(const std::shared_ptr<GuestSyncObject>& object, Handle& outHandle) {
        outHandle = 0;
        if (!object) return Result::InvalidType;
        std::lock_guard<std::mutex> lock(mutex_);
        if (freeCount_ == 0) return Result::OutOfHandles;
        const uint16_t index = freeSlots_[--freeCount_];
        const uint16_t linearId = allocateLinearId();
        slots_[index].linearId = linearId;
        slots_[index].object = object;
        outHandle = encode(index, linearId);
        ++count_;
        return Result::Success;
    }

    Result duplicate(Handle source, Handle& outHandle) {
        outHandle = 0;
        std::shared_ptr<GuestSyncObject> object;
        const Result result = get(source, object);
        return result == Result::Success ? insert(object, outHandle) : result;
    }

    Result get(Handle handle, std::shared_ptr<GuestSyncObject>& out) const {
        std::shared_ptr<GuestSyncObject> object;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            const Slot* slot = resolveLocked(handle);
            if (!slot) return Result::InvalidHandle;
            object = slot->object;
        }
        // Replacing the caller's previous shared_ptr may run its destructor.
        // Keep that release outside the handle-table mutex.
        out = std::move(object);
        return Result::Success;
    }

    Result get(Handle handle, GuestSyncObjectType expected,
               std::shared_ptr<GuestSyncObject>& out) const {
        std::shared_ptr<GuestSyncObject> object;
        const Result result = get(handle, object);
        if (result != Result::Success) return result;
        if (object->type() != expected) return Result::InvalidType;
        out = std::move(object);
        return Result::Success;
    }

    Result getThread(Handle handle, std::shared_ptr<GuestThreadSyncObject>& out) const {
        std::shared_ptr<GuestSyncObject> object;
        const Result result = get(handle, GuestSyncObjectType::Thread, object);
        if (result != Result::Success) return result;
        auto thread = std::dynamic_pointer_cast<GuestThreadSyncObject>(object);
        if (!thread) return Result::InvalidType;
        out = std::move(thread);
        return Result::Success;
    }

    Result getProcess(Handle handle, std::shared_ptr<GuestProcessSyncObject>& out) const {
        std::shared_ptr<GuestSyncObject> object;
        const Result result = get(handle, GuestSyncObjectType::Process, object);
        if (result != Result::Success) return result;
        auto process = std::dynamic_pointer_cast<GuestProcessSyncObject>(object);
        if (!process) return Result::InvalidType;
        out = std::move(process);
        return Result::Success;
    }

    Result getSynchronizationObjects(
        const Handle* handles, size_t count,
        std::array<std::shared_ptr<GuestSyncObject>,
                   peanuts::cpu::GuestSyncSvcAbi::MaxWaitHandles>& out) const {
        if (count > peanuts::cpu::GuestSyncSvcAbi::MaxWaitHandles ||
            (count != 0 && handles == nullptr))
            return Result::OutOfRange;

        // Match KHandleTable::GetMultipleObjects(): validate and acquire the
        // complete handle set under one table lock. A failed batch must not
        // publish a partially acquired prefix to the caller.
        std::array<std::shared_ptr<GuestSyncObject>,
                   peanuts::cpu::GuestSyncSvcAbi::MaxWaitHandles> acquired{};
        {
            std::lock_guard<std::mutex> lock(mutex_);
            for (size_t i = 0; i < count; ++i) {
                const Slot* slot = resolveLocked(handles[i]);
                if (!slot) return Result::InvalidHandle;
                acquired[i] = slot->object;
            }
        }

        // Swap outside the table lock so releasing the caller's old values
        // cannot execute object destructors while the table is locked.
        for (size_t i = 0; i < count; ++i)
            out[i].swap(acquired[i]);
        return Result::Success;
    }

    Result remove(Handle handle) {
        std::shared_ptr<GuestSyncObject> retiredObject;
        {
            std::lock_guard<std::mutex> lock(mutex_);
            if (!resolveLocked(handle)) return Result::InvalidHandle;
            const uint16_t index = decodeIndex(handle);
            // Retain the removed object until after unlocking. Atmosphère
            // frees the entry under its spinlock and closes the object outside.
            retiredObject = std::move(slots_[index].object);
            slots_[index].linearId = 0;
            freeSlots_[freeCount_++] = index;
            --count_;
        }
        return Result::Success;
    }

    bool isValid(Handle handle) const {
        std::lock_guard<std::mutex> lock(mutex_);
        return resolveLocked(handle) != nullptr;
    }

    // Finds a still-open typed thread handle, including a duplicated alias.
    // Runtime indexes must not depend on which duplicate was opened first.
    bool findThreadHandle(uint64_t threadId, Handle& outHandle) const {
        outHandle = 0;
        std::lock_guard<std::mutex> lock(mutex_);
        for (size_t index = 0; index < slots_.size(); ++index) {
            const Slot& slot = slots_[index];
            if (!slot.object || slot.object->type() != GuestSyncObjectType::Thread)
                continue;
            const auto thread =
                std::dynamic_pointer_cast<GuestThreadSyncObject>(slot.object);
            if (!thread || thread->threadId() != threadId) continue;
            outHandle = encode(static_cast<uint16_t>(index), slot.linearId);
            return true;
        }
        return false;
    }

    size_t referenceCount(Handle handle) const {
        std::lock_guard<std::mutex> lock(mutex_);
        const Slot* slot = resolveLocked(handle);
        return slot ? referenceCountLocked(slot->object) : 0;
    }

    size_t referenceCount(
        const std::shared_ptr<GuestSyncObject>& object) const {
        std::lock_guard<std::mutex> lock(mutex_);
        return referenceCountLocked(object);
    }

    size_t count() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return count_;
    }

    void reset() {
        // Move all owned objects out before rebuilding the table. Releasing a
        // shared_ptr can run a derived destructor, so destruction must happen
        // after the mutex is released.
        std::array<std::shared_ptr<GuestSyncObject>, MaxTableSize> retiredObjects{};
        {
            std::lock_guard<std::mutex> lock(mutex_);
            for (size_t i = 0; i < slots_.size(); ++i) {
                retiredObjects[i] = std::move(slots_[i].object);
                slots_[i].linearId = 0;
            }
            freeCount_ = MaxTableSize;
            // Atmosphère Initialize builds a descending free-list head:
            // first allocation is the final table index, then index - 1.
            for (size_t i = 0; i < MaxTableSize; ++i)
                freeSlots_[i] = static_cast<uint16_t>(i);
            // Keep generation allocation monotonic across runtime resets as
            // a host-side stale-handle safety extension. A fresh table still
            // begins at generation one via the member initializer.
            count_ = 0;
        }
    }

private:
    struct Slot {
        uint16_t linearId = 0;
        std::shared_ptr<GuestSyncObject> object;
    };

    static constexpr Handle encode(uint16_t index, uint16_t linearId) {
        return (static_cast<uint32_t>(linearId) << 15u) |
               static_cast<uint32_t>(index);
    }
    static constexpr uint16_t decodeIndex(Handle handle) {
        return static_cast<uint16_t>(handle & IndexMask);
    }
    static constexpr uint16_t decodeLinearId(Handle handle) {
        return static_cast<uint16_t>((handle >> 15u) & LinearIdMask);
    }
    // Preserve Atmosphere's non-zero 15-bit global linear-ID allocator.
    // It wraps from LinearIdMask to 1. reset() deliberately does not rewind
    // it, but the 32-bit ABI cannot prevent numeric handle reuse after a
    // complete generation cycle.
    uint16_t allocateLinearId() {
        const uint16_t value = nextLinearId_;
        nextLinearId_ = static_cast<uint16_t>(nextLinearId_ + 1u);
        if (nextLinearId_ == 0 || nextLinearId_ > LinearIdMask)
            nextLinearId_ = 1;
        return value;
    }
    size_t referenceCountLocked(
        const std::shared_ptr<GuestSyncObject>& object) const {
        if (!object) return 0;
        size_t references = 0;
        for (const auto& candidate : slots_) {
            if (candidate.object == object) ++references;
        }
        return references;
    }

    const Slot* resolveLocked(Handle handle) const {
        if (handle == 0 || (handle & ReservedMask) != 0) return nullptr;
        const uint16_t index = decodeIndex(handle);
        const uint16_t linearId = decodeLinearId(handle);
        if (index >= MaxTableSize || linearId == 0) return nullptr;
        const Slot& slot = slots_[index];
        if (!slot.object || slot.linearId != linearId) return nullptr;
        return &slot;
    }

    mutable std::mutex mutex_;
    std::array<Slot, MaxTableSize> slots_{};
    std::array<uint16_t, MaxTableSize> freeSlots_{};
    size_t freeCount_ = 0;
    size_t count_ = 0;
    uint16_t nextLinearId_ = 1;
};

class GuestProcessSyncRuntime {
public:
    using Handle = GuestProcessHandleTable::Handle;
    using SvcResult = peanuts::cpu::GuestSyncSvcAbi::Result;

    enum class WaitDisposition : uint8_t {
        Completed, Blocked, InvalidHandle, InvalidArgument, InvalidState, ResourceFailure
    };

    enum class ServiceSessionResult : uint8_t {
        Success, InvalidOwner, InvalidService, InvalidHandle, SessionBusy,
        InvalidState, OutOfHandles, OutOfResource,
    };

    struct WaitSubmission {
        WaitDisposition disposition = WaitDisposition::InvalidState;
        SvcResult result = SvcResult::InvalidState;
        int32_t index = -1;
        bool writeIndex = true;
    };

    struct Completion {
        uint64_t sequence = 0;
        uint64_t threadId = 0;
        uint64_t outputIndexAddress = 0;
        int32_t index = -1;
        uint32_t resultCode = 0;
    };

    bool registerThread(uint64_t threadId, Handle& outHandle) {
        outHandle = 0;
        if (threadId == 0 || liveThreads_.count(threadId) ||
            threadHandles_.count(threadId))
            return false;

        Handle candidateHandle = 0;
        bool liveInserted = false;
        bool lookupInserted = false;
        try {
            const uint64_t objectId = allocateObjectId();
            if (objectId == 0) return false;
            auto object = std::make_shared<GuestThreadSyncObject>(objectId, threadId);
            if (handles_.insert(object, candidateHandle) !=
                GuestProcessHandleTable::Result::Success)
                return false;

            const auto liveResult = liveThreads_.emplace(threadId, object);
            if (!liveResult.second) {
                handles_.remove(candidateHandle);
                return false;
            }
            liveInserted = true;

            const auto lookupResult = threadHandles_.emplace(threadId, candidateHandle);
            if (!lookupResult.second) {
                liveThreads_.erase(threadId);
                liveInserted = false;
                handles_.remove(candidateHandle);
                return false;
            }
            lookupInserted = true;
            outHandle = candidateHandle;
            return true;
        } catch (...) {
            if (lookupInserted) threadHandles_.erase(threadId);
            if (liveInserted) liveThreads_.erase(threadId);
            if (candidateHandle != 0) handles_.remove(candidateHandle);
            outHandle = 0;
            return false;
        }
    }

    // Bind a guest thread to its owning process. The Created/Running process
    // record is the lifetime owner; the thread remains individually waitable
    // through its handle after process exit.
    bool registerProcessThread(uint64_t processId, uint64_t threadId,
                               Handle& outHandle) {
        outHandle = 0;
        const auto process = processes_.find(processId);
        if (process == processes_.end() || process->second->isExited() ||
            threadProcessIds_.count(threadId) != 0)
            return false;
        if (!registerThread(threadId, outHandle)) return false;

        bool processSetCreated = false;
        bool processThreadInserted = false;
        bool reverseInserted = false;
        try {
            auto processThreads = processThreads_.try_emplace(processId);
            processSetCreated = processThreads.second;
            const auto insertedThread = processThreads.first->second.insert(threadId);
            if (!insertedThread.second) throw std::bad_alloc();
            processThreadInserted = true;
            if (failProcessThreadRegistrationAfterOwnerSetForTesting_) {
                failProcessThreadRegistrationAfterOwnerSetForTesting_ = false;
                throw std::bad_alloc();
            }

            const auto insertedOwner = threadProcessIds_.emplace(threadId, processId);
            if (!insertedOwner.second) throw std::bad_alloc();
            reverseInserted = true;
            return true;
        } catch (...) {
            failProcessThreadRegistrationAfterOwnerSetForTesting_ = false;
            if (reverseInserted) threadProcessIds_.erase(threadId);
            if (processThreadInserted) {
                const auto owned = processThreads_.find(processId);
                if (owned != processThreads_.end()) {
                    owned->second.erase(threadId);
                    if (owned->second.empty()) processThreads_.erase(owned);
                }
            } else if (processSetCreated) {
                const auto owned = processThreads_.find(processId);
                if (owned != processThreads_.end() && owned->second.empty())
                    processThreads_.erase(owned);
            }
            discardUnstartedThread(threadId, outHandle);
            outHandle = 0;
            return false;
        }
    }

    bool processIdForThread(uint64_t threadId, uint64_t& outProcessId) const {
        outProcessId = 0;
        const auto owner = threadProcessIds_.find(threadId);
        if (owner == threadProcessIds_.end()) return false;
        outProcessId = owner->second;
        return true;
    }

    size_t processThreadCount(uint64_t processId) const {
        const auto owned = processThreads_.find(processId);
        return owned == processThreads_.end() ? 0 : owned->second.size();
    }

    // One-shot deterministic failure after the PID->TID owner-set link is
    // installed but before the reverse TID->PID link is published. This
    // exercises the registration rollback path without relying on host OOM.
    void failNextProcessThreadRegistrationAfterOwnerSetForTesting() {
        failProcessThreadRegistrationAfterOwnerSetForTesting_ = true;
    }

    bool createEvent(Handle& outHandle, bool signaled = false) {
        return createObject(GuestSyncObjectType::Event, outHandle, signaled);
    }

    GuestProcessHandleTable::Result createEventPair(
        Handle& outWriteHandle, Handle& outReadHandle) {
        outWriteHandle = 0;
        outReadHandle = 0;
        try {
            const uint64_t objectId = allocateObjectId();
            if (objectId == 0) return GuestProcessHandleTable::Result::OutOfResource;
            const auto state = std::make_shared<GuestSignalState>();
            auto writable = std::make_shared<GuestSyncObject>(
                objectId, GuestSyncObjectType::Event, state, true);
            auto readable = std::make_shared<GuestSyncObject>(
                objectId, GuestSyncObjectType::Event, state, false);
            const auto writeResult = handles_.insert(writable, outWriteHandle);
            if (writeResult != GuestProcessHandleTable::Result::Success)
                return writeResult;
            const auto readResult = handles_.insert(readable, outReadHandle);
            if (readResult != GuestProcessHandleTable::Result::Success) {
                handles_.remove(outWriteHandle);
                outWriteHandle = 0;
                return readResult;
            }
            return GuestProcessHandleTable::Result::Success;
        } catch (const std::bad_alloc&) {
            return GuestProcessHandleTable::Result::OutOfResource;
        }
    }

    SvcResult signalEvent(Handle handle) {
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, GuestSyncObjectType::Event, object) !=
                GuestProcessHandleTable::Result::Success ||
            !object->isWritableEvent()) return SvcResult::InvalidHandle;
        object->signal();
        notifyObject(object, SvcResult::Success);
        return SvcResult::Success;
    }

    SvcResult clearEvent(Handle handle) {
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, GuestSyncObjectType::Event, object) !=
            GuestProcessHandleTable::Result::Success) return SvcResult::InvalidHandle;
        object->resetSignal();
        return SvcResult::Success;
    }
    // Create an owner-managed process record without consuming a guest handle
    // slot. Executors use this path for the process they own; external guest
    // handles are opened explicitly through openProcessHandle().
    bool createProcessRecord(uint64_t& outProcessId,
                             bool stateChangeSignaled = false) {
        outProcessId = 0;
        const uint64_t processId = allocateProcessId();
        if (processId == 0) return false;
        try {
            const uint64_t objectId = allocateObjectId();
            if (objectId == 0) return false;
            auto object = std::make_shared<GuestProcessSyncObject>(
                objectId, processId, stateChangeSignaled);
            const auto owner = processes_.emplace(processId, std::move(object));
            if (!owner.second) return false;
            outProcessId = processId;
            return true;
        } catch (...) {
            processes_.erase(processId);
            outProcessId = 0;
            return false;
        }
    }

    // Register a process using an ID allocated by the shared process manager.
    // The runtime still owns this process's sync object and guest-visible handles.
    bool createProcessRecordWithId(uint64_t processId,
                                   bool stateChangeSignaled = false) {
        if (processId == 0 || processes_.count(processId) != 0) return false;
        try {
            const uint64_t objectId = allocateObjectId();
            if (objectId == 0) return false;
            auto object = std::make_shared<GuestProcessSyncObject>(
                objectId, processId, stateChangeSignaled);
            const auto owner = processes_.emplace(processId, std::move(object));
            if (!owner.second) return false;
            // Keep subsequent locally-created process records disjoint from
            // this externally assigned ID as well.
            if (nextProcessId_ != 0 && processId >= nextProcessId_) {
                nextProcessId_ = processId == std::numeric_limits<uint64_t>::max()
                    ? 0 : processId + 1;
            }
            return true;
        } catch (...) {
            return false;
        }
    }

    // Creates both a manager-owned process record and one guest-visible handle.
    // Roll back the owner map if the handle table cannot accept the object.
    bool createProcessObject(Handle& outHandle, uint64_t& outProcessId,
                             bool stateChangeSignaled = false) {
        outHandle = 0;
        outProcessId = 0;
        if (!createProcessRecord(outProcessId, stateChangeSignaled)) return false;
        const auto process = processes_.find(outProcessId);
        if (process == processes_.end()) {
            outProcessId = 0;
            return false;
        }
        const auto inserted = handles_.insert(process->second, outHandle);
        if (inserted == GuestProcessHandleTable::Result::Success) return true;
        processes_.erase(process);
        outHandle = 0;
        outProcessId = 0;
        return false;
    }

    // Compatibility overload for callers that do not need the generated PID.
    bool createProcessObject(Handle& outHandle, bool stateChangeSignaled = false) {
        uint64_t ignoredProcessId = 0;
        return createProcessObject(outHandle, ignoredProcessId, stateChangeSignaled);
    }

    bool openProcessHandle(uint64_t processId, Handle& outHandle) {
        outHandle = 0;
        const auto process = processes_.find(processId);
        if (process == processes_.end()) return false;
        return handles_.insert(process->second, outHandle) ==
               GuestProcessHandleTable::Result::Success;
    }

    bool processIdForHandle(Handle handle, uint64_t& outProcessId) const {
        outProcessId = 0;
        std::shared_ptr<GuestProcessSyncObject> process;
        if (handles_.getProcess(handle, process) !=
            GuestProcessHandleTable::Result::Success) return false;
        outProcessId = process->processId();
        return true;
    }

    bool processStateForId(
        uint64_t processId, GuestProcessSyncObject::State& outState) const {
        const auto process = processes_.find(processId);
        if (process == processes_.end()) return false;
        outState = process->second->processState();
        return true;
    }

    size_t processCount() const { return processes_.size(); }

    bool startProcessById(uint64_t processId) {
        const auto process = processes_.find(processId);
        return process != processes_.end() && startProcessObject(process->second);
    }

    bool terminateProcessById(uint64_t processId) {
        const auto process = processes_.find(processId);
        if (process == processes_.end()) return false;
        const auto object = process->second;
        if (object->isExited()) {
            // Exit is terminal, but owned-session cleanup can be deferred while
            // a synchronous request is in flight. A repeated terminate remains
            // a failed state transition while still retrying that cleanup.
            (void)closeServiceSessionsForProcess(processId);
            tryReclaimProcess(object);
            return false;
        }
        if (!terminateProcessObject(object)) return false;
        if (!closeServiceSessionsForProcess(processId)) return false;
        tryReclaimProcess(object);
        return true;
    }

    // Shut down every owned process. Advance before a possible map erase so
    // iterator validity is preserved while exited, unreferenced owners retire.
    void terminateAllProcesses() {
        for (auto it = processes_.begin(); it != processes_.end();) {
            const auto object = it->second;
            ++it;
            if (!object->isExited() && !terminateProcessObject(object)) continue;
            (void)closeServiceSessionsForProcess(object->processId());
            tryReclaimProcess(object);
        }
    }
    bool createSessionObject(Handle& outHandle, bool signaled = false) {
        return createObject(GuestSyncObjectType::Session, outHandle, signaled);
    }

    // Service sessions are typed session objects in the same process handle
    // table as event, process and thread objects. This prevents guest-visible
    // numeric handle collisions and retains the KHandleTable generation check.
    ServiceSessionResult openServiceSession(
        uint64_t processId,
        std::shared_ptr<GuestIpcServiceEndpoint> endpoint,
        Handle& outHandle) {
        outHandle = 0;
        if (processId == 0) return ServiceSessionResult::InvalidOwner;
        if (!endpoint) return ServiceSessionResult::InvalidService;
        const auto process = processes_.find(processId);
        if (process == processes_.end()) return ServiceSessionResult::InvalidOwner;
        if (process->second->isExited()) return ServiceSessionResult::InvalidState;
        try {
            const uint64_t objectId = allocateObjectId();
            if (objectId == 0) return ServiceSessionResult::OutOfResource;
            auto session = std::make_shared<GuestServiceSession>(
                processId, std::move(endpoint));
            if (session->open() != GuestServiceSession::Result::Success)
                return ServiceSessionResult::InvalidState;
            auto object = std::make_shared<GuestServiceSessionSyncObject>(
                objectId, processId, std::move(session));
            Handle handle = 0;
            const auto inserted = handles_.insert(object, handle);
            if (inserted == GuestProcessHandleTable::Result::OutOfHandles)
                return ServiceSessionResult::OutOfHandles;
            if (inserted != GuestProcessHandleTable::Result::Success)
                return ServiceSessionResult::OutOfResource;
            try {
                const auto owner = serviceSessionOwners_.emplace(handle, processId);
                if (!owner.second) {
                    (void)handles_.remove(handle);
                    return ServiceSessionResult::OutOfResource;
                }
            } catch (const std::bad_alloc&) {
                (void)handles_.remove(handle);
                return ServiceSessionResult::OutOfResource;
            }
            outHandle = handle;
            return ServiceSessionResult::Success;
        } catch (const std::bad_alloc&) {
            return ServiceSessionResult::OutOfResource;
        }
    }

    bool lookupServiceSession(uint64_t processId, Handle handle,
                              std::shared_ptr<GuestServiceSession>& outSession) const {
        outSession.reset();
        if (processId == 0 || handle == 0) return false;
        const auto owner = serviceSessionOwners_.find(handle);
        if (owner == serviceSessionOwners_.end() || owner->second != processId)
            return false;
        const auto process = processes_.find(processId);
        if (process == processes_.end() || process->second->isExited())
            return false;
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, GuestSyncObjectType::Session, object) !=
                GuestProcessHandleTable::Result::Success)
            return false;
        const auto typed =
            std::dynamic_pointer_cast<GuestServiceSessionSyncObject>(object);
        if (!typed || typed->processId() != processId) return false;
        outSession = typed->serviceSession();
        return static_cast<bool>(outSession);
    }

    ServiceSessionResult closeServiceSession(uint64_t processId, Handle handle) {
        if (processId == 0) return ServiceSessionResult::InvalidOwner;
        const auto owner = serviceSessionOwners_.find(handle);
        if (owner == serviceSessionOwners_.end())
            return ServiceSessionResult::InvalidHandle;
        if (owner->second != processId) return ServiceSessionResult::InvalidOwner;
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, GuestSyncObjectType::Session, object) !=
                GuestProcessHandleTable::Result::Success)
            return ServiceSessionResult::InvalidHandle;
        const auto typed =
            std::dynamic_pointer_cast<GuestServiceSessionSyncObject>(object);
        if (!typed || typed->processId() != processId ||
            !typed->serviceSession())
            return ServiceSessionResult::InvalidHandle;

        // A duplicated KHandle refers to the same service object. Explicitly
        // closing the service tears down every alias, not just the selected
        // numeric handle, so no stale owner entry can survive process cleanup.
        std::vector<Handle> aliases;
        try {
            for (const auto& entry : serviceSessionOwners_) {
                if (entry.second != processId) continue;
                std::shared_ptr<GuestSyncObject> aliasObject;
                if (handles_.get(entry.first, GuestSyncObjectType::Session,
                                 aliasObject) !=
                    GuestProcessHandleTable::Result::Success)
                    return ServiceSessionResult::InvalidHandle;
                const auto alias =
                    std::dynamic_pointer_cast<GuestServiceSessionSyncObject>(
                        aliasObject);
                if (!alias || alias->processId() != processId)
                    return ServiceSessionResult::InvalidHandle;
                if (alias->serviceSession() == typed->serviceSession())
                    aliases.push_back(entry.first);
            }
        } catch (const std::bad_alloc&) {
            return ServiceSessionResult::OutOfResource;
        }
        if (aliases.empty() ||
            std::find(aliases.begin(), aliases.end(), handle) == aliases.end())
            return ServiceSessionResult::InvalidHandle;

        const auto closed = typed->serviceSession()->close();
        if (closed == GuestServiceSession::Result::SessionBusy)
            return ServiceSessionResult::SessionBusy;
        if (closed != GuestServiceSession::Result::Success &&
            typed->serviceSession()->state() != GuestServiceSession::State::Closed)
            return ServiceSessionResult::InvalidState;

        for (const Handle alias : aliases) {
            if (handles_.remove(alias) != GuestProcessHandleTable::Result::Success)
                return ServiceSessionResult::InvalidHandle;
            serviceSessionOwners_.erase(alias);
        }
        return ServiceSessionResult::Success;
    }

    size_t serviceSessionCount(uint64_t processId) const {
        if (processId == 0) return 0;
        // Count unique service objects rather than duplicated handle aliases.
        // This diagnostic path is intentionally allocation-free.
        size_t count = 0;
        for (auto current = serviceSessionOwners_.begin();
             current != serviceSessionOwners_.end(); ++current) {
            if (current->second != processId) continue;
            std::shared_ptr<GuestSyncObject> currentObject;
            if (handles_.get(current->first, GuestSyncObjectType::Session,
                             currentObject) !=
                GuestProcessHandleTable::Result::Success)
                continue;
            const auto currentSession =
                std::dynamic_pointer_cast<GuestServiceSessionSyncObject>(
                    currentObject);
            if (!currentSession || !currentSession->serviceSession()) continue;
            bool alreadyCounted = false;
            for (auto previous = serviceSessionOwners_.begin();
                 previous != current; ++previous) {
                if (previous->second != processId) continue;
                std::shared_ptr<GuestSyncObject> previousObject;
                if (handles_.get(previous->first, GuestSyncObjectType::Session,
                                 previousObject) !=
                    GuestProcessHandleTable::Result::Success)
                    continue;
                const auto previousSession =
                    std::dynamic_pointer_cast<GuestServiceSessionSyncObject>(
                        previousObject);
                if (previousSession &&
                    previousSession->serviceSession() ==
                        currentSession->serviceSession()) {
                    alreadyCounted = true;
                    break;
                }
            }
            if (!alreadyCounted) ++count;
        }
        return count;
    }

    bool duplicateHandle(Handle source, Handle& outHandle) {
        outHandle = 0;
        const auto serviceOwner = serviceSessionOwners_.find(source);
        const uint64_t ownerProcessId =
            serviceOwner == serviceSessionOwners_.end() ? 0 : serviceOwner->second;
        if (handles_.duplicate(source, outHandle) !=
            GuestProcessHandleTable::Result::Success)
            return false;
        if (ownerProcessId == 0) return true;
        try {
            const auto inserted = serviceSessionOwners_.emplace(
                outHandle, ownerProcessId);
            if (inserted.second) return true;
        } catch (const std::bad_alloc&) {
            // Roll back the handle-table reference below.
        }
        (void)handles_.remove(outHandle);
        outHandle = 0;
        return false;
    }

    bool closeHandle(Handle handle) {
        const auto serviceOwner = serviceSessionOwners_.find(handle);
        if (serviceOwner != serviceSessionOwners_.end()) {
            const uint64_t ownerProcessId = serviceOwner->second;
            std::shared_ptr<GuestSyncObject> object;
            if (handles_.get(handle, GuestSyncObjectType::Session, object) !=
                GuestProcessHandleTable::Result::Success)
                return false;
            // Closing one duplicate releases only that handle. The underlying
            // service stays live until the final alias is closed. Explicit
            // closeServiceSession() still tears down all aliases atomically.
            if (handles_.referenceCount(object) > 1) {
                if (handles_.remove(handle) !=
                    GuestProcessHandleTable::Result::Success)
                    return false;
                serviceSessionOwners_.erase(serviceOwner);
                return true;
            }
            return closeServiceSession(ownerProcessId, handle) ==
                   ServiceSessionResult::Success;
        }
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, object) != GuestProcessHandleTable::Result::Success)
            return false;
        if (handles_.remove(handle) != GuestProcessHandleTable::Result::Success)
            return false;
        if (object->type() == GuestSyncObjectType::Process) {
            // The enum is a dispatch hint, not proof of the concrete C++ type.
            if (const auto process =
                    std::dynamic_pointer_cast<GuestProcessSyncObject>(object))
                tryReclaimProcess(process);
        } else if (object->type() == GuestSyncObjectType::Thread) {
            const auto thread =
                std::dynamic_pointer_cast<GuestThreadSyncObject>(object);
            if (thread) {
                const uint64_t threadId = thread->threadId();
                auto mapped = threadHandles_.find(threadId);
                if (mapped != threadHandles_.end() && mapped->second == handle) {
                    Handle replacement = 0;
                    if (handles_.findThreadHandle(threadId, replacement))
                        mapped->second = replacement;
                    else
                        threadHandles_.erase(mapped);
                }

                // A terminated thread stays waitable while any handle still owns
                // it. Release the runtime's final strong reference with the last
                // handle so exited threads do not accumulate for the process life.
                if (thread->isSignaled() && handles_.referenceCount(object) == 0) {
                    threadHandles_.erase(threadId);
                    liveThreads_.erase(threadId);
                }
            }
        }
        return true;
    }

    bool signalObject(Handle handle) {
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, object) != GuestProcessHandleTable::Result::Success ||
            object->type() == GuestSyncObjectType::Thread) return false;
        if (object->type() == GuestSyncObjectType::Process)
            return startProcess(handle);
        object->signal();
        notifyObject(object, SvcResult::Success);
        return true;
    }

    // The Created -> Running transition publishes a resettable state-change
    // notification. Repeated starts and attempts to restart an exited process fail.
    bool startProcess(Handle handle) {
        std::shared_ptr<GuestProcessSyncObject> process;
        if (handles_.getProcess(handle, process) !=
            GuestProcessHandleTable::Result::Success)
            return false;
        return startProcessObject(process);
    }

    // Process exit is terminal. All duplicated handles share the same object,
    // which remains signaled and cannot be reset after this transition.
    bool terminateProcess(Handle handle) {
        std::shared_ptr<GuestProcessSyncObject> process;
        if (handles_.getProcess(handle, process) !=
            GuestProcessHandleTable::Result::Success)
            return false;
        // Exit is terminal and deliberately non-idempotent at this ABI
        // boundary: a second terminate request must not report success.
        if (process->isExited() || !terminateProcessObject(process)) return false;
        return closeServiceSessionsForProcess(process->processId());
    }

    bool closeSession(Handle handle) {
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, GuestSyncObjectType::Session, object) !=
            GuestProcessHandleTable::Result::Success) return false;
        object->signal();
        notifyObject(object, SvcResult::SessionClosed);
        return true;
    }

    SvcResult resetSignal(Handle handle) {
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, object) != GuestProcessHandleTable::Result::Success)
            return SvcResult::InvalidHandle;
        if (object->type() == GuestSyncObjectType::Event) {
            if (!object->isReadableEvent()) return SvcResult::InvalidHandle;
            // Horizon ResetSignal on a ReadableEvent is not the idempotent
            // ClearEvent operation: an already-unsignaled event is InvalidState.
            if (!object->isSignaled()) return SvcResult::InvalidState;
        } else if (object->type() == GuestSyncObjectType::Process) {
            const auto process =
                std::dynamic_pointer_cast<GuestProcessSyncObject>(object);
            if (!process) return SvcResult::InvalidHandle;
            // A process may clear a pending state-change notification while it
            // is alive. Exited is permanently signaled; an unsignaled running
            // process and an exited process both return InvalidState.
            if (!process->resetStateChangeSignal()) return SvcResult::InvalidState;
            return SvcResult::Success;
        } else {
            return SvcResult::InvalidHandle;
        }
        object->resetSignal();
        return SvcResult::Success;
    }

    WaitSubmission waitSynchronization(
        uint64_t threadId, const Handle* objectHandles, size_t objectHandleCount,
        uint64_t outputIndexAddress, int64_t timeoutNs) {
        const auto thread = liveThreads_.find(threadId);
        if (thread == liveThreads_.end())
            return {WaitDisposition::InvalidHandle, SvcResult::InvalidHandle, -1};
        // A retained thread handle keeps the kernel object waitable after exit,
        // but the exited thread itself may not submit another wait.
        if (thread->second->isSignaled())
            return {WaitDisposition::InvalidState, SvcResult::InvalidState, -1};
        if (objectHandleCount > peanuts::cpu::GuestSyncSvcAbi::MaxWaitHandles ||
            (objectHandleCount != 0 && objectHandles == nullptr))
            return {WaitDisposition::InvalidArgument, SvcResult::OutOfRange, -1};
        if (pendingWaits_.count(threadId))
            return {WaitDisposition::InvalidState, SvcResult::InvalidState, -1};

        // Resolve guest handles into bounded stack storage, avoiding an
        // allocation before the wait-registration transaction begins.
        std::array<std::shared_ptr<GuestSyncObject>,
                   peanuts::cpu::GuestSyncSvcAbi::MaxWaitHandles> objects{};
        const auto resolveResult = handles_.getSynchronizationObjects(
            objectHandles, objectHandleCount, objects);
        if (resolveResult == GuestProcessHandleTable::Result::OutOfResource)
            return {WaitDisposition::ResourceFailure, SvcResult::OutOfResource, -1, false};
        if (resolveResult != GuestProcessHandleTable::Result::Success)
            return {WaitDisposition::InvalidHandle, SvcResult::InvalidHandle, -1};

        for (size_t i = 0; i < objectHandleCount; ++i) {
            if (objects[i]->isSignaled())
                return {WaitDisposition::Completed, SvcResult::Success,
                        static_cast<int32_t>(i)};
        }
        if (timeoutNs == 0)
            return {WaitDisposition::Completed, SvcResult::TimedOut, -1, false};
        if (thread->second->cancellationPending()) {
            thread->second->setCancellationPending(false);
            return {WaitDisposition::Completed, SvcResult::Cancelled, -1, false};
        }

        // A blocked wait must have both bounded completion storage and a
        // unique completion sequence already available. Keep this check after
        // the signaled/zero-timeout/cancellation fast paths so immediate waits
        // continue to work after the sequence space is exhausted.
        if (!hasCompletionSequenceCapacityForPendingWait())
            return {WaitDisposition::ResourceFailure, SvcResult::OutOfResource, -1, false};

        PendingWait pending{};
        pending.thread = thread->second;
        pending.threadId = threadId;
        pending.outputIndexAddress = outputIndexAddress;
        pending.objects = std::move(objects);
        pending.objectCount = objectHandleCount;
        if (timeoutNs > 0) pending.deadlineNs = makeDeadline(timeoutNs);
        try {
            // Allocate only the number of waiter links this wait actually needs.
            // Moving the vector into the pending-wait map keeps its element storage
            // stable, so object queues can retain intrusive pointers to its links.
            pending.waitLinks.resize(objectHandleCount);
            // Each accepted pending wait reserves one future completion slot.
            // Queued completions plus outstanding waits therefore fit without
            // allocation when any of those waits is signaled or cancelled.
            if (!reserveCompletionCapacityForPendingWait())
                return {WaitDisposition::ResourceFailure, SvcResult::OutOfResource, -1, false};
            const auto inserted = pendingWaits_.emplace(threadId, std::move(pending));
            if (!inserted.second)
                return {WaitDisposition::InvalidState, SvcResult::InvalidState, -1};

            auto& registeredWait = inserted.first->second;
            size_t linksAdded = 0;
            for (size_t i = 0; i < registeredWait.objectCount; ++i) {
                const auto& object = registeredWait.objects[i];
                const void* const signalKey = object->signalIdentity();
                auto queue = objectWaiters_.try_emplace(signalKey);
                auto& link = registeredWait.waitLinks[linksAdded];
                link.threadId = threadId;
                appendWaiter(queue.first->second, link);
                ++registeredWait.linkCount;
                ++linksAdded;
                if (waitRegistrationFailureAfterLinksForTesting_ &&
                    linksAdded >= *waitRegistrationFailureAfterLinksForTesting_) {
                    waitRegistrationFailureAfterLinksForTesting_.reset();
                    throw std::bad_alloc();
                }
            }
            waitRegistrationFailureAfterLinksForTesting_.reset();
            return {WaitDisposition::Blocked, SvcResult::Success, -1};
        } catch (...) {
            waitRegistrationFailureAfterLinksForTesting_.reset();
            const auto failed = pendingWaits_.find(threadId);
            if (failed != pendingWaits_.end()) {
                removeWaitLinks(failed->second);
                pendingWaits_.erase(failed);
            }
            return {WaitDisposition::ResourceFailure, SvcResult::OutOfResource, -1, false};
        }
    }

    // Host-side convenience overload; the guest SVC bridge passes its fixed ABI array.
    WaitSubmission waitSynchronization(uint64_t threadId,
                                       const std::vector<Handle>& objectHandles,
                                       uint64_t outputIndexAddress,
                                       int64_t timeoutNs) {
        return waitSynchronization(threadId, objectHandles.data(), objectHandles.size(),
                                   outputIndexAddress, timeoutNs);
    }

    bool cancelSynchronization(Handle threadHandle) {
        std::shared_ptr<GuestThreadSyncObject> thread;
        if (handles_.getThread(threadHandle, thread) !=
            GuestProcessHandleTable::Result::Success) return false;
        // Cancelling an already-terminated thread is an idempotent no-op:
        // there is no active wait and no future guest wait can be submitted.
        if (thread->isSignaled()) return true;
        const auto pending = pendingWaits_.find(thread->threadId());
        if (pending != pendingWaits_.end()) {
            completeWait(thread->threadId(), SvcResult::Cancelled, -1);
        } else {
            thread->setCancellationPending(true);
        }
        return true;
    }

    bool canTerminateThread(uint64_t threadId) const {
        const auto thread = liveThreads_.find(threadId);
        return thread != liveThreads_.end() && !thread->second->isSignaled();
    }

    bool terminateThread(uint64_t threadId) {
        const auto thread = liveThreads_.find(threadId);
        if (thread == liveThreads_.end() || thread->second->isSignaled()) return false;
        const auto object = thread->second;
        discardPendingWait(threadId);
        object->setCancellationPending(false);
        object->signal();
        notifyObject(object, SvcResult::Success);
        detachThreadFromProcess(threadId);
        if (handles_.referenceCount(object) == 0) {
            threadHandles_.erase(threadId);
            liveThreads_.erase(thread);
        }
        return true;
    }

    // Process shutdown is terminal for every guest thread. Pending waits belong
    // to those threads and must not produce scheduler completions after stop.
    // Keep still-referenced thread objects signaled and their handles valid;
    // the owner releases them on CloseHandle or the next process reset.
    void terminateAllThreads() {
        pendingWaits_.clear();
        objectWaiters_.clear();
        completions_.clear();
        completionHead_ = 0;
        for (auto it = liveThreads_.begin(); it != liveThreads_.end();) {
            const uint64_t threadId = it->first;
            const auto object = it->second;
            object->setCancellationPending(false);
            object->signal();
            detachThreadFromProcess(threadId);
            if (handles_.referenceCount(object) == 0) {
                threadHandles_.erase(threadId);
                it = liveThreads_.erase(it);
            } else {
                ++it;
            }
        }
        // This is a whole-runtime thread teardown. Clear any residual reverse
        // ownership links as well, so a stale index cannot pin a process record.
        processThreads_.clear();
        threadProcessIds_.clear();
    }

    void advanceTime(uint64_t nanoseconds) {
        virtualTimeNs_ = nanoseconds >
            std::numeric_limits<uint64_t>::max() - virtualTimeNs_
            ? std::numeric_limits<uint64_t>::max() : virtualTimeNs_ + nanoseconds;
        // Advance before erasing the current element; erase does not invalidate
        // other unordered-map iterators and no insertion occurs in this loop.
        for (auto it = pendingWaits_.begin(); it != pendingWaits_.end();) {
            if (it->second.deadlineNs && *it->second.deadlineNs <= virtualTimeNs_) {
                const uint64_t threadId = it->first;
                ++it;
                completeWait(threadId, SvcResult::TimedOut, -1);
            } else {
                ++it;
            }
        }
    }

    std::optional<Completion> peekCompletion() const {
        if (queuedCompletionCount() == 0) return std::nullopt;
        return completions_[completionHead_];
    }

    bool acknowledgeCompletion(uint64_t sequence) {
        // Acknowledgements advance a logical head instead of erasing the first
        // vector element. This keeps the common completion-drain operation O(1)
        // and preserves FIFO sequence validation.
        if (sequence == 0 || queuedCompletionCount() == 0 ||
            completions_[completionHead_].sequence != sequence)
            return false;
        ++completionHead_;
        if (completionHead_ == completions_.size()) {
            completions_.clear();
            completionHead_ = 0;
        }
        return true;
    }

    size_t pendingWaitCount() const { return pendingWaits_.size(); }
    // Deterministic allocation-failure injection and link inspection for native regression tests.
    void failWaitRegistrationAfterLinksForTesting(size_t successfulLinks) {
        waitRegistrationFailureAfterLinksForTesting_ = successfulLinks;
    }
    size_t waiterLinkCountForTesting(Handle handle) const {
        std::shared_ptr<GuestSyncObject> object;
        if (handles_.get(handle, object) != GuestProcessHandleTable::Result::Success)
            return 0;
        const auto it = objectWaiters_.find(object->signalIdentity());
        return it == objectWaiters_.end() ? 0 : it->second.size;
    }
    size_t queuedCompletionCount() const { return completions_.size() - completionHead_; }
    size_t completionCapacityForTesting() const { return completions_.capacity(); }
    size_t completionHeadForTesting() const { return completionHead_; }
    uint64_t nextObjectIdForTesting() const { return nextObjectId_; }
    bool setNextObjectIdForTesting(uint64_t objectId) {
        if (objectId == 0 || nextObjectId_ == 0 || objectId < nextObjectId_ ||
            handles_.count() != 0 || !liveThreads_.empty() ||
            !threadHandles_.empty() || !processes_.empty() ||
            !processThreads_.empty() || !threadProcessIds_.empty() ||
            !pendingWaits_.empty() || !objectWaiters_.empty() ||
            !completions_.empty()) return false;
        nextObjectId_ = objectId;
        return true;
    }
    uint64_t nextCompletionSequenceForTesting() const { return nextCompletionSequence_; }
    // Test-only control is monotonic and cannot revive an exhausted sequence
    // space. It is accepted only when no wait/completion can observe the change.
    bool setNextCompletionSequenceForTesting(uint64_t sequence) {
        if (sequence == 0 || nextCompletionSequence_ == 0 ||
            sequence < nextCompletionSequence_ || !pendingWaits_.empty() ||
            !completions_.empty()) return false;
        nextCompletionSequence_ = sequence;
        return true;
    }
    size_t handleCount() const { return handles_.count(); }
    uint64_t virtualTimeNs() const { return virtualTimeNs_; }
    GuestProcessHandleTable& handleTable() { return handles_; }
    const GuestProcessHandleTable& handleTable() const { return handles_; }

    bool threadHandle(uint64_t threadId, Handle& outHandle) const {
        const auto it = threadHandles_.find(threadId);
        if (it == threadHandles_.end() || !handles_.isValid(it->second)) return false;
        outHandle = it->second;
        return true;
    }

    bool threadIdForHandle(Handle handle, uint64_t& outThreadId) const {
        std::shared_ptr<GuestThreadSyncObject> thread;
        if (handles_.getThread(handle, thread) !=
            GuestProcessHandleTable::Result::Success) return false;
        if (liveThreads_.find(thread->threadId()) == liveThreads_.end()) return false;
        outThreadId = thread->threadId();
        return true;
    }

    bool discardUnstartedThread(uint64_t threadId, Handle handle) {
        const auto live = liveThreads_.find(threadId);
        const auto original = threadHandles_.find(threadId);
        if (live == liveThreads_.end() || pendingWaits_.count(threadId) != 0 ||
            original == threadHandles_.end() || original->second != handle ||
            handles_.referenceCount(handle) != 1)
            return false;
        std::shared_ptr<GuestThreadSyncObject> resolved;
        if (handles_.getThread(handle, resolved) !=
                GuestProcessHandleTable::Result::Success ||
            resolved->threadId() != threadId || resolved->isSignaled())
            return false;
        if (handles_.remove(handle) != GuestProcessHandleTable::Result::Success)
            return false;
        detachThreadFromProcess(threadId);
        threadHandles_.erase(original);
        liveThreads_.erase(live);
        return true;
    }

    void reset() {
        handles_.reset();
        serviceSessionOwners_.clear();
        liveThreads_.clear();
        threadHandles_.clear();
        processes_.clear();
        processThreads_.clear();
        threadProcessIds_.clear();
        pendingWaits_.clear();
        objectWaiters_.clear();
        completions_.clear();
        completionHead_ = 0;
        failProcessThreadRegistrationAfterOwnerSetForTesting_ = false;
        // Object IDs are runtime-lifetime tokens, not session counters.
        // A caller may still hold a shared_ptr obtained from the public handle
        // table when reset clears its entries. Preserve ID uniqueness across
        // sessions, and route waiters by shared signal-state identity rather
        // than numeric ID so stale or cross-runtime objects cannot alias.
        // Preserve zero as the exhausted sentinel; reset must not revive IDs.
        // Completion sequence IDs are runtime-lifetime tokens, not session
        // counters. Preserve the next value across reset so an acknowledgement
        // copied before reset can never match a completion from the next session.
        // In particular, keep zero exhausted: reset must not revive old IDs.
        virtualTimeNs_ = 0;
    }

private:
    bool closeServiceSessionsForProcess(uint64_t processId) {
        if (processId == 0) return false;
        for (;;) {
            Handle candidate = 0;
            for (const auto& owner : serviceSessionOwners_) {
                if (owner.second == processId) {
                    candidate = owner.first;
                    break;
                }
            }
            if (candidate == 0) return true;
            if (closeServiceSession(processId, candidate) !=
                ServiceSessionResult::Success)
                return false;
        }
    }

    struct WaiterLink {
        uint64_t threadId = 0;
        WaiterLink* previous = nullptr;
        WaiterLink* next = nullptr;
    };
    struct WaiterQueue {
        WaiterLink* head = nullptr;
        WaiterLink* tail = nullptr;
        size_t size = 0;
    };

    struct PendingWait {
        std::shared_ptr<GuestThreadSyncObject> thread;
        uint64_t threadId = 0;
        uint64_t outputIndexAddress = 0;
        std::array<std::shared_ptr<GuestSyncObject>,
                   peanuts::cpu::GuestSyncSvcAbi::MaxWaitHandles> objects{};
        std::vector<WaiterLink> waitLinks;
        size_t objectCount = 0;
        size_t linkCount = 0;
        std::optional<uint64_t> deadlineNs;
    };

    uint64_t allocateObjectId() {
        if (nextObjectId_ == 0) return 0;
        const uint64_t objectId = nextObjectId_;
        nextObjectId_ = objectId == std::numeric_limits<uint64_t>::max()
            ? 0 : objectId + 1;
        return objectId;
    }

    bool hasCompletionSequenceCapacityForPendingWait() const {
        if (nextCompletionSequence_ == 0) return false;
        // nextCompletionSequence_ is non-zero here, so the inclusive count
        // cannot overflow: UINT64_MAX - next + 1 is at most UINT64_MAX.
        const uint64_t remaining =
            std::numeric_limits<uint64_t>::max() - nextCompletionSequence_ + 1;
        return pendingWaits_.size() < remaining;
    }

    void compactCompletionQueue() {
        if (completionHead_ == 0) return;
        completions_.erase(completions_.begin(),
                           completions_.begin() + static_cast<std::ptrdiff_t>(completionHead_));
        completionHead_ = 0;
    }

    bool reserveCompletionCapacityForPendingWait() {
        const size_t queued = queuedCompletionCount();
        const size_t pending = pendingWaits_.size();
        const size_t maximum = completions_.max_size();
        // Check each subtraction before adding. This preserves one reserved
        // completion slot for every queued completion and every pending wait.
        if (queued >= maximum || pending > maximum - queued - 1) return false;
        const size_t required = queued + pending + 1;

        // Acknowledged prefix entries occupy vector size but no longer count as
        // queued completions. Compact only when the remaining tail cannot hold
        // all outstanding reservations plus this new wait.
        const size_t tailCapacity = completions_.capacity() - completions_.size();
        if (tailCapacity < pending + 1) compactCompletionQueue();
        if (completions_.capacity() < required) completions_.reserve(required);
        return true;
    }

    bool createObject(GuestSyncObjectType type, Handle& outHandle, bool signaled) {
        outHandle = 0;
        try {
            const uint64_t objectId = allocateObjectId();
            if (objectId == 0) return false;
            auto object = std::make_shared<GuestSyncObject>(objectId, type, signaled);
            return handles_.insert(object, outHandle) ==
                   GuestProcessHandleTable::Result::Success;
        } catch (...) {
            outHandle = 0;
            return false;
        }
    }

    uint64_t allocateProcessId() {
        if (nextProcessId_ == 0) return 0;
        const uint64_t processId = nextProcessId_;
        nextProcessId_ = processId == std::numeric_limits<uint64_t>::max()
            ? 0 : processId + 1;
        return processId;
    }

    bool startProcessObject(
        const std::shared_ptr<GuestProcessSyncObject>& process) {
        if (!process || !process->start()) return false;
        notifyObject(process, SvcResult::Success);
        return true;
    }

    bool terminateProcessObject(
        const std::shared_ptr<GuestProcessSyncObject>& process) {
        if (!process || !process->terminate()) return false;
        terminateProcessThreads(process->processId());
        notifyObject(process, SvcResult::Success);
        return true;
    }

    void detachThreadFromProcess(uint64_t threadId) {
        const auto owner = threadProcessIds_.find(threadId);
        if (owner == threadProcessIds_.end()) return;
        const uint64_t processId = owner->second;
        threadProcessIds_.erase(owner);
        const auto processThreads = processThreads_.find(processId);
        if (processThreads == processThreads_.end()) return;
        processThreads->second.erase(threadId);
        if (processThreads->second.empty()) processThreads_.erase(processThreads);
    }

    void terminateProcessThreads(uint64_t processId) {
        // First detach every wait owned by this process before signaling any
        // child. Otherwise terminating child B could complete a wait belonging
        // to child A, then A itself would be killed with a stale completion
        // still queued for a thread that can never resume.
        const auto initialOwned = processThreads_.find(processId);
        if (initialOwned == processThreads_.end()) return;
        const auto& childIds = initialOwned->second;
        for (const uint64_t threadId : childIds)
            discardPendingWait(threadId);
        auto firstActiveCompletion = completions_.begin() +
            static_cast<std::ptrdiff_t>(completionHead_);
        const auto retainedEnd = std::remove_if(firstActiveCompletion, completions_.end(),
            [&childIds](const Completion& completion) {
                return childIds.count(completion.threadId) != 0;
            });
        completions_.erase(retainedEnd, completions_.end());
        if (completionHead_ == completions_.size()) {
            completions_.clear();
            completionHead_ = 0;
        }

        // Signal each child only after all intra-process waits and already
        // queued completions have been discarded. External observers remain
        // registered and are woken by the thread's terminal signal.
        for (;;) {
            const auto owned = processThreads_.find(processId);
            if (owned == processThreads_.end() || owned->second.empty()) return;
            const uint64_t threadId = *owned->second.begin();
            const auto thread = liveThreads_.find(threadId);
            if (thread != liveThreads_.end()) {
                const auto object = thread->second;
                object->setCancellationPending(false);
                if (!object->isSignaled()) {
                    object->signal();
                    notifyObject(object, SvcResult::Success);
                }
                if (handles_.referenceCount(object) == 0) {
                    threadHandles_.erase(threadId);
                    liveThreads_.erase(thread);
                }
            }
            detachThreadFromProcess(threadId);
            // A stale reverse index must not pin the process-owner map.
            const auto remaining = processThreads_.find(processId);
            if (remaining != processThreads_.end() &&
                remaining->second.count(threadId) != 0) {
                remaining->second.erase(threadId);
                if (remaining->second.empty()) processThreads_.erase(remaining);
            }
        }
    }

    void tryReclaimProcess(
        const std::shared_ptr<GuestProcessSyncObject>& process) {
        if (!process || !process->isExited() ||
            handles_.referenceCount(process) != 0) return;
        const auto waiters = objectWaiters_.find(process->signalIdentity());
        if (waiters != objectWaiters_.end() && waiters->second.size != 0) return;
        const auto ownedThreads = processThreads_.find(process->processId());
        if (ownedThreads != processThreads_.end() && !ownedThreads->second.empty())
            return;
        const auto owner = processes_.find(process->processId());
        if (owner != processes_.end() && owner->second == process)
            processes_.erase(owner);
    }

    uint64_t makeDeadline(int64_t timeoutNs) const {
        const uint64_t duration = static_cast<uint64_t>(timeoutNs);
        return duration > std::numeric_limits<uint64_t>::max() - virtualTimeNs_
            ? std::numeric_limits<uint64_t>::max() : virtualTimeNs_ + duration;
    }

    static uint32_t resultCode(SvcResult result) {
        return static_cast<uint32_t>(result);
    }

    static void appendWaiter(WaiterQueue& queue, WaiterLink& link) {
        link.previous = queue.tail;
        link.next = nullptr;
        if (queue.tail) queue.tail->next = &link;
        else queue.head = &link;
        queue.tail = &link;
        ++queue.size;
    }

    static void unlinkWaiter(WaiterQueue& queue, WaiterLink& link) {
        if (link.previous) link.previous->next = link.next;
        else queue.head = link.next;
        if (link.next) link.next->previous = link.previous;
        else queue.tail = link.previous;
        link.previous = nullptr;
        link.next = nullptr;
        --queue.size;
    }

    void removeWaitLinks(PendingWait& pending) {
        // Each pending wait owns a compact, exactly-sized vector of intrusive
        // links. Any object backlink can be removed in O(1), with no separate
        // allocation per queue node and no fixed 64-entry array per wait.
        for (size_t i = 0; i < pending.linkCount; ++i) {
            const auto& object = pending.objects[i];
            auto it = objectWaiters_.find(object->signalIdentity());
            if (it == objectWaiters_.end()) continue;
            unlinkWaiter(it->second, pending.waitLinks[i]);
            if (it->second.size == 0) objectWaiters_.erase(it);
        }
    }

    void completeWait(uint64_t threadId, SvcResult result, int32_t index) {
        auto it = pendingWaits_.find(threadId);
        if (it == pendingWaits_.end()) return;
        PendingWait& pending = it->second;
        if (result == SvcResult::SessionClosed) result = SvcResult::Success;
        // Completion storage was reserved before accepting this wait. Publish
        // first, then remove the pending record and its reverse links.
        const uint64_t sequence = nextCompletionSequence_;
        // Every pending wait owns one reserved sequence. The acceptance check
        // makes exhaustion unreachable while a wait is pending; never wrap to
        // zero and then back to a previously issued identifier.
        if (sequence == 0) return;
        // Acknowledged entries at the front may consume the physical vector
        // capacity even though they no longer count toward reservations.
        if (completions_.size() == completions_.capacity()) compactCompletionQueue();
        completions_.push_back({sequence, threadId, pending.outputIndexAddress,
                                index, resultCode(result)});
        nextCompletionSequence_ =
            sequence == std::numeric_limits<uint64_t>::max() ? 0 : sequence + 1;
        removeWaitLinks(pending);
        pendingWaits_.erase(it);
    }

    void discardPendingWait(uint64_t threadId) {
        const auto it = pendingWaits_.find(threadId);
        if (it == pendingWaits_.end()) return;
        removeWaitLinks(it->second);
        pendingWaits_.erase(it);
    }

    int32_t firstObjectIndex(const PendingWait& pending,
                             const void* signal) const {
        for (size_t i = 0; i < pending.objectCount; ++i)
            if (pending.objects[i]->signalIdentity() == signal)
                return static_cast<int32_t>(i);
        return -1;
    }

    void notifyObject(const std::shared_ptr<GuestSyncObject>& object,
                      SvcResult result) {
        const void* const signalKey = object->signalIdentity();
        // Process the oldest waiter first. Re-find the list because completing
        // a wait removes its backlinks from this and possibly other lists.
        for (;;) {
            auto waiters = objectWaiters_.find(signalKey);
            if (waiters == objectWaiters_.end()) return;
            if (waiters->second.head == nullptr) {
                objectWaiters_.erase(waiters);
                return;
            }
            WaiterLink* const link = waiters->second.head;
            const uint64_t threadId = link->threadId;
            const auto pending = pendingWaits_.find(threadId);
            if (pending == pendingWaits_.end()) {
                unlinkWaiter(waiters->second, *link);
                if (waiters->second.size == 0) objectWaiters_.erase(waiters);
                continue;
            }
            const int32_t index = firstObjectIndex(pending->second, signalKey);
            if (index < 0) {
                unlinkWaiter(waiters->second, *link);
                if (waiters->second.size == 0) objectWaiters_.erase(waiters);
                continue;
            }
            completeWait(threadId, result, index);
        }
    }

    GuestProcessHandleTable handles_;
    std::unordered_map<Handle, uint64_t> serviceSessionOwners_;
    std::unordered_map<uint64_t, std::shared_ptr<GuestThreadSyncObject>> liveThreads_;
    std::unordered_map<uint64_t, Handle> threadHandles_;
    // Strong process-manager ownership, independent of guest handle aliases.
    std::unordered_map<uint64_t, std::shared_ptr<GuestProcessSyncObject>> processes_;
    std::unordered_map<uint64_t, std::unordered_set<uint64_t>> processThreads_;
    std::unordered_map<uint64_t, uint64_t> threadProcessIds_;
    std::unordered_map<uint64_t, PendingWait> pendingWaits_;
    std::unordered_map<const void*, WaiterQueue> objectWaiters_;
    std::vector<Completion> completions_;
    size_t completionHead_ = 0;
    uint64_t nextObjectId_ = 1;
    uint64_t nextProcessId_ = 1;
    uint64_t nextCompletionSequence_ = 1;
    uint64_t virtualTimeNs_ = 0;
    std::optional<size_t> waitRegistrationFailureAfterLinksForTesting_;
    bool failProcessThreadRegistrationAfterOwnerSetForTesting_ = false;
};

} // namespace peanuts::runtime
