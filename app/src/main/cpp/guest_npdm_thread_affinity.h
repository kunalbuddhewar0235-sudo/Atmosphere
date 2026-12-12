#pragma once

#include <cstddef>
#include <cstdint>
#include <string>

namespace peanuts::runtime {

// Structural process profile extracted from a Switch META/NPDM container.
// This parser does not authenticate the ACID signature; callers must verify
// the metadata through the trusted launch path before applying this profile.
struct GuestNpdmThreadAffinity {
    uint32_t coreMask = 0;
    int32_t idealCoreId = -1;
    int32_t minimumThreadPriority = -1;
    int32_t maximumThreadPriority = -1;
    int32_t mainThreadPriority = -1;
};

// Extracts the process core range and priority range from the ACI0 KernelFlags
// capability, checks that it is permitted by the ACID KernelFlags capability,
// and validates NPDM's default_cpu_id/main_thread_priority against those ranges.
// The accepted container is bounded to Atmosphere's 0x8000-byte metadata buffer.
bool parseGuestNpdmThreadAffinity(const uint8_t* image, size_t imageSize,
                                  GuestNpdmThreadAffinity& result,
                                  std::string* error = nullptr);

} // namespace peanuts::runtime
