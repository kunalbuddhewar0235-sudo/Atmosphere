#pragma once

#include "guest_cpu_adapter_contract.h"

#include <cstddef>
#include <cstdint>
#include <string>
#include <utility>
#include <functional>
#include <string_view>
#include <unordered_map>

namespace peanuts::cpu {

// Snapshot of the AArch64 userspace SVC calling context. x0-x7 are the
// argument/result registers used by the AArch64 procedure-call boundary.
// PC/SP/PSTATE are carried for audit and future verified return semantics.
struct GuestSvcContext {
    uint64_t pc = 0;
    uint64_t sp = 0;
    uint32_t pstate = 0;
    uint64_t x[8]{};
};

enum class GuestSvcDisposition : uint8_t {
    Handled,       // Handler completed synchronously; caller may resume guest.
    ThreadExit,    // Guest thread requested termination; scheduler must handle it.
    Blocked,       // Handler needs a wait/wakeup path; scheduler must handle it.
    Unsupported,   // No verified handler exists for this SVC number.
    Invalid,       // Invalid registration or dispatch input.
};

struct GuestSvcResult {
    GuestSvcDisposition disposition = GuestSvcDisposition::Unsupported;
    uint32_t svcNumber = 0;
};

// Explicit registry. A handler cannot be installed without a non-empty
// evidence label, so guessed SVC numbers are not silently treated as valid.
// This class does not invent Horizon SVC IDs or implement kernel semantics.
class GuestSvcDispatcher {
public:
    using Handler = std::function<GuestSvcDisposition(GuestSvcContext&)>;

    bool registerVerified(uint32_t svcNumber, std::string_view evidence,
                          Handler handler) {
        if (evidence.empty() || !handler || handlers_.count(svcNumber) != 0)
            return false;
        handlers_.emplace(svcNumber, Entry{std::string(evidence), std::move(handler)});
        return true;
    }

    GuestSvcResult dispatch(uint32_t svcNumber, GuestSvcContext& context) const {
        const auto it = handlers_.find(svcNumber);
        if (it == handlers_.end())
            return {GuestSvcDisposition::Unsupported, svcNumber};
        const auto disposition = it->second.handler(context);
        return {disposition, svcNumber};
    }

    bool hasVerifiedHandler(uint32_t svcNumber) const {
        return handlers_.find(svcNumber) != handlers_.end();
    }

    size_t handlerCount() const { return handlers_.size(); }
    void clear() { handlers_.clear(); }

private:
    struct Entry {
        std::string evidence;
        Handler handler;
    };
    std::unordered_map<uint32_t, Entry> handlers_;
};

// Converts the existing CPU adapter exit into a dispatchable context.
// The caller must save architectural state after runSlice() returns an SVC;
// no handler runs inside Dynarmic's JIT callback.
inline bool makeGuestSvcContext(const ExitRecord& exit,
                                const A64ThreadState& state,
                                GuestSvcContext& context) {
    if (exit.kind != ExitKind::SupervisorCall ||
        exit.guestPc != state.pc) {
        return false;
    }
    context.pc = state.pc;
    context.sp = state.sp;
    context.pstate = state.pstate;
    for (unsigned i = 0; i < 8; ++i) context.x[i] = state.x[i];
    return true;
}

} // namespace peanuts::cpu
