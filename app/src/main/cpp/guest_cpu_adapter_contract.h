#pragma once

#include <cstdint>
#include <limits>

namespace peanuts::cpu {

enum class ExitKind : uint8_t {
    None,
    SliceBudgetExhausted,
    SupervisorCall,
    UnsupportedSupervisorCall,
    GuestException,
    MemoryFault,
    UnsupportedInstructionPath,
    UnsupportedExclusiveAccess,
    ExplicitStop,
    // Host/backend outcomes: InvalidRequest is non-mutating; UnexpectedHalt is fatal.
    InvalidRequest,
    UnexpectedHalt,
};

struct ExitRecord {
    ExitKind kind = ExitKind::None;
    uint64_t guestPc = 0;
    uint32_t svcNumber = 0;
    uint32_t exceptionCode = 0;
    uint64_t faultAddress = 0;
};

// Per-call accounting. The caller supplies the guest scheduler's budget;
// Android refresh rate and wall-clock time are deliberately not inputs.
class SliceBudget {
public:
    bool begin(uint64_t budget) {
        if (active_ || budget == 0) return false;
        budget_ = budget;
        consumed_ = 0;
        active_ = true;
        return true;
    }

    bool add(uint64_t ticks) {
        if (!active_) return false;
        if (ticks > budget_ - consumed_) {
            consumed_ = budget_;
            return false;
        }
        consumed_ += ticks;
        return true;
    }

    uint64_t remaining() const {
        return active_ ? budget_ - consumed_ : 0;
    }

    uint64_t consumed() const { return consumed_; }

    void end() {
        active_ = false;
        budget_ = 0;
    }

    bool active() const { return active_; }

private:
    uint64_t budget_ = 0;
    uint64_t consumed_ = 0;
    bool active_ = false;
};

struct A64ThreadState {
    uint64_t pc = 0;
    uint64_t sp = 0;
    // Dynarmic A64 currently exposes only the architectural NZCV PSTATE subset.
    uint32_t pstate = 0;
    uint32_t fpcr = 0;
    uint32_t fpsr = 0;
    uint64_t tpidrEl0 = 0;
    uint64_t tpidrroEl0 = 0;
    uint64_t x[31]{};
    uint64_t q[32][2]{};
};

} // namespace peanuts::cpu
