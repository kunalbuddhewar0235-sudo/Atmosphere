#include "static_elf64_aarch64_loader.h"

#include "peanuts_rust_core_ffi.h"

#include <array>
#include <cstring>
#include <limits>
#include <new>
#include <vector>

namespace peanuts::runtime {
namespace {
constexpr size_t kMaxLoadSegments = 16;
constexpr uint32_t kPfExecute = 1;
constexpr uint32_t kPfWrite = 2;
constexpr uint32_t kPfRead = 4;
constexpr uint32_t kValidFlags = kPfRead | kPfWrite | kPfExecute;

void fail(std::string* error, const char* message) noexcept {
    if (!error) return;
    try { *error = message; } catch (...) { /* diagnostics must not escape */ }
}

class MappingRollback {
public:
    MappingRollback(peanuts::cpu::MappedGuestAddressSpace& memory, size_t capacity)
        : memory_(memory) {
        // Reserve the complete rollback journal before the first guest mapping.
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
                // Continue best-effort rollback for each earlier mapping.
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

bool checkedRange(uint64_t offset, uint64_t size, size_t limit) noexcept {
    if (offset > static_cast<uint64_t>(limit)) return false;
    return size <= static_cast<uint64_t>(limit) - offset;
}
} // namespace

bool loadStaticElf64Aarch64(const uint8_t* image, size_t imageSize,
                            peanuts::cpu::MappedGuestAddressSpace& memory,
                            StaticElfLoadResult& result, std::string* error) {
    result = {};
    try {
        if (memory.mappedBytes() != 0 || memory.mappingCount() != 0) {
            fail(error, "guest address space is not empty");
            return false;
        }

        std::array<PeanutsStaticElfLoadSegment, kMaxLoadSegments> segments{};
        PeanutsStaticElfLoadPlan plan{};
        const auto status = peanuts_elf64_aarch64_plan(
            image, imageSize, static_cast<uint64_t>(memory.budgetBytes()),
            &plan, segments.data(), segments.size());
        if (status != PEANUTS_STATIC_ELF_PLAN_OK) {
            switch (status) {
                case PEANUTS_STATIC_ELF_PLAN_INVALID_ARGUMENT:
                    fail(error, "Rust ELF planner received an invalid pointer contract");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE:
                    fail(error, "Rust ELF planner rejected the image");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INVALID_IMAGE_SIZE:
                    fail(error, "ELF image size is outside the supported 64-byte to 32-MiB range");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INVALID_IDENTIFICATION:
                    fail(error, "Input is not a little-endian ELF64 image");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_UNSUPPORTED_HEADER:
                    fail(error, "ELF header is unsupported: expected static AArch64 ET_EXEC; ET_DYN/PIE and dynamically linked images are not accepted");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INVALID_PROGRAM_HEADER_COUNT:
                    fail(error, "ELF program-header count is zero or exceeds the supported limit");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_PROGRAM_HEADER_TABLE_OUT_OF_BOUNDS:
                    fail(error, "ELF program-header table is outside the selected file");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_UNSUPPORTED_SEGMENT_TYPE:
                    fail(error, "ELF uses unsupported PT_INTERP, PT_DYNAMIC, PT_TLS or executable-stack metadata");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INVALID_SEGMENT_FLAGS_OR_SIZE:
                    fail(error, "ELF PT_LOAD segment has invalid size, flags, or writable-executable permissions");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_SEGMENT_RANGE_OR_ALIGNMENT_INVALID:
                    fail(error, "ELF PT_LOAD segment exceeds the image range or violates alignment");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_PAGE_RANGE_OVERFLOW:
                    fail(error, "ELF PT_LOAD page range overflows");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_IMAGE_MEMORY_BUDGET_EXCEEDED:
                    fail(error, "ELF mapped image exceeds the loader's 64-MiB image cap");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_OVERLAPPING_SEGMENTS:
                    fail(error, "ELF PT_LOAD segments overlap after page alignment");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INVALID_ENTRY_POINT:
                    fail(error, "ELF entry point is not aligned inside an executable PT_LOAD segment");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_STACK_OVERLAP:
                    fail(error, "ELF image overlaps the reserved guest stack range");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_PROCESS_MEMORY_BUDGET_EXCEEDED:
                    fail(error, "ELF image plus guest stack exceeds the process memory budget");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_INTERNAL_MEMORY_ERROR:
                    fail(error, "ELF planner encountered an internal guest-memory error");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_SEGMENT_CAPACITY_TOO_SMALL:
                    fail(error, "Rust ELF planner output capacity is too small");
                    break;
                case PEANUTS_STATIC_ELF_PLAN_CAPACITY_EXCEEDED:
                    fail(error, "Rust ELF planner capacity contract is invalid");
                    break;
                default:
                    fail(error, "Rust ELF planner returned an unknown status");
                    break;
            }
            return false;
        }

        if (plan.abiVersion != 1 || plan.segmentCount == 0 ||
            plan.segmentCount > segments.size() || plan.stackSize == 0 ||
            plan.stackBase > std::numeric_limits<uint64_t>::max() - plan.stackSize ||
            plan.stackPointer < plan.stackBase ||
            plan.stackPointer > plan.stackBase + plan.stackSize ||
            (plan.stackPointer & 0xFu) != 0 ||
            plan.stackSize > static_cast<uint64_t>(std::numeric_limits<size_t>::max())) {
            fail(error, "Rust ELF plan contains an invalid ABI or stack descriptor");
            return false;
        }
        if (plan.stackSize > static_cast<uint64_t>(memory.budgetBytes())) {
            fail(error, "Rust ELF plan exceeds the guest address-space budget");
            return false;
        }

        // Reserve rollback bookkeeping before changing the address space.
        MappingRollback rollback(memory, static_cast<size_t>(plan.segmentCount) + 1u);
        uint64_t mappedImageBytes = 0;
        for (uint32_t index = 0; index < plan.segmentCount; ++index) {
            const auto& segment = segments[index];
            if (segment.pageEnd <= segment.pageBase ||
                segment.virtualAddress < segment.pageBase ||
                segment.fileSize > segment.memorySize ||
                (segment.flags & ~kValidFlags) != 0 ||
                (segment.flags & kValidFlags) == 0 ||
                ((segment.flags & kPfWrite) != 0 &&
                 (segment.flags & kPfExecute) != 0)) {
                fail(error, "Rust ELF plan contains an invalid PT_LOAD descriptor");
                return false;
            }
            const uint64_t span64 = segment.pageEnd - segment.pageBase;
            const uint64_t destinationOffset64 = segment.virtualAddress - segment.pageBase;
            if (span64 > static_cast<uint64_t>(std::numeric_limits<size_t>::max()) ||
                destinationOffset64 > span64 ||
                segment.memorySize > span64 - destinationOffset64 ||
                segment.fileSize > span64 - destinationOffset64 ||
                !checkedRange(segment.fileOffset, segment.fileSize, imageSize)) {
                fail(error, "Rust ELF plan contains an out-of-range PT_LOAD extent");
                return false;
            }
            if (span64 > std::numeric_limits<uint64_t>::max() - mappedImageBytes) {
                fail(error, "Rust ELF plan mapped-byte accounting overflowed");
                return false;
            }
            mappedImageBytes += span64;

            const size_t span = static_cast<size_t>(span64);
            const size_t destinationOffset = static_cast<size_t>(destinationOffset64);
            std::vector<uint8_t> bytes(span, 0);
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
                fail(error, "failed to materialize a Rust-validated PT_LOAD segment");
                return false;
            }
            rollback.record(segment.pageBase);
        }
        if (mappedImageBytes != plan.mappedImageBytes) {
            fail(error, "Rust ELF plan mapped-byte total does not reconcile");
            return false;
        }

        if (!memory.map(plan.stackBase, static_cast<size_t>(plan.stackSize),
                        peanuts::cpu::GuestMemoryPermission::Read |
                            peanuts::cpu::GuestMemoryPermission::Write)) {
            fail(error, "failed to materialize the Rust-planned guest stack");
            return false;
        }
        rollback.record(plan.stackBase);
        rollback.commit();

        result.entryPoint = plan.entryPoint;
        result.stackPointer = plan.stackPointer;
        result.segmentCount = plan.segmentCount;
        result.mappedImageBytes = static_cast<size_t>(plan.mappedImageBytes);
        if (error) {
            try { error->clear(); } catch (...) { /* success does not depend on diagnostics */ }
        }
        return true;
    } catch (const std::bad_alloc&) {
        result = {};
        fail(error, "allocation failed while materializing Rust ELF load plan");
        return false;
    } catch (...) {
        result = {};
        fail(error, "unexpected failure while materializing Rust ELF load plan");
        return false;
    }
}

} // namespace peanuts::runtime
