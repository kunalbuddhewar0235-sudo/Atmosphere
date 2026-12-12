#include "guest_npdm_thread_affinity.h"

#include <limits>

namespace peanuts::runtime {
namespace {

constexpr size_t kNpdmHeaderSize = 0x80;
constexpr size_t kAciHeaderSize = 0x40;
constexpr size_t kAcidHeaderSize = 0x240;
constexpr size_t kMaxNpdmSize = 0x8000;
constexpr uint32_t kNpdmMagic = 0x4154454Du; // "META"
constexpr uint32_t kAciMagic = 0x30494341u;  // "ACI0"
constexpr uint32_t kAcidMagic = 0x44494341u; // "ACID"
constexpr uint32_t kKernelFlagsCapabilityTag = 0x7u;
constexpr uint32_t kVirtualCoreCount = 4;
constexpr int32_t kHighestUserPriority = 4;
constexpr int32_t kLowestThreadPriority = 63;

uint32_t readU32(const uint8_t* bytes) {
    return static_cast<uint32_t>(bytes[0]) |
           (static_cast<uint32_t>(bytes[1]) << 8u) |
           (static_cast<uint32_t>(bytes[2]) << 16u) |
           (static_cast<uint32_t>(bytes[3]) << 24u);
}

bool containsRange(size_t parentSize, uint32_t offset, uint32_t size,
                   size_t minimumOffset, size_t minimumSize) {
    const size_t start = static_cast<size_t>(offset);
    const size_t length = static_cast<size_t>(size);
    return start >= minimumOffset && length >= minimumSize &&
           start <= parentSize && length <= parentSize - start;
}

void fail(std::string* error, const char* message) {
    if (error) *error = message;
}

struct CorePriorityRange {
    int32_t minimumPriority = -1;
    int32_t maximumPriority = -1;
    uint32_t minimumCore = 0;
    uint32_t maximumCore = 0;
};

bool decodeKernelFlags(const uint8_t* section, size_t sectionSize,
                       size_t headerSize, size_t offsetField,
                       size_t sizeField, CorePriorityRange& result) {
    if (sectionSize < headerSize || offsetField + 4 > headerSize ||
        sizeField + 4 > headerSize)
        return false;

    const uint32_t offset = readU32(section + offsetField);
    const uint32_t size = readU32(section + sizeField);
    if (size == 0 || (size % sizeof(uint32_t)) != 0 ||
        !containsRange(sectionSize, offset, size, headerSize, sizeof(uint32_t)))
        return false;

    bool found = false;
    const size_t count = static_cast<size_t>(size) / sizeof(uint32_t);
    for (size_t i = 0; i < count; ++i) {
        const uint32_t capability =
            readU32(section + static_cast<size_t>(offset) + i * sizeof(uint32_t));
        // Atmosphere's KernelFlags/CapabilityCorePriority id is the three
        // low one-bits (0b111); bit 3 must remain clear.
        if ((capability & 0xFu) != kKernelFlagsCapabilityTag) continue;
        if (found) return false; // KCapabilities accepts this capability once.
        found = true;

        result.maximumPriority = static_cast<int32_t>((capability >> 4u) & 0x3Fu);
        result.minimumPriority = static_cast<int32_t>((capability >> 10u) & 0x3Fu);
        result.minimumCore = (capability >> 16u) & 0xFFu;
        result.maximumCore = (capability >> 24u) & 0xFFu;
    }

    if (!found || result.minimumCore > result.maximumCore ||
        result.maximumCore >= kVirtualCoreCount ||
        result.minimumPriority < kHighestUserPriority ||
        result.minimumPriority > result.maximumPriority ||
        result.maximumPriority > kLowestThreadPriority)
        return false;
    return true;
}

bool rangesContained(const CorePriorityRange& allowed,
                     const CorePriorityRange& restriction) {
    return allowed.minimumCore >= restriction.minimumCore &&
           allowed.maximumCore <= restriction.maximumCore &&
           allowed.minimumPriority >= restriction.minimumPriority &&
           allowed.maximumPriority <= restriction.maximumPriority;
}

uint32_t makeCoreMask(uint32_t minimumCore, uint32_t maximumCore) {
    uint32_t mask = 0;
    for (uint32_t core = minimumCore; core <= maximumCore; ++core)
        mask |= uint32_t{1} << core;
    return mask;
}

} // namespace

bool parseGuestNpdmThreadAffinity(const uint8_t* image, size_t imageSize,
                                  GuestNpdmThreadAffinity& result,
                                  std::string* error) {
    result = {};
    if (!image || imageSize < kNpdmHeaderSize || imageSize > kMaxNpdmSize) {
        fail(error, "invalid NPDM image size");
        return false;
    }
    if (readU32(image) != kNpdmMagic) {
        fail(error, "expected Switch META/NPDM magic");
        return false;
    }

    const uint32_t aciOffset = readU32(image + 0x70);
    const uint32_t aciSize = readU32(image + 0x74);
    const uint32_t acidOffset = readU32(image + 0x78);
    const uint32_t acidSize = readU32(image + 0x7C);
    if (!containsRange(imageSize, aciOffset, aciSize, kNpdmHeaderSize,
                       kAciHeaderSize) ||
        !containsRange(imageSize, acidOffset, acidSize, kNpdmHeaderSize,
                       kAcidHeaderSize)) {
        fail(error, "NPDM ACI0/ACID section is out of bounds");
        return false;
    }

    const size_t aciStart = static_cast<size_t>(aciOffset);
    const size_t acidStart = static_cast<size_t>(acidOffset);
    const size_t aciEnd = aciStart + static_cast<size_t>(aciSize);
    const size_t acidEnd = acidStart + static_cast<size_t>(acidSize);
    if (aciStart < acidEnd && acidStart < aciEnd) {
        fail(error, "NPDM ACI0 and ACID sections overlap");
        return false;
    }

    const uint8_t* aci = image + aciStart;
    const uint8_t* acid = image + acidStart;
    if (readU32(aci) != kAciMagic || readU32(acid + 0x200) != kAcidMagic) {
        fail(error, "invalid NPDM ACI0 or ACID magic");
        return false;
    }

    CorePriorityRange processRange{};
    CorePriorityRange acidRestriction{};
    if (!decodeKernelFlags(aci, aciSize, kAciHeaderSize, 0x30, 0x34,
                           processRange) ||
        !decodeKernelFlags(acid, acidSize, kAcidHeaderSize, 0x230, 0x234,
                           acidRestriction)) {
        fail(error, "missing, duplicated, or invalid KernelFlags capability");
        return false;
    }
    if (!rangesContained(processRange, acidRestriction)) {
        fail(error, "ACI0 KernelFlags exceed ACID KernelFlags restrictions");
        return false;
    }

    const uint32_t defaultCore = image[0x0F];
    const uint32_t mainPriority = image[0x0E];
    const uint32_t coreMask =
        makeCoreMask(processRange.minimumCore, processRange.maximumCore);
    if (defaultCore >= kVirtualCoreCount ||
        (coreMask & (uint32_t{1} << defaultCore)) == 0) {
        fail(error, "NPDM default_cpu_id is outside the process core mask");
        return false;
    }
    if (mainPriority < static_cast<uint32_t>(processRange.minimumPriority) ||
        mainPriority > static_cast<uint32_t>(processRange.maximumPriority)) {
        fail(error, "NPDM main_thread_priority is outside the process priority range");
        return false;
    }

    result.coreMask = coreMask;
    result.idealCoreId = static_cast<int32_t>(defaultCore);
    result.minimumThreadPriority = processRange.minimumPriority;
    result.maximumThreadPriority = processRange.maximumPriority;
    result.mainThreadPriority = static_cast<int32_t>(mainPriority);
    if (error) error->clear();
    return true;
}

} // namespace peanuts::runtime
