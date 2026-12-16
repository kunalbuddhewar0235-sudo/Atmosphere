#include "static_elf64_aarch64_loader.h"

#include <algorithm>
#include <array>
#include <cstring>
#include <limits>
#include <new>
#include <vector>

namespace peanuts::runtime {
namespace {
constexpr uint16_t kEtExec = 2;
constexpr uint16_t kEmAarch64 = 183;
constexpr uint32_t kPtLoad = 1;
constexpr uint32_t kPtDynamic = 2;
constexpr uint32_t kPtInterp = 3;
constexpr uint32_t kPtTls = 7;
constexpr uint32_t kPtGnuStack = 0x6474e551u;
constexpr uint32_t kPfExecute = 1;
constexpr uint32_t kPfWrite = 2;
constexpr uint32_t kPfRead = 4;
constexpr uint64_t kPageSize = 4096;
constexpr uint64_t kMinImageAddress = 0x10000;
constexpr uint64_t kMaxImageAddress = 0x60000000;
constexpr uint64_t kStackBase = 0x70000000;
constexpr size_t kStackSize = 1024 * 1024;
constexpr size_t kMaxImageSize = 32 * 1024 * 1024;
constexpr size_t kMaxMappedImageSize = 64 * 1024 * 1024;
constexpr uint16_t kElfHeaderSize = 64;
constexpr uint16_t kProgramHeaderSize = 56;
constexpr uint16_t kMaxProgramHeaders = 128;

uint16_t u16(const uint8_t* p) {
    return static_cast<uint16_t>(p[0]) |
           static_cast<uint16_t>(static_cast<uint16_t>(p[1]) << 8u);
}
uint32_t u32(const uint8_t* p) {
    return static_cast<uint32_t>(p[0]) |
           (static_cast<uint32_t>(p[1]) << 8u) |
           (static_cast<uint32_t>(p[2]) << 16u) |
           (static_cast<uint32_t>(p[3]) << 24u);
}
uint64_t u64(const uint8_t* p) {
    return static_cast<uint64_t>(u32(p)) |
           (static_cast<uint64_t>(u32(p + 4)) << 32u);
}
bool addOverflow(uint64_t a, uint64_t b, uint64_t& out) {
    if (b > std::numeric_limits<uint64_t>::max() - a) return true;
    out = a + b;
    return false;
}
bool alignUp(uint64_t value, uint64_t alignment, uint64_t& out) {
    if (alignment == 0 || (alignment & (alignment - 1)) != 0) return false;
    const uint64_t mask = alignment - 1;
    if (value > std::numeric_limits<uint64_t>::max() - mask) return false;
    out = (value + mask) & ~mask;
    return true;
}
void fail(std::string* error, const char* message) noexcept {
    if (!error) return;
    try { *error = message; } catch (...) { /* failure reporting must not escape */ }
}
struct Segment {
    uint64_t pageBase = 0;
    uint64_t pageEnd = 0;
    uint64_t virtualAddress = 0;
    uint64_t memorySize = 0;
    uint64_t fileOffset = 0;
    uint64_t fileSize = 0;
    uint32_t flags = 0;
};

class MappingRollback {
public:
    MappingRollback(peanuts::cpu::MappedGuestAddressSpace& memory, size_t capacity)
        : memory_(memory) {
        // Reserve the full journal before the first mapping. Recording a
        // successful map is then a non-allocating push_back.
        mappedBases_.reserve(capacity);
    }
    MappingRollback(const MappingRollback&) = delete;
    MappingRollback& operator=(const MappingRollback&) = delete;
    ~MappingRollback() noexcept {
        if (!active_) return;
        for (auto it = mappedBases_.rbegin(); it != mappedBases_.rend(); ++it) {
            try {
                memory_.unmap(*it);
            } catch (...) {
                // Continue best-effort rollback for every earlier mapping.
            }
        }
    }
    void record(uint64_t base) noexcept { mappedBases_.push_back(base); }
    void commit() noexcept { active_ = false; }

private:
    peanuts::cpu::MappedGuestAddressSpace& memory_;
    std::vector<uint64_t> mappedBases_;
    bool active_ = true;
};
} // namespace

bool loadStaticElf64Aarch64(const uint8_t* image, size_t imageSize,
                            peanuts::cpu::MappedGuestAddressSpace& memory,
                            StaticElfLoadResult& result, std::string* error) {
    result = {};
    try {
    if (!image || imageSize < kElfHeaderSize || imageSize > kMaxImageSize) {
        fail(error, "invalid ELF image size");
        return false;
    }
    if (image[0] != 0x7f || image[1] != 'E' || image[2] != 'L' || image[3] != 'F' ||
        image[4] != 2 || image[5] != 1 || image[6] != 1) {
        fail(error, "expected ELF64 little-endian version 1");
        return false;
    }
    if (u16(image + 16) != kEtExec || u16(image + 18) != kEmAarch64 ||
        u32(image + 20) != 1 || u16(image + 52) != kElfHeaderSize ||
        u16(image + 54) != kProgramHeaderSize) {
        fail(error, "unsupported ELF type, machine, or header layout");
        return false;
    }

    const uint64_t entry = u64(image + 24);
    const uint64_t phoff = u64(image + 32);
    const uint16_t phnum = u16(image + 56);
    if (phnum == 0 || phnum > kMaxProgramHeaders) {
        fail(error, "invalid program-header count");
        return false;
    }
    uint64_t phBytes = static_cast<uint64_t>(phnum) * kProgramHeaderSize;
    uint64_t phEnd = 0;
    if (addOverflow(phoff, phBytes, phEnd) || phoff < kElfHeaderSize ||
        phEnd > imageSize) {
        fail(error, "program-header table is out of bounds");
        return false;
    }

    std::vector<Segment> segments;
    uint64_t totalMapped = 0;
    bool entryExecutable = false;
    for (uint16_t i = 0; i < phnum; ++i) {
        const uint8_t* ph = image + static_cast<size_t>(phoff + i * kProgramHeaderSize);
        const uint32_t type = u32(ph);
        const uint32_t flags = u32(ph + 4);
        const uint64_t offset = u64(ph + 8);
        const uint64_t vaddr = u64(ph + 16);
        const uint64_t filesz = u64(ph + 32);
        const uint64_t memsz = u64(ph + 40);
        const uint64_t alignment = u64(ph + 48);

        if (type == kPtInterp || type == kPtDynamic || type == kPtTls) {
            fail(error, "dynamic, interpreter, and TLS segments are unsupported");
            return false;
        }
        if (type == kPtGnuStack && (flags & kPfExecute) != 0) {
            fail(error, "executable stack is forbidden");
            return false;
        }
        if (type != kPtLoad) continue;
        if (segments.size() >= 16 || memsz == 0 || filesz > memsz ||
            (flags & ~(kPfRead | kPfWrite | kPfExecute)) != 0 ||
            (flags & (kPfRead | kPfWrite | kPfExecute)) == 0 ||
            ((flags & kPfWrite) != 0 && (flags & kPfExecute) != 0)) {
            fail(error, "invalid or unsafe PT_LOAD flags/sizes");
            return false;
        }
        uint64_t fileEnd = 0;
        uint64_t memoryEnd = 0;
        if (addOverflow(offset, filesz, fileEnd) || fileEnd > imageSize ||
            addOverflow(vaddr, memsz, memoryEnd) ||
            vaddr < kMinImageAddress || memoryEnd > kMaxImageAddress ||
            (alignment > 1 && ((alignment & (alignment - 1)) != 0 ||
                               (vaddr % alignment) != (offset % alignment))) ||
            (vaddr % kPageSize) != (offset % kPageSize)) {
            fail(error, "PT_LOAD range, alignment, or file bounds invalid");
            return false;
        }
        const uint64_t pageBase = vaddr & ~(kPageSize - 1);
        uint64_t pageEnd = 0;
        if (!alignUp(memoryEnd, kPageSize, pageEnd) || pageEnd <= pageBase) {
            fail(error, "PT_LOAD page range overflow");
            return false;
        }
        const uint64_t span = pageEnd - pageBase;
        if (span > kMaxMappedImageSize - totalMapped) {
            fail(error, "ELF image exceeds mapped-memory budget");
            return false;
        }
        totalMapped += span;
        for (const auto& prior : segments) {
            if (pageBase < prior.pageEnd && prior.pageBase < pageEnd) {
                fail(error, "overlapping PT_LOAD page mappings are unsupported");
                return false;
            }
        }
        if ((flags & kPfExecute) != 0 && entry >= vaddr && entry < memoryEnd)
            entryExecutable = true;
        segments.push_back({pageBase, pageEnd, vaddr, memsz, offset, filesz, flags});
    }
    if (segments.empty() || !entryExecutable || (entry & 3u) != 0) {
        fail(error, "missing loadable segment or executable aligned entry point");
        return false;
    }
    for (const auto& segment : segments) {
        if (segment.pageBase < kStackBase + kStackSize &&
            kStackBase < segment.pageEnd) {
            fail(error, "ELF image overlaps reserved guest stack");
            return false;
        }
    }
    if (memory.mappedBytes() != 0 || memory.mappingCount() != 0 ||
        totalMapped + kStackSize > memory.budgetBytes()) {
        fail(error, "guest address space is not empty or budget is insufficient");
        return false;
    }

    // The guard's journal is reserved before any guest address-space change.
    MappingRollback rollback(memory, segments.size() + 1u);
    for (const auto& segment : segments) {
        const size_t span = static_cast<size_t>(segment.pageEnd - segment.pageBase);
        std::vector<uint8_t> bytes(span, 0);
        const size_t destinationOffset = static_cast<size_t>(segment.virtualAddress - segment.pageBase);
        if (segment.fileSize != 0) {
            std::memcpy(bytes.data() + destinationOffset,
                        image + static_cast<size_t>(segment.fileOffset),
                        static_cast<size_t>(segment.fileSize));
        }
        auto permissions = peanuts::cpu::GuestMemoryPermission::None;
        if ((segment.flags & kPfRead) != 0)
            permissions = permissions | peanuts::cpu::GuestMemoryPermission::Read;
        if ((segment.flags & kPfWrite) != 0)
            permissions = permissions | peanuts::cpu::GuestMemoryPermission::Write;
        if ((segment.flags & kPfExecute) != 0)
            permissions = permissions | peanuts::cpu::GuestMemoryPermission::Execute;
        if (!memory.map(segment.pageBase, span, permissions, bytes.data())) {
            fail(error, "failed to map PT_LOAD segment");
            return false;
        }
        rollback.record(segment.pageBase);
    }
    if (!memory.map(kStackBase, kStackSize,
            peanuts::cpu::GuestMemoryPermission::Read |
            peanuts::cpu::GuestMemoryPermission::Write)) {
        fail(error, "failed to map guest stack");
        return false;
    }

    rollback.record(kStackBase);
    rollback.commit();

    result.entryPoint = entry;
    result.stackPointer = (kStackBase + kStackSize) & ~uint64_t{15};
    result.segmentCount = segments.size();
    result.mappedImageBytes = static_cast<size_t>(totalMapped);
    if (error) {
        try { error->clear(); } catch (...) { /* success does not depend on diagnostics */ }
    }
    return true;
    } catch (const std::bad_alloc&) {
        result = {};
        fail(error, "allocation failed while loading ELF image");
        return false;
    } catch (...) {
        result = {};
        fail(error, "unexpected failure while loading ELF image");
        return false;
    }
}

} // namespace peanuts::runtime
