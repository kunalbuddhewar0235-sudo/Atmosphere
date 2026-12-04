#include "dynarmic/interface/A64/a64.h"
#include "dynarmic/interface/A64/config.h"

#include <type_traits>

#if !defined(__aarch64__)
#error "The Dynarmic A64 Android proof of concept must be built for arm64-v8a."
#endif

static_assert(sizeof(void*) == 8, "The guest CPU backend requires a 64-bit host.");
static_assert(std::is_constructible_v<Dynarmic::A64::Jit, Dynarmic::A64::UserConfig>,
              "The pinned Dynarmic A64 JIT constructor API changed.");

extern "C" const char* peanuts_dynarmic_a64_build_probe() {
    return "Dynarmic A64 API compiled for arm64-v8a";
}
