#pragma once

#include "guest_address_space.h"
#include "guest_cpu_adapter_contract.h"

#include <cstdint>
#include <algorithm>
#include <memory>
#include <unordered_map>
#include <vector>

namespace peanuts::runtime {

// Single-owner lifecycle model. This class tracks saved thread contexts; it
// does not schedule threads or execute guest code.
class GuestProcessSession {
public:
    enum class State : uint8_t { Empty, Created, Loading, Ready, Running, Stopping, Stopped, Faulted };
    enum class ThreadState : uint8_t { Initialized, Ready, Running, Blocked, Exited, Faulted };

    struct ThreadRecord {
        uint64_t id = 0;
        peanuts::cpu::A64ThreadState context{};
        ThreadState state = ThreadState::Ready;
        int32_t priority = 0;
        int32_t idealCoreId = 0;
        peanuts::cpu::ExitRecord lastExit{};
    };

    bool create(std::unique_ptr<peanuts::cpu::GuestAddressSpace> addressSpace) {
        if (state_ != State::Empty || !addressSpace) return false;
        addressSpace_ = std::move(addressSpace);
        state_ = State::Created;
        return true;
    }

    // Bind the session-owned address space to exactly one manager process.
    // The owner ID remains attached after terminal release for diagnostics until
    // reset; it can never be rebound to a different process.
    bool bindAddressSpaceOwner(uint64_t processId) {
        if (state_ != State::Created || !addressSpace_ || processId == 0 ||
            addressSpaceOwnerProcessId_ != 0) return false;
        addressSpaceOwnerProcessId_ = processId;
        return true;
    }

    uint64_t addressSpaceOwnerProcessId() const {
        return addressSpaceOwnerProcessId_;
    }

    bool ownsAddressSpace(uint64_t processId) const {
        return processId != 0 && processId == addressSpaceOwnerProcessId_ &&
               static_cast<bool>(addressSpace_);
    }

    bool beginLoading() {
        if (state_ != State::Created) return false;
        state_ = State::Loading;
        return true;
    }

    bool finishLoading() {
        if (state_ != State::Loading || !addressSpace_) return false;
        state_ = State::Ready;
        return true;
    }

    bool addThread(uint64_t id, const peanuts::cpu::A64ThreadState& context,
                    ThreadState initialState = ThreadState::Ready,
                    int32_t priority = 0, int32_t idealCoreId = 0) {
        if (state_ != State::Ready || id == 0 || threads_.count(id) != 0 ||
            (initialState != ThreadState::Ready &&
             initialState != ThreadState::Initialized)) return false;
        ThreadRecord record{};
        record.id = id;
        record.context = context;
        record.state = initialState;
        record.priority = priority;
        record.idealCoreId = idealCoreId;
        threads_.emplace(id, record);
        return true;
    }

    // Roll back a just-created Ready thread when process-owned kernel-object
    // registration fails. A thread already visible to a scheduler cannot be removed.
    bool removeReadyThread(uint64_t id) {
        if (state_ != State::Ready) return false;
        const auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Ready) return false;
        threads_.erase(it);
        return true;
    }
    bool removeInitializedThread(uint64_t id) {
        if (state_ != State::Ready) return false;
        const auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Initialized)
            return false;
        threads_.erase(it);
        return true;
    }

    // Reclaim the session-side record after the scheduler has observed
    // termination and execution resources have been retired. The independent
    // process-owned thread sync object remains waitable until its handles close.
    bool removeExitedThread(uint64_t id) {
        if (state_ != State::Ready) return false;
        const auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Exited)
            return false;
        threads_.erase(it);
        return true;
    }

    bool containsThread(uint64_t id) const {
        return threads_.find(id) != threads_.end();
    }

    bool canTerminateThread(uint64_t id) const {
        if (state_ != State::Ready) return false;
        const auto it = threads_.find(id);
        return it != threads_.end() &&
            (it->second.state == ThreadState::Initialized ||
             it->second.state == ThreadState::Ready ||
             it->second.state == ThreadState::Blocked);
    }

    bool startCreatedThread(uint64_t id) {
        if (state_ != State::Ready) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Initialized)
            return false;
        it->second.state = ThreadState::Ready;
        return true;
    }


    // At most one thread may be Running: execution ownership remains with the
    // future scheduler/backend, not this bookkeeping object.
    bool startThread(uint64_t id) {
        if (state_ != State::Ready) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Ready)
            return false;
        it->second.state = ThreadState::Running;
        state_ = State::Running;
        return true;
    }

    bool updateReadyThreadContext(uint64_t id, const peanuts::cpu::A64ThreadState& context) {
        if (state_ != State::Ready) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Ready) return false;
        it->second.context = context;
        return true;
    }

    bool failReadyThread(uint64_t id, const peanuts::cpu::A64ThreadState& context,
                         const peanuts::cpu::ExitRecord& exit) {
        if (state_ != State::Ready || exit.kind == peanuts::cpu::ExitKind::None) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Ready) return false;
        it->second.context = context;
        it->second.lastExit = exit;
        it->second.state = ThreadState::Faulted;
        state_ = State::Faulted;
        return true;
    }

    // Explicit host-side termination for a quiescent guest thread.
    // This is lifecycle bookkeeping, not a Horizon thread-exit SVC.
    bool terminateThread(uint64_t id) {
        if (!canTerminateThread(id)) return false;
        auto it = threads_.find(id);
        if (it == threads_.end()) return false;
        it->second.state = ThreadState::Exited;
        it->second.lastExit.kind = peanuts::cpu::ExitKind::ExplicitStop;
        updateQuiescentState();
        return true;
    }

    size_t liveThreadCount() const {
        size_t count = 0;
        for (const auto& entry : threads_) {
            if (entry.second.state != ThreadState::Exited &&
                entry.second.state != ThreadState::Faulted) ++count;
        }
        return count;
    }

    bool blockThread(uint64_t id) {
        if (state_ != State::Running) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Running)
            return false;
        it->second.state = ThreadState::Blocked;
        updateQuiescentState();
        return true;
    }

    // A synchronous SVC returns after the execution owner has quiesced.
    // This transition records that service boundary and blocks the Ready
    // thread without pretending a host thread or Horizon wait object exists.
    bool blockReadyThread(uint64_t id,
                          const peanuts::cpu::A64ThreadState& context,
                          const peanuts::cpu::ExitRecord& exit) {
        if (state_ != State::Ready ||
            exit.kind != peanuts::cpu::ExitKind::SupervisorCall ||
            exit.guestPc != context.pc) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Ready)
            return false;
        it->second.context = context;
        it->second.lastExit = exit;
        it->second.state = ThreadState::Blocked;
        return true;
    }

    bool resumeThread(uint64_t id) {
        if (state_ != State::Ready) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Blocked)
            return false;
        // Waking a thread only makes it runnable. The executor/scheduler
        // must select it through startThread() before guest code can run.
        it->second.state = ThreadState::Ready;
        return true;
    }

    // Synchronization completion updates the saved return register and changes
    // Blocked -> Ready as one session transition. The scheduler reserves its
    // ready-queue slot before calling this method.
    bool resumeThreadWithContext(
        uint64_t id, const peanuts::cpu::A64ThreadState& context) {
        if (state_ != State::Ready) return false;
        auto it = threads_.find(id);
        if (it == threads_.end() || it->second.state != ThreadState::Blocked)
            return false;
        it->second.context = context;
        it->second.state = ThreadState::Ready;
        return true;
    }

    bool saveThreadExit(uint64_t id, const peanuts::cpu::A64ThreadState& context,
                        const peanuts::cpu::ExitRecord& exit) {
        auto it = threads_.find(id);
        if ((state_ != State::Running && state_ != State::Stopping) ||
            it == threads_.end() || it->second.state != ThreadState::Running ||
            exit.kind == peanuts::cpu::ExitKind::None) return false;
        it->second.context = context;
        it->second.lastExit = exit;

        if (isFault(exit.kind)) {
            it->second.state = ThreadState::Faulted;
            state_ = State::Faulted;
        } else if (state_ == State::Stopping ||
                   exit.kind == peanuts::cpu::ExitKind::ExplicitStop) {
            it->second.state = ThreadState::Exited;
            updateQuiescentState();
        } else {
            it->second.state = ThreadState::Ready;
            updateQuiescentState();
        }
        return true;
    }

    // Faulted is terminal and remains observable until reset(); a stop request
    // must never turn a guest fault into an apparently clean shutdown.
    bool requestStop() {
        if (state_ != State::Ready && state_ != State::Running) return false;
        for (auto& entry : threads_) {
            if (entry.second.state == ThreadState::Initialized ||
                entry.second.state == ThreadState::Ready ||
                entry.second.state == ThreadState::Blocked)
                entry.second.state = ThreadState::Exited;
        }
        if (hasRunningThread()) {
            state_ = State::Stopping;
        } else {
            state_ = State::Stopped;
        }
        return true;
    }

    bool confirmStopped() {
        if (state_ != State::Stopping || hasRunningThread() ||
            hasBlockedThread()) return false;
        state_ = State::Stopped;
        return true;
    }

    bool thread(uint64_t id, ThreadRecord& output) const {
        const auto it = threads_.find(id);
        if (it == threads_.end()) return false;
        output = it->second;
        return true;
    }
    std::vector<uint64_t> readyThreadIds() const {
        std::vector<uint64_t> ids;
        ids.reserve(threads_.size());
        for (const auto& entry : threads_) {
            if (entry.second.state == ThreadState::Ready)
                ids.push_back(entry.first);
        }
        std::sort(ids.begin(), ids.end());
        return ids;
    }

    // Authoritative retry snapshot for scheduler-owned exit cleanup. Exited
    // records remain present until all executor resources (including TLS) are
    // released, so this can recover an ID even if scheduler queue allocation
    // failed while recording the original reap attempt.
    std::vector<uint64_t> exitedThreadIds() const {
        std::vector<uint64_t> ids;
        ids.reserve(threads_.size());
        for (const auto& entry : threads_) {
            if (entry.second.state == ThreadState::Exited)
                ids.push_back(entry.first);
        }
        std::sort(ids.begin(), ids.end());
        return ids;
    }


    State state() const { return state_; }
    size_t threadCount() const { return threads_.size(); }
    bool hasAddressSpace() const { return static_cast<bool>(addressSpace_); }
    peanuts::cpu::GuestAddressSpace* addressSpace() { return addressSpace_.get(); }
    const peanuts::cpu::GuestAddressSpace* addressSpace() const { return addressSpace_.get(); }

    // Release the entire process address space only after the owning
    // process is terminal and no guest thread can still execute against it.
    // The session state and owner ID remain available for post-exit diagnostics.
    bool releaseAddressSpace(uint64_t processId) {
        if (!ownsAddressSpace(processId) ||
            (state_ != State::Stopped && state_ != State::Faulted))
            return false;
        // Blocked records are inert once the owning process is terminal;
        // its sync waits have already been discarded by process teardown.
        // Only a still-Running guest can hold an execution reference to memory.
        for (const auto& entry : threads_) {
            if (entry.second.state == ThreadState::Running)
                return false;
        }
        addressSpace_.reset();
        return true;
    }

    void reset() {
        threads_.clear();
        addressSpace_.reset();
        addressSpaceOwnerProcessId_ = 0;
        state_ = State::Empty;
    }

private:
    static bool isFault(peanuts::cpu::ExitKind kind) {
        return kind == peanuts::cpu::ExitKind::MemoryFault ||
               kind == peanuts::cpu::ExitKind::GuestException ||
               kind == peanuts::cpu::ExitKind::UnsupportedInstructionPath ||
               kind == peanuts::cpu::ExitKind::UnsupportedExclusiveAccess ||
               kind == peanuts::cpu::ExitKind::UnexpectedHalt ||
               kind == peanuts::cpu::ExitKind::UnsupportedSupervisorCall;
    }

    bool hasRunningThread() const {
        for (const auto& entry : threads_)
            if (entry.second.state == ThreadState::Running) return true;
        return false;
    }

    bool hasBlockedThread() const {
        for (const auto& entry : threads_)
            if (entry.second.state == ThreadState::Blocked) return true;
        return false;
    }

    void updateQuiescentState() {
        if (state_ == State::Stopping) {
            if (!hasRunningThread() && !hasBlockedThread()) state_ = State::Stopped;
            return;
        }
        state_ = hasRunningThread() ? State::Running : State::Ready;
    }

    State state_ = State::Empty;
    std::unique_ptr<peanuts::cpu::GuestAddressSpace> addressSpace_;
    uint64_t addressSpaceOwnerProcessId_ = 0;
    std::unordered_map<uint64_t, ThreadRecord> threads_;
};

} // namespace peanuts::runtime
