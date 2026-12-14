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

// Verified from Atmosphere's svc_definition_macro.hpp and
// libmesosphere/source/svc/kern_svc_thread.cpp for the AArch64 ABI.
enum class HorizonSvcId : uint32_t {
    ExitProcess = 0x07,
    ExitThread = 0x0A,
};

// Snapshot of the AArch64 userspace SVC calling context. x0-x7 are the
// argument/result registers used by the AArch64 procedure-call boundary.
// PC/SP/PSTATE are carried for audit and future verified return semantics.
struct GuestSvcContext {
    uint64_t threadId = 0; // Host-side dispatch identity; not a guest ABI register.
    uint64_t pc = 0;
    uint64_t sp = 0;
    uint32_t pstate = 0;
    uint64_t x[8]{};
};

enum class GuestSvcDisposition : uint8_t {
    Handled,       // Handler completed synchronously; caller may resume guest.
    ThreadExit,    // Executor must terminate the current guest thread.
    ProcessExit,   // Executor must stop the complete guest process; does not return.
    Blocked,       // Handler needs a wait/wakeup path; scheduler must handle it.
    Unsupported,   // No verified handler exists for this SVC number.
    Invalid,       // Invalid registration or dispatch input.
};

struct GuestSvcResult {
    GuestSvcDisposition disposition = GuestSvcDisposition::Unsupported;
    uint32_t svcNumber = 0;
};

// Explicit registry. A handler cannot be installed without a non-empty
// evidence label. AArch64 SVC carries a 16-bit immediate; reject values outside
// that architectural range rather than silently accepting impossible IDs.
class GuestSvcDispatcher {
public:
    using Handler = std::function<GuestSvcDisposition(GuestSvcContext&)>;

    bool registerVerified(uint32_t svcNumber, std::string_view evidence,
                          Handler handler) {
        if (svcNumber > 0xFFFF || evidence.empty() || !handler ||
            handlers_.count(svcNumber) != 0)
            return false;
        handlers_.emplace(svcNumber, Entry{std::string(evidence), std::move(handler)});
        return true;
    }

    GuestSvcResult dispatch(uint32_t svcNumber, GuestSvcContext& context) const {
        if (svcNumber > 0xFFFF)
            return {GuestSvcDisposition::Invalid, svcNumber};
        const auto it = handlers_.find(svcNumber);
        if (it == handlers_.end())
            return {GuestSvcDisposition::Unsupported, svcNumber};
        // Execute handlers against a candidate snapshot. A buggy handler can
        // mutate several registers before throwing; none of those partial
        // changes may escape to the executor or become guest-visible.
        GuestSvcContext candidate = context;
        GuestSvcDisposition disposition = GuestSvcDisposition::Invalid;
        try {
            disposition = it->second.handler(candidate);
        } catch (...) {
            // Fail closed at the SVC boundary instead of unwinding through
            // the JNI/native runtime with partially modified guest state.
            return {GuestSvcDisposition::Invalid, svcNumber};
        }

        // Only recognized control-flow outcomes may publish handler changes.
        // Invalid/Unsupported deliberately leave the original context intact.
        if (disposition == GuestSvcDisposition::Handled ||
            disposition == GuestSvcDisposition::ThreadExit ||
            disposition == GuestSvcDisposition::ProcessExit ||
            disposition == GuestSvcDisposition::Blocked) {
            context = candidate;
        }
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

// These no-argument services are source-verified in the AArch64 SVC
// definitions. They are translated into explicit terminal lifecycle outcomes;
// this remains a bounded host model, not a full Horizon kernel.
inline bool registerCoreGuestSvcHandlers(GuestSvcDispatcher& dispatcher) {
    if (dispatcher.handlerCount() != 0) return false;
    if (!dispatcher.registerVerified(
            static_cast<uint32_t>(HorizonSvcId::ExitProcess),
            "Atmosphere svc_definition_macro.hpp: SVC 0x07 ExitProcess; "
            "libmesosphere/source/svc/kern_svc_process.cpp: ExitProcess64",
            [](GuestSvcContext&) { return GuestSvcDisposition::ProcessExit; })) {
        return false;
    }
    if (!dispatcher.registerVerified(
            static_cast<uint32_t>(HorizonSvcId::ExitThread),
            "Atmosphere svc_definition_macro.hpp: SVC 0x0A ExitThread; "
            "libmesosphere/source/svc/kern_svc_thread.cpp: ExitThread64",
            [](GuestSvcContext&) { return GuestSvcDisposition::ThreadExit; })) {
        dispatcher.clear();
        return false;
    }
    return true;
}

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
