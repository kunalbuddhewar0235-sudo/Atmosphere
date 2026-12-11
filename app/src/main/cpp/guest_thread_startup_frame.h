#pragma once

#include "guest_cpu_adapter_contract.h"

#include <cstddef>
#include <cstdint>
#include <type_traits>

namespace peanuts::runtime {

// Source-backed ARM64 layout from Atmosphere's KExceptionContext. This is a
// host-side layout contract only; it does not allocate a Horizon kernel stack
// or execute the EL1 UserModeThreadStarter trampoline.
inline constexpr std::size_t kGuestA64ExceptionContextSize = 0x120;
inline constexpr std::size_t kGuestA64StackParametersSize = 0x140;
inline constexpr std::size_t kGuestA64StackParametersDisableCountOffset = 0x28;
inline constexpr std::size_t kGuestA64StackParametersThreadContextOffset = 0x40;

struct alignas(16) GuestA64ExceptionContext {
    std::uint64_t x[31];
    std::uint64_t sp;
    std::uint64_t pc;
    std::uint32_t psr;
    std::uint32_t write;
    std::uint64_t tpidr;
    std::uint64_t reserved;
};

static_assert(std::is_standard_layout_v<GuestA64ExceptionContext>);
static_assert(std::is_trivially_copyable_v<GuestA64ExceptionContext>);
static_assert(alignof(GuestA64ExceptionContext) == 16);
static_assert(sizeof(GuestA64ExceptionContext) == kGuestA64ExceptionContextSize);
static_assert(offsetof(GuestA64ExceptionContext, x) == 0x000);
static_assert(offsetof(GuestA64ExceptionContext, sp) == 0x0F8);
static_assert(offsetof(GuestA64ExceptionContext, pc) == 0x100);
static_assert(offsetof(GuestA64ExceptionContext, psr) == 0x108);
static_assert(offsetof(GuestA64ExceptionContext, write) == 0x10C);
static_assert(offsetof(GuestA64ExceptionContext, tpidr) == 0x110);
static_assert(offsetof(GuestA64ExceptionContext, reserved) == 0x118);
static_assert(kGuestA64StackParametersSize == 0x140);
static_assert(kGuestA64StackParametersDisableCountOffset == 0x28);
static_assert(kGuestA64StackParametersThreadContextOffset == 0x40);

// Build only the exception-context portion. TPIDRRO_EL0 and SIMD state are
// deliberately excluded: Atmosphere manages those through separate thread
// local-region and FPU-context mechanisms.
inline GuestA64ExceptionContext makeGuestA64ExceptionContext(
    const peanuts::cpu::A64ThreadState& state) noexcept {
    GuestA64ExceptionContext frame{};
    for (std::size_t i = 0; i < 31; ++i)
        frame.x[i] = state.x[i];
    frame.sp = state.sp;
    frame.pc = state.pc;
    frame.psr = state.pstate;
    frame.write = 0;
    frame.tpidr = state.tpidrEl0;
    frame.reserved = 0;
    return frame;
}

} // namespace peanuts::runtime
