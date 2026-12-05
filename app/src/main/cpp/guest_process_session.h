#pragma once

#include "guest_address_space.h"
#include "guest_cpu_adapter_contract.h"

#include <cstdint>
#include <memory>
#include <unordered_map>

namespace peanuts::runtime {

// Single-owner lifecycle model. This class deliberately does not schedule
// threads or execute guest code; it owns process memory and saved A64 contexts
// until a verified scheduler/CPU integration is added.
class GuestProcessSession {
public:
    enum class State : uint8_t { Empty, Created, Loading, Ready, Running, Stopping, Stopped, Faulted };
    enum class ThreadState : uint8_t { Ready, Running, Blocked, Exited, Faulted };

    struct ThreadRecord {
        uint64_t id = 0;
        peanuts::cpu::A64ThreadState context{};
        ThreadState state = ThreadState::Ready;
        peanuts::cpu::ExitRecord lastExit{};
    };

    bool create(std::unique_ptr<peanuts::cpu::GuestAddressSpace> addressSpace) {
        if (state_ != State::Empty || !addressSpace) return false;
        addressSpace_ = std::move(addressSpace);
        state_ = State::Created;
        return true;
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

    bool addThread(uint64_t id, const peanuts::cpu::A64ThreadState& context) {
        if (state_ != State::Ready || id == 0 || threads_.count(id) != 0)
            return false;
        ThreadRecord record{};
        record.id = id;
        record.context = context;
        threads_.emplace(id, record);
        return true;
    }

    bool startThread(uint64_t id) {
        auto it = threads_.find(id);
        if (state_ != State::Ready || it == threads_.end() ||
            it->second.state != ThreadState::Ready) return false;
        it->second.state = ThreadState::Running;
        state_ = State::Running;
        return true;
    }

    bool saveThreadExit(uint64_t id, const peanuts::cpu::A64ThreadState& context,
                        const peanuts::cpu::ExitRecord& exit) {
        auto it = threads_.find(id);
        if (state_ != State::Running || it == threads_.end() ||
            it->second.state != ThreadState::Running ||
            exit.kind == peanuts::cpu::ExitKind::None) return false;
        it->second.context = context;
        it->second.lastExit = exit;
        if (exit.kind == peanuts::cpu::ExitKind::MemoryFault ||
            exit.kind == peanuts::cpu::ExitKind::GuestException ||
            exit.kind == peanuts::cpu::ExitKind::UnsupportedInstructionPath ||
            exit.kind == peanuts::cpu::ExitKind::UnsupportedExclusiveAccess) {
            it->second.state = ThreadState::Faulted;
            state_ = State::Faulted;
        } else if (exit.kind == peanuts::cpu::ExitKind::ExplicitStop) {
            it->second.state = ThreadState::Exited;
            updateQuiescentState();
        } else {
            it->second.state = ThreadState::Ready;
            state_ = State::Ready;
        }
        return true;
    }

    bool requestStop() {
        if (state_ != State::Ready && state_ != State::Running &&
            state_ != State::Faulted) return false;
        if (state_ == State::Running) {
            state_ = State::Stopping;
            return true;
        }
        state_ = State::Stopped;
        return true;
    }

    bool confirmStopped() {
        if (state_ != State::Stopping) return false;
        for (const auto& entry : threads_) {
            if (entry.second.state == ThreadState::Running ||
                entry.second.state == ThreadState::Blocked) return false;
        }
        state_ = State::Stopped;
        return true;
    }

    bool thread(uint64_t id, ThreadRecord& output) const {
        const auto it = threads_.find(id);
        if (it == threads_.end()) return false;
        output = it->second;
        return true;
    }

    State state() const { return state_; }
    size_t threadCount() const { return threads_.size(); }
    bool hasAddressSpace() const { return static_cast<bool>(addressSpace_); }

    void reset() {
        threads_.clear();
        addressSpace_.reset();
        state_ = State::Empty;
    }

private:
    void updateQuiescentState() {
        for (const auto& entry : threads_) {
            if (entry.second.state == ThreadState::Running ||
                entry.second.state == ThreadState::Blocked) return;
        }
        state_ = State::Ready;
    }

    State state_ = State::Empty;
    std::unique_ptr<peanuts::cpu::GuestAddressSpace> addressSpace_;
    std::unordered_map<uint64_t, ThreadRecord> threads_;
};

} // namespace peanuts::runtime
