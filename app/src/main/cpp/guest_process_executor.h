#pragma once
#include "dynarmic_a64_adapter.h"
#include "guest_process_session.h"
#include <cstdint>
#include <memory>
#include <unordered_map>

namespace peanuts::runtime {
// Synchronous single-host-thread executor, not a Horizon scheduler.
class GuestProcessExecutor {
public:
    using Session = GuestProcessSession;
    using ThreadRecord = Session::ThreadRecord;
    bool create(std::unique_ptr<peanuts::cpu::GuestAddressSpace> memory) {
        return session_.create(std::move(memory));
    }
    bool beginLoading() { return session_.beginLoading(); }
    bool finishLoading() { return session_.finishLoading(); }

    bool addThread(uint64_t id, const peanuts::cpu::A64ThreadState& state) {
        if (session_.state() != Session::State::Ready || !session_.addressSpace() ||
            adapters_.count(id)) return false;
        auto cpu = std::make_unique<peanuts::cpu::DynarmicA64Adapter>(*session_.addressSpace());
        if (!cpu->valid() || !session_.addThread(id, state)) return false;
        adapters_.emplace(id, std::move(cpu));
        return true;
    }

    peanuts::cpu::ExitRecord runSlice(uint64_t id, uint64_t tickBudget) {
        peanuts::cpu::ExitRecord failure{};
        failure.kind = peanuts::cpu::ExitKind::ExplicitStop;
        ThreadRecord thread{};
        auto it = adapters_.find(id);
        if (it == adapters_.end() || !session_.thread(id, thread) ||
            thread.state != Session::ThreadState::Ready ||
            !session_.startThread(id)) return failure;

        if (!it->second->restoreThread(thread.context)) {
            failure.kind = peanuts::cpu::ExitKind::GuestException;
            failure.guestPc = thread.context.pc;
            session_.saveThreadExit(id, thread.context, failure);
            return failure;
        }
        auto exit = it->second->runSlice(tickBudget);
        peanuts::cpu::A64ThreadState saved{};
        if (!it->second->saveThread(saved)) {
            exit.kind = peanuts::cpu::ExitKind::GuestException;
            exit.guestPc = thread.context.pc;
            session_.saveThreadExit(id, thread.context, exit);
            return exit;
        }
        if (!session_.saveThreadExit(id, saved, exit))
            exit.kind = peanuts::cpu::ExitKind::GuestException;
        return exit;
    }

    bool blockThread(uint64_t id) { return session_.blockThread(id); }
    bool resumeThread(uint64_t id) { return session_.resumeThread(id); }
    bool requestStop() { return session_.requestStop(); }
    void reset() {
        adapters_.clear(); // JITs reference the session-owned address space.
        session_.reset();
    }
    Session::State state() const { return session_.state(); }
    bool thread(uint64_t id, ThreadRecord& out) const { return session_.thread(id, out); }
private:
    Session session_;
    std::unordered_map<uint64_t, std::unique_ptr<peanuts::cpu::DynarmicA64Adapter>> adapters_;
};
} // namespace peanuts::runtime
