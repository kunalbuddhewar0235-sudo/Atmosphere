#pragma once
#include "dynarmic_a64_adapter.h"
#include "guest_process_session.h"
#include "guest_svc_dispatcher.h"
#include "guest_process_sync_runtime.h"
#include "guest_sync_svc_handlers.h"
#include "guest_processor_slot_pool.h"
#include <dynarmic/interface/exclusive_monitor.h>
#include <cstdint>
#include <memory>
#include <unordered_map>
#include <vector>
#include <string_view>

namespace peanuts::runtime {
// Synchronous single-host-thread executor, not a Horizon scheduler.
class GuestProcessExecutor {
public:
    using Session = GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;
    bool create(std::unique_ptr<peanuts::cpu::GuestAddressSpace> memory) {
        if (!session_.create(std::move(memory))) return false;
        try {
            syncRuntime_.reset();
            exclusiveMonitor_ = std::make_unique<Dynarmic::ExclusiveMonitor>(kMaxGuestProcessors);
            processorSlots_.reset();
            dispatchedSvcPcs_.clear();
            svcDispatcher_.clear();
            if (!peanuts::cpu::registerCoreGuestSvcHandlers(svcDispatcher_) ||
                registerGuestSyncSvcHandlers(
                    svcDispatcher_, syncRuntime_, *session_.addressSpace()) !=
                    peanuts::cpu::GuestSvcDisposition::Handled) {
                reset();
                return false;
            }
            return true;
        } catch (...) {
            // Creation is transactional: do not leave a Created session without
            // its process-wide monitor or a partially initialized SVC registry.
            reset();
            return false;
        }
    }
    bool beginLoading() { return session_.beginLoading(); }
    bool finishLoading() { return session_.finishLoading(); }

    bool addThread(uint64_t id, const peanuts::cpu::A64ThreadState& state) {
        if (session_.state() != Session::State::Ready || !session_.addressSpace() ||
            adapters_.count(id) || processorIds_.count(id) || !exclusiveMonitor_)
            return false;

        size_t processorId = 0;
        if (!processorSlots_.acquire(processorId)) return false;

        bool adapterInserted = false;
        bool processorInserted = false;
        bool sessionInserted = false;
        try {
            auto cpu = std::make_unique<peanuts::cpu::DynarmicA64Adapter>(
                *session_.addressSpace(), exclusiveMonitor_.get(), processorId);
            if (!cpu->valid()) {
                processorSlots_.release(processorId);
                return false;
            }

            const auto adapterResult = adapters_.emplace(id, std::move(cpu));
            if (!adapterResult.second) {
                processorSlots_.release(processorId);
                return false;
            }
            adapterInserted = true;

            const auto processorResult = processorIds_.emplace(id, processorId);
            if (!processorResult.second) {
                adapters_.erase(id);
                processorSlots_.release(processorId);
                return false;
            }
            processorInserted = true;

            // Create the session record and its process-owned thread handle
            // as one transaction. A failed handle allocation removes the
            // still-unpublished Ready session record and retires its JIT slot.
            if (!session_.addThread(id, state)) {
                processorIds_.erase(id);
                adapters_.erase(id);
                processorSlots_.release(processorId);
                return false;
            }
            sessionInserted = true;
            peanuts::runtime::GuestProcessSyncRuntime::Handle threadHandle = 0;
            if (!syncRuntime_.registerThread(id, threadHandle)) {
                session_.removeReadyThread(id);
                sessionInserted = false;
                processorIds_.erase(id);
                adapters_.erase(id);
                processorSlots_.release(processorId);
                return false;
            }
            return true;
        } catch (...) {
            if (sessionInserted) session_.removeReadyThread(id);
            if (processorInserted) processorIds_.erase(id);
            if (adapterInserted) adapters_.erase(id);
            processorSlots_.release(processorId);
            return false;
        }
    }

    bool registerSvcHandler(uint32_t svcNumber, std::string_view evidence,
                            peanuts::cpu::GuestSvcDispatcher::Handler handler) {
        return svcDispatcher_.registerVerified(svcNumber, evidence, std::move(handler));
    }

    peanuts::cpu::GuestSvcResult dispatchSvc(uint64_t id,
                                              const peanuts::cpu::ExitRecord& exit) {
        using namespace peanuts::cpu;
        if (exit.kind != ExitKind::SupervisorCall) return {GuestSvcDisposition::Invalid, exit.svcNumber};
        ThreadRecord record{};
        if (session_.state() != Session::State::Ready ||
            !session_.thread(id, record) ||
            record.state != Session::ThreadState::Ready ||
            record.lastExit.kind != ExitKind::SupervisorCall ||
            record.lastExit.svcNumber != exit.svcNumber ||
            record.lastExit.guestPc != exit.guestPc) {
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        }
        const auto dispatched = dispatchedSvcPcs_.find(id);
        if (dispatched != dispatchedSvcPcs_.end() &&
            dispatched->second == exit.guestPc)
            return {GuestSvcDisposition::Invalid, exit.svcNumber};

        GuestSvcContext context{};
        if (!makeGuestSvcContext(exit, record.context, context))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        context.threadId = id;

        const auto result = svcDispatcher_.dispatch(exit.svcNumber, context);
        if (result.disposition == GuestSvcDisposition::Handled) {
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.updateReadyThreadContext(id, record.context))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            dispatchedSvcPcs_[id] = exit.guestPc;
            return result;
        }
        if (result.disposition == GuestSvcDisposition::Blocked) {
            // Only an explicitly registered service can request this transition.
            // Persist its register results before the scheduler parks the thread.
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.blockReadyThread(id, record.context, exit))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            dispatchedSvcPcs_[id] = exit.guestPc;
            return result;
        }
        if (result.disposition == GuestSvcDisposition::ThreadExit) {
            for (unsigned i = 0; i < 8; ++i) record.context.x[i] = context.x[i];
            if (!session_.updateReadyThreadContext(id, record.context) ||
                !terminateThread(id))
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            // A terminal thread cannot replay this SVC; terminateThread()
            // retires its replay guard together with its JIT/processor slot.
            return result;
        }
        if (result.disposition == GuestSvcDisposition::ProcessExit) {
            // runSlice() has returned before dispatch; the synchronous executor
            // therefore owns a quiescent process boundary. requestStop() marks
            // every Ready/Blocked guest thread exited and moves the process to
            // Stopped. Retire every JIT before the address space can be reset.
            if (!session_.requestStop())
                return {GuestSvcDisposition::Invalid, exit.svcNumber};
            for (auto& entry : adapters_) {
                if (entry.second) entry.second->clearExclusiveState();
            }
            adapters_.clear();
            processorIds_.clear();
            processorSlots_.reset();
            dispatchedSvcPcs_.clear();
            syncRuntime_.reset();
            return result;
        }

        // Unknown or invalid calls cannot be resumed safely. Blocking is
        // handled above only after an explicitly registered service requests it.
        ExitRecord unsupported = exit;
        unsupported.kind = ExitKind::UnsupportedSupervisorCall;
        if (!session_.failReadyThread(id, record.context, unsupported))
            return {GuestSvcDisposition::Invalid, exit.svcNumber};
        // The session is now terminally Faulted, so no guest thread can
        // resume. Retire every JIT/processor slot and SVC replay guard.
        for (auto& entry : adapters_) {
            if (entry.second) entry.second->clearExclusiveState();
        }
        adapters_.clear();
        processorIds_.clear();
        processorSlots_.reset();
        dispatchedSvcPcs_.clear();
        syncRuntime_.reset();
        return result;
    }

    peanuts::cpu::ExitRecord runSlice(uint64_t id, uint64_t tickBudget) {
        using peanuts::cpu::ExitKind;
        peanuts::cpu::ExitRecord rejected{};
        rejected.kind = ExitKind::InvalidRequest;

        // Invalid caller input must not start or mutate a guest thread.
        if (tickBudget == 0) return rejected;
        dispatchedSvcPcs_.erase(id);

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
            syncRuntime_.reset();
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
            if (session_.state() == Session::State::Faulted) syncRuntime_.reset();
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
        if (session_.state() == Session::State::Faulted ||
            session_.state() == Session::State::Stopped)
            syncRuntime_.reset();
        return exit;
    }

    bool blockThread(uint64_t id) { return session_.blockThread(id); }
    bool terminateThread(uint64_t id) {
        if (!session_.terminateThread(id)) return false;
        if (!syncRuntime_.terminateThread(id)) return false;
        dispatchedSvcPcs_.erase(id);
        const auto adapter = adapters_.find(id);
        if (adapter != adapters_.end()) {
            adapter->second->clearExclusiveState();
            adapters_.erase(adapter); // Destroy the per-thread JIT before process memory is released.
            const auto slot = processorIds_.find(id);
            if (slot != processorIds_.end()) {
                processorSlots_.release(slot->second);
                processorIds_.erase(slot);
            }
        }
        return true;
    }
    size_t liveThreadCount() const { return session_.liveThreadCount(); }
    size_t activeAdapterCount() const { return adapters_.size(); }
    size_t activeProcessorSlotCount() const { return processorSlots_.inUse(); }
    size_t pendingSvcDispatchGuardCount() const { return dispatchedSvcPcs_.size(); }
    bool resumeThread(uint64_t id) { return session_.resumeThread(id); }
    bool resumeThreadWithContext(
        uint64_t id, const peanuts::cpu::A64ThreadState& context) {
        return session_.resumeThreadWithContext(id, context);
    }
    bool requestStop() {
        if (!session_.requestStop()) return false;
        if (session_.state() == Session::State::Stopped)
            syncRuntime_.reset();
        return true;
    }
    GuestProcessSyncRuntime& syncRuntime() { return syncRuntime_; }
    const GuestProcessSyncRuntime& syncRuntime() const { return syncRuntime_; }
    bool guestThreadHandle(uint64_t id, GuestProcessSyncRuntime::Handle& out) const {
        return syncRuntime_.threadHandle(id, out);
    }
    void reset() {
        adapters_.clear(); // JITs reference the session-owned address space.
        dispatchedSvcPcs_.clear();
        syncRuntime_.reset();
        svcDispatcher_.clear();
        processorIds_.clear();
        processorSlots_.reset();
        session_.reset();
        exclusiveMonitor_.reset();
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
    GuestProcessSyncRuntime syncRuntime_;
    std::unique_ptr<Dynarmic::ExclusiveMonitor> exclusiveMonitor_;
    GuestProcessorSlotPool processorSlots_{kMaxGuestProcessors};
    std::unordered_map<uint64_t, size_t> processorIds_;
    std::unordered_map<uint64_t, uint64_t> dispatchedSvcPcs_;
    peanuts::cpu::GuestSvcDispatcher svcDispatcher_;
    std::unordered_map<uint64_t, std::unique_ptr<peanuts::cpu::DynarmicA64Adapter>> adapters_;
};
} // namespace peanuts::runtime
