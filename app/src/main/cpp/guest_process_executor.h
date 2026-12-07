#pragma once
#include "dynarmic_a64_adapter.h"
#include "guest_process_session.h"
#include <dynarmic/interface/exclusive_monitor.h>
#include <cstdint>
#include <memory>
#include <unordered_map>
#include <vector>

namespace peanuts::runtime {
// Synchronous single-host-thread executor, not a Horizon scheduler.
class GuestProcessExecutor {
public:
    using Session = GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;
    bool create(std::unique_ptr<peanuts::cpu::GuestAddressSpace> memory) {
        if (!session_.create(std::move(memory))) return false;
        exclusiveMonitor_ = std::make_unique<Dynarmic::ExclusiveMonitor>(kMaxGuestProcessors);
        nextProcessorId_ = 0;
        reusableProcessorIds_.clear();
        return true;
    }
    bool beginLoading() { return session_.beginLoading(); }
    bool finishLoading() { return session_.finishLoading(); }

    bool addThread(uint64_t id, const peanuts::cpu::A64ThreadState& state) {
        if (session_.state() != Session::State::Ready || !session_.addressSpace() ||
            adapters_.count(id) || !exclusiveMonitor_ ||
            nextProcessorId_ >= kMaxGuestProcessors) return false;
        const bool reusedProcessorId = !reusableProcessorIds_.empty();
        const size_t processorId = reusedProcessorId
            ? reusableProcessorIds_.back() : nextProcessorId_;
        if (!reusedProcessorId && processorId >= kMaxGuestProcessors) return false;
        auto cpu = std::make_unique<peanuts::cpu::DynarmicA64Adapter>(
            *session_.addressSpace(), exclusiveMonitor_.get(), processorId);
        if (!cpu->valid() || !session_.addThread(id, state)) {
            if (reusedProcessorId) reusableProcessorIds_.push_back(processorId);
            return false;
        }
        if (reusedProcessorId) reusableProcessorIds_.pop_back();
        else ++nextProcessorId_;
        adapters_.emplace(id, std::move(cpu));
        processorIds_.emplace(id, processorId);
        return true;
    }

    peanuts::cpu::ExitRecord runSlice(uint64_t id, uint64_t tickBudget) {
        using peanuts::cpu::ExitKind;
        peanuts::cpu::ExitRecord rejected{};
        rejected.kind = ExitKind::InvalidRequest;

        // Invalid caller input must not start or mutate a guest thread.
        if (tickBudget == 0) return rejected;

        ThreadRecord thread{};
        auto it = adapters_.find(id);
        if (it == adapters_.end() || !session_.thread(id, thread) ||
            thread.state != Session::ThreadState::Ready ||
            !session_.startThread(id)) return rejected;

        if (!it->second->restoreThread(thread.context)) {
            peanuts::cpu::ExitRecord fault{};
            fault.kind = ExitKind::GuestException;
            fault.guestPc = thread.context.pc;
            session_.saveThreadExit(id, thread.context, fault);
            return fault;
        }

        auto exit = it->second->runSlice(tickBudget);
        // Once a thread has been marked Running, a rejected backend call or
        // an empty exit is an internal execution failure, never a clean stop.
        if (exit.kind == ExitKind::None || exit.kind == ExitKind::InvalidRequest) {
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = thread.context.pc;
        }

        peanuts::cpu::A64ThreadState saved{};
        if (!it->second->saveThread(saved)) {
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = thread.context.pc;
            session_.saveThreadExit(id, thread.context, exit);
            return exit;
        }

        // Dynarmic may expose a post-halt PC that is not useful after a
        // callback-triggered memory fault. Preserve the callback's faulting
        // PC in the saved guest context for terminal fault diagnostics.
        if (exit.kind == ExitKind::MemoryFault ||
            exit.kind == ExitKind::GuestException ||
            exit.kind == ExitKind::UnsupportedInstructionPath ||
            exit.kind == ExitKind::UnsupportedExclusiveAccess) {
            saved.pc = exit.guestPc;
        }

        if (!session_.saveThreadExit(id, saved, exit)) {
            // Preserve a visible terminal failure instead of returning a
            // fabricated exception while leaving the process Running.
            exit.kind = ExitKind::UnexpectedHalt;
            exit.guestPc = saved.pc;
            session_.saveThreadExit(id, saved, exit);
        }
        return exit;
    }

    bool blockThread(uint64_t id) { return session_.blockThread(id); }
    bool terminateThread(uint64_t id) {
        if (!session_.terminateThread(id)) return false;
        const auto adapter = adapters_.find(id);
        if (adapter != adapters_.end()) {
            adapter->second->clearExclusiveState();
            adapters_.erase(adapter); // Destroy the per-thread JIT before process memory is released.
            const auto slot = processorIds_.find(id);
            if (slot != processorIds_.end()) {
                reusableProcessorIds_.push_back(slot->second);
                processorIds_.erase(slot);
            }
        }
        return true;
    }
    size_t liveThreadCount() const { return session_.liveThreadCount(); }
    bool resumeThread(uint64_t id) { return session_.resumeThread(id); }
    bool requestStop() { return session_.requestStop(); }
    void reset() {
        adapters_.clear(); // JITs reference the session-owned address space.
        processorIds_.clear();
        reusableProcessorIds_.clear();
        session_.reset();
        exclusiveMonitor_.reset();
        nextProcessorId_ = 0;
    }
    Session::State state() const { return session_.state(); }
    size_t threadCount() const { return session_.threadCount(); }
    bool hasAddressSpace() const { return session_.hasAddressSpace(); }
    peanuts::cpu::GuestAddressSpace* addressSpace() { return session_.addressSpace(); }
    const peanuts::cpu::GuestAddressSpace* addressSpace() const { return session_.addressSpace(); }
    bool thread(uint64_t id, ThreadRecord& out) const { return session_.thread(id, out); }
private:
    static constexpr size_t kMaxGuestProcessors = 64;
    Session session_;
    std::unique_ptr<Dynarmic::ExclusiveMonitor> exclusiveMonitor_;
    size_t nextProcessorId_ = 0;
    std::vector<size_t> reusableProcessorIds_;
    std::unordered_map<uint64_t, size_t> processorIds_;
    std::unordered_map<uint64_t, std::unique_ptr<peanuts::cpu::DynarmicA64Adapter>> adapters_;
};
} // namespace peanuts::runtime
